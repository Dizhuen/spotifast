use super::sink_bridge::EngineAudioSink;
use super::watchdog::{
    EventContext, Watch, fire_notify, process_player_event, record_spirc_result,
};
use super::*;

// ---------------------------------------------------------------------------
// Active librespot runtime & WebOsPlaybackEngine
// ---------------------------------------------------------------------------

pub(super) struct ActiveRuntime {
    pub(super) session: Session,
    pub(super) cache: Option<Arc<Cache>>,
    pub(super) player: Arc<Player>,
    pub(super) mixer: Arc<dyn Mixer>,
    pub(super) spirc: Option<Arc<Spirc>>,
    pub(super) spirc_active: Arc<AtomicBool>,
    pub(super) headless: bool,
    pub(super) event_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) spirc_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) cluster_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        self.spirc_active.store(false, Ordering::Release);
        if let Some(spirc) = self.spirc.take()
            && let Err(err) = spirc.shutdown()
        {
            log::warn!("Spotify Connect shutdown on runtime drop failed: {err}");
        }
        self.player.stop();
        self.session.shutdown();
        if let Some(task) = self.cluster_task.take() {
            task.abort();
        }
        if let Some(task) = self.spirc_task.take() {
            task.abort();
        }
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
    }
}

/// Complete webOS 3.5 playback engine coordinating `librespot`, live async
/// `PlayerEvent` consumption, gapless queue transitions, [`WebOsAudioSink`],
/// 7s stall watchdog, exponential-backoff reconnect, and [`SoloistFallbackRouter`].
pub struct WebOsPlaybackEngine {
    pub(super) config: EngineConfig,
    pub(super) state: Arc<Mutex<LocalState>>,
    pub(super) gapless: Arc<Mutex<GaplessQueueController>>,
    pub(super) watch: Arc<Mutex<Watch>>,
    pub(super) watchdog_wake: Arc<tokio::sync::Notify>,
    pub(super) sink_bridge: Arc<SinkBridge>,
    normalisation_factor: Arc<AtomicU64>,
    pub(super) runtime: Option<ActiveRuntime>,
    pub(super) interrupted: Option<InterruptedPlayback>,
    pub(super) disconnected_snapshot: Option<Arc<PlaybackSnapshot>>,
    soloist_router: SoloistFallbackRouter,
    pub(super) notify: Arc<Mutex<Option<StateNotify>>>,
    last_credentials: Option<Credentials>,
    pub(super) last_proxy: Option<reqwest::Url>,
    pub(super) pending_seek_ms: Option<u32>,
    pub(super) last_seek_dispatched_at: Option<Instant>,
}

impl WebOsPlaybackEngine {
    /// Creates a new webOS playback engine initialized from `config`.
    pub fn new(config: EngineConfig) -> Self {
        let state = LocalState::from_config(&config);
        let gapless = GaplessQueueController::new(config.gapless);
        let sink_bridge = SinkBridge::new();
        let normalisation_factor = sink_bridge.normalisation_factor_arc();
        sink_bridge.set_volume(config.initial_volume);
        Self {
            config,
            state: Arc::new(Mutex::new(state)),
            gapless: Arc::new(Mutex::new(gapless)),
            watch: Arc::new(Mutex::new(Watch::default())),
            watchdog_wake: Arc::new(tokio::sync::Notify::new()),
            sink_bridge,
            normalisation_factor,
            runtime: None,
            interrupted: None,
            disconnected_snapshot: None,
            soloist_router: SoloistFallbackRouter::new(),
            notify: Arc::new(Mutex::new(None)),
            last_credentials: None,
            last_proxy: None,
            pending_seek_ms: None,
            last_seek_dispatched_at: None,
        }
    }

    /// Registers an optional callback invoked whenever [`LocalState`] updates.
    pub fn set_notify(&mut self, notify: Option<StateNotify>) {
        *lock_unpoisoned(&self.notify) = notify;
    }

    /// Builds a live `librespot` [`Player`] wired to a headless
    /// [`WebOsAudioSink`] (no SDL2 device open, no network traffic) and spawns
    /// its async `Player::get_player_event_channel()` consumer task.
    ///
    /// Must be called inside a Tokio runtime context.
    pub fn with_headless_player(config: EngineConfig) -> Result<Self> {
        let mut engine = Self::new(config);
        let cache = engine.config.open_cache().ok().map(Arc::new);
        let session_config = engine.config.build_session_config(None);
        let session = Session::new(session_config, cache.as_deref().cloned());
        engine.attach_player(session, cache, true)?;
        Ok(engine)
    }

    /// Starts a live `librespot` [`Player`] wired to [`WebOsAudioSink::new`]
    /// and spawns its async `PlayerEvent` consumer task.
    pub fn start_local_player(&mut self, session: Session) -> Result<Arc<Player>> {
        let cache = self.config.open_cache().ok().map(Arc::new);
        self.attach_player(session, cache, false)
    }

    fn attach_player(
        &mut self,
        session: Session,
        cache: Option<Arc<Cache>>,
        headless: bool,
    ) -> Result<Arc<Player>> {
        let player_config = self
            .config
            .build_player_config(Some(Arc::clone(&self.normalisation_factor)));
        let mixer = self.config.build_soft_mixer()?;
        self.sink_bridge.bind_volume_getter(mixer.get_soft_volume());
        self.sink_bridge.set_volume(self.config.initial_volume);

        let eq = Arc::clone(&self.config.eq);
        let bridge = Arc::clone(&self.sink_bridge);
        let err_state = Arc::clone(&self.state);
        let err_notify = Arc::clone(&self.notify);
        let error_hook: AudioErrorHook = Arc::new(move |message: String| {
            let snapshot = {
                let mut state = lock_unpoisoned(&err_state);
                state.last_error = Some(message);
                state.clone()
            };
            fire_notify(&err_notify, snapshot);
        });

        let sink_builder: Box<dyn FnOnce() -> Box<dyn Sink> + Send> = if headless {
            Box::new(move || {
                let sink = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq)
                    .with_error_hook(error_hook);
                Box::new(EngineAudioSink::new(sink, bridge))
            })
        } else {
            Box::new(move || {
                let sink = WebOsAudioSink::new(eq).with_error_hook(error_hook);
                Box::new(EngineAudioSink::new(sink, bridge))
            })
        };

        // Pass `NoOpVolume` to `Player::new` (matching upstream `src/player.rs:1194-1215`)
        // so volume changes apply at the output stage via `SinkBridge` with zero buffer lag.
        let player = Player::new(
            player_config,
            session.clone(),
            Box::new(NoOpVolume),
            sink_builder,
        );
        let event_rx = player.get_player_event_channel();
        let spirc_active = Arc::new(AtomicBool::new(false));
        let event_task = self.spawn_event_loop(
            event_rx,
            Some(Arc::clone(&player)),
            Arc::clone(&spirc_active),
        );

        let player_ref = Arc::clone(&player);
        self.runtime = Some(ActiveRuntime {
            session,
            cache,
            player,
            mixer,
            spirc: None,
            spirc_active,
            headless,
            event_task: Some(event_task),
            spirc_task: None,
            cluster_task: None,
        });
        Ok(player_ref)
    }

    /// Spawns an async task consuming `event_rx` into this engine's
    /// [`LocalState`], [`GaplessQueueController`], and 7s stall watchdog.
    pub fn spawn_event_consumer(
        &self,
        event_rx: mpsc::UnboundedReceiver<PlayerEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let player = self.runtime.as_ref().map(|rt| Arc::clone(&rt.player));
        let spirc_active = self
            .runtime
            .as_ref()
            .map(|rt| Arc::clone(&rt.spirc_active))
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        self.spawn_event_loop(event_rx, player, spirc_active)
    }

    fn spawn_event_loop(
        &self,
        mut event_rx: mpsc::UnboundedReceiver<PlayerEvent>,
        player: Option<Arc<Player>>,
        spirc_active: Arc<AtomicBool>,
    ) -> tokio::task::JoinHandle<()> {
        let state = Arc::clone(&self.state);
        let gapless = Arc::clone(&self.gapless);
        let watch = Arc::clone(&self.watch);
        let watchdog_wake = Arc::clone(&self.watchdog_wake);
        let sink_bridge = Arc::clone(&self.sink_bridge);
        let notify = Arc::clone(&self.notify);
        tokio::spawn(async move {
            let mut watchdog_tick = tokio::time::interval(Duration::from_secs(1));
            watchdog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut watchdog_armed = {
                let st = lock_unpoisoned(&state);
                !matches!(st.playback, Playback::Paused | Playback::Stopped)
            };
            loop {
                tokio::select! {
                    maybe_event = event_rx.recv() => {
                        let Some(event) = maybe_event else {
                            break;
                        };
                        let ctx = EventContext {
                            state: &state,
                            gapless: &gapless,
                            watch: &watch,
                            sink_bridge: &sink_bridge,
                            player: player.as_ref(),
                            spirc_active: spirc_active.load(Ordering::Acquire),
                            notify: &notify,
                        };
                        let _ = process_player_event(&ctx, &event, Instant::now());
                        let should_arm = {
                            let st = lock_unpoisoned(&state);
                            !matches!(st.playback, Playback::Paused | Playback::Stopped)
                        };
                        if should_arm && !watchdog_armed {
                            watchdog_tick.reset();
                        }
                        watchdog_armed = should_arm;
                    }
                    _ = watchdog_wake.notified() => {
                        let should_arm = {
                            let st = lock_unpoisoned(&state);
                            !matches!(st.playback, Playback::Paused | Playback::Stopped)
                        };
                        if should_arm && !watchdog_armed {
                            watchdog_tick.reset();
                        }
                        watchdog_armed = should_arm;
                    }
                    _ = watchdog_tick.tick(), if watchdog_armed => {
                        let now = Instant::now();
                        let snapshot = {
                            let mut st = lock_unpoisoned(&state);
                            let excused = st.last_error.as_deref() == Some(AUDIO_KEY_REFUSED);
                            let stalled = lock_unpoisoned(&watch).check(&mut st, now, excused);
                            stalled.then(|| st.clone())
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&notify, snapshot);
                        }
                    }
                }
            }
        })
    }

    /// Rebuilds the active standalone `Player` with updated `EngineConfig` settings
    /// (bitrate, ReplayGain normalisation, gapless), preserving the current track,
    /// position, and play state.
    pub fn reload_player(&mut self) -> Result<()> {
        let now = Instant::now();
        let Some(mut old_rt) = self.runtime.take() else {
            return Ok(());
        };
        if old_rt.spirc.is_some() {
            // Spirc holds its own `Arc<Player>` reference; keep runtime intact and
            // let `reload_player_async()` rebuild Spirc + Player together.
            self.runtime = Some(old_rt);
            return Ok(());
        }

        let (track_uri, position_ms, was_playing) = {
            let state = lock_unpoisoned(&self.state);
            (
                state.track_uri.clone(),
                state.effective_position_ms(now),
                state.playing || state.playback == Playback::Loading,
            )
        };

        let cache = old_rt.cache.clone();
        let headless = old_rt.headless;
        old_rt.player.stop();
        if let Some(t) = old_rt.event_task.take() {
            t.abort();
        }
        let fresh_session = Session::new(
            self.config.build_session_config(self.last_proxy.clone()),
            cache.as_deref().cloned(),
        );
        drop(old_rt);
        let new_player = self.attach_player(fresh_session, cache, headless)?;
        if let Some(uri) = track_uri
            && let Ok(parsed) = SpotifyUri::from_uri(&uri)
        {
            new_player.load(parsed, was_playing, position_ms);
        }
        Ok(())
    }

    /// Rebuilds both `Player` and `Spirc` (when active) with updated `EngineConfig`
    /// settings, preserving track, position, and play state.
    pub async fn reload_player_async(&mut self) -> Result<()> {
        let now = Instant::now();
        let has_spirc = self.runtime.as_ref().is_some_and(|rt| rt.spirc.is_some());
        if !has_spirc {
            return self.reload_player();
        }
        let Some(creds) = self.last_credentials.clone() else {
            return Err(anyhow!(
                "cannot reload Spotify Connect player without credentials"
            ));
        };
        let interrupted = {
            let state = lock_unpoisoned(&self.state);
            let pos = state.effective_position_ms(now);
            InterruptedPlayback {
                track_uri: state.track_uri.clone(),
                position_ms: pos,
                was_playing: state.playing || state.playback == Playback::Loading,
            }
        };
        self.interrupted = Some(interrupted);
        self.runtime = None;
        self.reconnect(Some(creds)).await
    }

    /// Connects to Spotify Connect as a [`DeviceType::Tv`] device using
    /// `credentials`, wiring `Session`, `Cache`, `Player`, `SoftMixer`,
    /// `Spirc`, cluster monitoring, and the live `PlayerEvent` consumer task.
    pub async fn connect(
        &mut self,
        credentials: Credentials,
        proxy: Option<reqwest::Url>,
    ) -> Result<()> {
        self.last_credentials = Some(credentials.clone());
        self.last_proxy = proxy.clone();
        let cache = Arc::new(self.config.open_cache()?);
        let session = Session::new(
            self.config.build_session_config(proxy),
            Some((*cache).clone()),
        );
        if self.runtime.is_none() {
            self.attach_player(session.clone(), Some(Arc::clone(&cache)), false)?;
        }
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow!("playback runtime not initialized"))?;

        let connect_config = self.config.build_connect_config();
        let (spirc, spirc_task) = Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            Arc::clone(&runtime.player),
            Arc::clone(&runtime.mixer),
        )
        .await
        .context("unable to connect to Spotify on webOS")?;

        let spirc = Arc::new(spirc);
        runtime.player.set_session(session.clone());
        runtime.session = session.clone();
        runtime.cache = Some(cache);
        runtime.spirc = Some(Arc::clone(&spirc));
        runtime.spirc_active.store(true, Ordering::Release);

        let mut cluster_rx = spirc.watch_cluster_state();
        let mut queue_rx = spirc.watch_queue_list();
        let player_state_rx = spirc.watch_player_state();
        let initial_device_id = cluster_rx.borrow().active_device_id.clone();

        {
            let mut state = lock_unpoisoned(&self.state);
            state.session_connected = true;
            state.username = session.username();
            state.active_device_id = initial_device_id;
            state.last_error = None;
            state.stalled = false;
        }

        let cluster_state = Arc::clone(&self.state);
        let cluster_notify = Arc::clone(&self.notify);
        if let Some(prev) = runtime.cluster_task.take() {
            prev.abort();
        }
        runtime.cluster_task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = cluster_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let device_id = cluster_rx.borrow_and_update().active_device_id.clone();
                        let snapshot = {
                            let mut st = lock_unpoisoned(&cluster_state);
                            set_if_changed(&mut st.active_device_id, device_id).then(|| st.clone())
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&cluster_notify, snapshot);
                        }
                    }
                    res = queue_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let q = queue_rx.borrow_and_update().clone();
                        let cur_uri = player_state_rx
                            .borrow()
                            .as_ref()
                            .and_then(|ps| ps.track.as_ref().map(|t| t.uri.clone()))
                            .filter(|u| !u.is_empty());
                        let snapshot = {
                            let mut st = lock_unpoisoned(&cluster_state);
                            let mut changed = false;
                            if &*st.queue_prev_uris != q.prev_tracks.as_slice() {
                                st.queue_prev_uris = SharedUriList::from(q.prev_tracks);
                                changed = true;
                            }
                            if &*st.queue_next_uris != q.next_tracks.as_slice() {
                                st.queue_next_uris = SharedUriList::from(q.next_tracks);
                                changed = true;
                            }
                            if let Some(u) = cur_uri {
                                changed |= set_if_changed(&mut st.queue_current_uri, Some(u));
                            } else if st.queue_current_uri.is_none() && st.track_uri.is_some() {
                                st.queue_current_uri = st.track_uri.clone();
                                changed = true;
                            }
                            if changed {
                                st.queue_sequence = st.queue_sequence.wrapping_add(1);
                                Some(st.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&cluster_notify, snapshot);
                        }
                    }
                }
            }
        }));

        let state_ref = Arc::clone(&self.state);
        let spirc_active_ref = Arc::clone(&runtime.spirc_active);
        let notify_ref = Arc::clone(&self.notify);
        if let Some(prev_task) = runtime.spirc_task.take() {
            prev_task.abort();
        }
        runtime.spirc_task = Some(tokio::spawn(async move {
            spirc_task.await;
            spirc_active_ref.store(false, Ordering::Release);
            let snapshot = {
                let mut state = lock_unpoisoned(&state_ref);
                state.session_connected = false;
                state.active_client.clear();
                state.active_device_id = None;
                state.clone()
            };
            fire_notify(&notify_ref, snapshot);
        }));

        Ok(())
    }

    /// Rebuilds the underlying `Session` and `Spirc` after a disconnect,
    /// re-attaches the kept `Player` via `player.set_session(...)`, and
    /// restores playback via `spirc.restore_playback(...)` or `LoadRequest`.
    pub async fn reconnect(&mut self, credentials: Option<Credentials>) -> Result<()> {
        let creds = credentials
            .or_else(|| self.last_credentials.clone())
            .ok_or_else(|| anyhow!("cannot reconnect without Spotify credentials"))?;
        let proxy = self.last_proxy.clone();
        self.connect(creds, proxy).await?;

        if let Some(runtime) = &self.runtime
            && let Some(spirc) = &runtime.spirc
        {
            let _ = lock_unpoisoned(&self.watch).begin_reload(Instant::now());
            if let Some(snapshot) = self.disconnected_snapshot.take() {
                record_spirc_result(
                    &self.state,
                    &self.notify,
                    "restore_playback",
                    spirc.restore_playback(snapshot),
                )?;
                self.interrupted = None;
                return Ok(());
            }
        }

        if let Some(saved) = self.interrupted.take()
            && let Some(uri) = saved.track_uri
        {
            let repeat = lock_unpoisoned(&self.state).repeat_mode();
            let shuffle = lock_unpoisoned(&self.state).shuffle;
            let queue = self.queue_snapshot();
            let (tracks, playing_track) = if queue.iter().any(|u| u == &uri) {
                (queue, Some(PlayingTrack::Uri(uri)))
            } else {
                (vec![uri], None)
            };
            if let Some(runtime) = &self.runtime
                && let Some(spirc) = &runtime.spirc
            {
                let options = LoadRequestOptions {
                    start_playing: saved.was_playing,
                    seek_to: saved.position_ms,
                    playing_track,
                    context_options: Some(LoadContextOptions::Options(Options {
                        shuffle,
                        repeat: repeat == RepeatMode::Context,
                        repeat_track: repeat == RepeatMode::Track,
                    })),
                };
                let request = LoadRequest::from_tracks(tracks, options);
                record_spirc_result(&self.state, &self.notify, "activate", spirc.activate())?;
                record_spirc_result(&self.state, &self.notify, "load", spirc.load(request))?;
            }
        }
        Ok(())
    }

    /// Attempts to reconnect with exponential backoff up to `max_attempts` times.
    pub async fn reconnect_with_backoff(
        &mut self,
        credentials: Option<Credentials>,
        max_attempts: u32,
    ) -> Result<()> {
        let backoff = ReconnectBackoff::default();
        let mut last_err = anyhow!("reconnect failed");
        for attempt in 0..max_attempts.max(1) {
            if attempt > 0 {
                tokio::time::sleep(backoff.delay_for_attempt(attempt - 1)).await;
            }
            match self.reconnect(credentials.clone()).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    /// Cleanly shuts down `Spirc`, `Player`, `Session`, and background tasks.
    pub fn shutdown(&mut self) {
        self.runtime = None;
        let mut state = lock_unpoisoned(&self.state);
        state.session_connected = false;
        state.active_client.clear();
        state.active_device_id = None;
        state.playback = Playback::Stopped;
        state.playing = false;
        state.loading = false;
        state.position_updated_at = None;
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn session_cache(&self) -> Option<Arc<Cache>> {
        self.runtime.as_ref().and_then(|rt| rt.cache.clone())
    }

    pub fn set_local_files_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.config.extra_local_file_dirs = dirs;
    }

    pub fn enforce_storage_quota(&self) -> Result<Option<EvictionReport>> {
        let Some(manager) = &self.config.storage_cache else {
            return Ok(None);
        };
        let cache = self.session_cache();
        let guard = lock_unpoisoned(manager);
        let report = guard
            .enforce_quota(cache.as_deref())
            .context("unable to enforce storage cache quota")?;
        Ok(Some(report))
    }

    pub fn state_snapshot(&self) -> LocalState {
        lock_unpoisoned(&self.state).clone()
    }

    pub fn effective_position_ms(&self, now: Instant) -> u32 {
        lock_unpoisoned(&self.state).effective_position_ms(now)
    }

    pub fn active_device(&self) -> Option<String> {
        if let Some(runtime) = &self.runtime
            && let Some(spirc) = &runtime.spirc
        {
            return spirc
                .watch_cluster_state()
                .borrow()
                .active_device_id
                .clone();
        }
        lock_unpoisoned(&self.state).active_device_id.clone()
    }

    /// Evaluates the 7s stall watchdog at `now`; returns `true` when a new stall
    /// was detected and `LocalState` was frozen.
    pub fn check_stall(&self, now: Instant, excused: bool) -> bool {
        let snapshot = {
            let mut state = lock_unpoisoned(&self.state);
            let stalled = lock_unpoisoned(&self.watch).check(&mut state, now, excused);
            stalled.then(|| state.clone())
        };
        if let Some(snapshot) = snapshot {
            fire_notify(&self.notify, snapshot);
            true
        } else {
            false
        }
    }

    pub fn is_stalled(&self) -> bool {
        lock_unpoisoned(&self.watch).stalled
    }

    pub fn has_live_player(&self) -> bool {
        self.runtime.is_some()
    }

    /// Aborts any timed-out or interrupted crossfade handoff, reopening the sink write-gate.
    pub fn abort_crossfade_handoff(&self) {
        self.sink_bridge.abort_crossfade_handoff();
    }

    pub fn has_spirc(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|rt| rt.spirc.is_some() && rt.spirc_active.load(Ordering::Acquire))
    }

    pub fn has_event_loop(&self) -> bool {
        self.runtime
            .as_ref()
            .and_then(|rt| rt.event_task.as_ref())
            .is_some_and(|task| !task.is_finished())
    }

    pub fn live_player(&self) -> Option<Arc<Player>> {
        self.runtime.as_ref().map(|rt| Arc::clone(&rt.player))
    }

    pub fn sink_bridge(&self) -> &Arc<SinkBridge> {
        &self.sink_bridge
    }

    pub fn normalisation_factor(&self) -> f64 {
        f64::from_bits(self.normalisation_factor.load(Ordering::Relaxed))
    }

    pub fn set_queue(&self, uris: Vec<String>, start_index: usize) {
        let mut gapless = lock_unpoisoned(&self.gapless);
        gapless.set_queue(uris, start_index);
    }

    pub fn enqueue(&self, uri: String) {
        lock_unpoisoned(&self.gapless).enqueue(uri);
    }

    pub fn queue_snapshot(&self) -> Vec<String> {
        lock_unpoisoned(&self.gapless).queue().to_vec()
    }

    pub fn session(&self) -> Option<&Session> {
        self.runtime.as_ref().map(|rt| &rt.session)
    }

    pub fn eq_handle(&self) -> SharedEq {
        Arc::clone(&self.config.eq)
    }

    pub fn gapless_metrics(&self) -> (u64, u64) {
        let gapless = lock_unpoisoned(&self.gapless);
        (gapless.gapless_transitions(), gapless.sink_resets())
    }

    pub fn interrupted_snapshot(&self) -> Option<InterruptedPlayback> {
        self.interrupted.clone()
    }

    pub fn pending_seek_ms(&self) -> Option<u32> {
        self.pending_seek_ms
    }

    /// Coalesces rapid seek requests (e.g. TV remote D-pad scrubbing) within
    /// `config.seek_debounce`, updating `LocalState.position_ms` immediately for
    /// UI responsiveness while dispatching at most once per debounce window.
    pub fn queue_seek(
        &mut self,
        requested_ms: u32,
        now: Instant,
    ) -> Result<Option<CommandOutcome>> {
        let clamped = {
            let mut state = lock_unpoisoned(&self.state);
            let c = if state.duration_ms > 0 {
                requested_ms.min(state.duration_ms)
            } else {
                requested_ms
            };
            state.position_ms = c;
            if state.playing && state.playback == Playback::Playing {
                state.position_updated_at = Some(now);
            }
            c
        };

        let should_dispatch = self
            .last_seek_dispatched_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.config.seek_debounce);

        if should_dispatch {
            self.pending_seek_ms = None;
            self.last_seek_dispatched_at = Some(now);
            let outcome = self.execute_seek_immediate(clamped, now)?;
            Ok(Some(outcome))
        } else {
            self.pending_seek_ms = Some(clamped);
            Ok(None)
        }
    }

    /// Flushes any pending coalesced seek immediately.
    pub fn flush_pending_seek(&mut self, now: Instant) -> Result<Option<CommandOutcome>> {
        let Some(ms) = self.pending_seek_ms.take() else {
            return Ok(None);
        };
        self.last_seek_dispatched_at = Some(now);
        let outcome = self.execute_seek_immediate(ms, now)?;
        Ok(Some(outcome))
    }

    pub(super) fn execute_seek_immediate(
        &mut self,
        requested_ms: u32,
        now: Instant,
    ) -> Result<CommandOutcome> {
        let has_live_runtime = self.runtime.is_some();
        let clamped_ms = {
            let mut state = lock_unpoisoned(&self.state);
            let clamped = if state.duration_ms > 0 {
                requested_ms.min(state.duration_ms)
            } else {
                requested_ms
            };
            state.position_ms = clamped;
            if state.playing && state.playback == Playback::Playing {
                state.position_updated_at = Some(now);
            }
            // Increment `seek_sequence` here ONLY when no live `Player` will emit
            // `PlayerEvent::Seeked`, preventing double-increment per seek.
            if !has_live_runtime {
                state.seek_sequence = state.seek_sequence.wrapping_add(1);
            }
            clamped
        };
        let transition = lock_unpoisoned(&self.gapless).manual_seek();
        self.sink_bridge.abort_crossfade_handoff();
        self.sink_bridge.request_seek_flush();
        if let Some(runtime) = &self.runtime {
            if let Some(spirc) = &runtime.spirc {
                record_spirc_result(
                    &self.state,
                    &self.notify,
                    "seek",
                    spirc.set_position_ms(clamped_ms),
                )?;
            } else {
                runtime.player.seek(clamped_ms);
            }
        }
        Ok(CommandOutcome {
            transition: Some(transition),
            gapless_action: None,
            requires_player_reload: false,
            reconnect_required: false,
        })
    }

    pub fn soloist_router(&self) -> &SoloistFallbackRouter {
        &self.soloist_router
    }

    pub fn soloist_status(&self) -> &SoloistStatus {
        self.soloist_router.soloist_status()
    }

    /// Requests `preferred` playback backend, transparently falling back to
    /// [`PlaybackBackend::Librespot`] when Soloist is unsupported on webOS 3.5.
    pub fn request_backend(
        &mut self,
        preferred: PlaybackBackend,
        soloist_key: Option<&SoloistKey>,
    ) -> (PlaybackBackend, Option<SoloistFailure>) {
        let (resolved, failure) = self.soloist_router.select_backend(preferred, soloist_key);
        lock_unpoisoned(&self.state).active_backend = resolved;
        (resolved, failure)
    }

    /// Folds a `librespot` [`PlayerEvent`] into [`LocalState`] and updates
    /// [`GaplessQueueController`] for preload and natural track boundaries.
    pub fn handle_player_event(&self, event: &PlayerEvent, now: Instant) -> Option<GaplessAction> {
        let ctx = EventContext {
            state: &self.state,
            gapless: &self.gapless,
            watch: &self.watch,
            sink_bridge: &self.sink_bridge,
            player: self.runtime.as_ref().map(|rt| &rt.player),
            spirc_active: self
                .runtime
                .as_ref()
                .is_some_and(|rt| rt.spirc_active.load(Ordering::Acquire)),
            notify: &self.notify,
        };
        process_player_event(&ctx, event, now)
    }

    /// Convenience helper setting volume by percentage (`0..=100`).
    pub fn set_volume_percent(&mut self, percent: u8) -> Result<u16> {
        let volume = percent_to_volume_u16(percent);
        self.execute_command(PlaybackCommand::SetVolume(volume))?;
        Ok(volume)
    }
}
