use super::*;
use crate::platform::webos::audio::{AudioRuntimeBus, default_audio_bus};
use crate::platform::webos::crossfade::{
    arm_crossfade_handoff_on, cancel_crossfade_on, is_crossfade_capturing_or_ready_on,
};

// ---------------------------------------------------------------------------
// Sink lifecycle bridge (wires WebOsPlaybackEngine -> WebOsAudioSink)
// ---------------------------------------------------------------------------

/// Lock-free bridge connecting [`WebOsPlaybackEngine`] lifecycle decisions to
/// [`WebOsAudioSink::mark_track_boundary`], [`WebOsAudioSink::flush_for_seek`],
/// output-stage volume/normalisation, audio focus, and `AudioControl::interrupt()`
/// write-gating.
pub struct SinkBridge {
    bus: Arc<AudioRuntimeBus>,
    ring: Mutex<Option<AudioRingBuffer>>,
    focus: Mutex<Option<Arc<AudioFocusController>>>,
    volume_getter: Mutex<Option<Box<dyn VolumeGetter + Send>>>,
    volume: AtomicU16,
    cached_attenuation: AtomicU64,
    normalisation_factor: Arc<AtomicU64>,
    waiting_for_track: AtomicBool,
    crossfade_handoff_pending: AtomicBool,
    pending_seek_flush: AtomicBool,
    pending_track_boundaries: AtomicU64,
    requested_seek_flushes: AtomicU64,
    requested_track_boundaries: AtomicU64,
    applied_seek_flushes: AtomicU64,
    applied_track_boundaries: AtomicU64,
    discarded_packets: AtomicU64,
    background_paused: AtomicBool,
    ducked: AtomicBool,
    focus_released: AtomicBool,
}

impl Default for SinkBridge {
    fn default() -> Self {
        Self {
            bus: Arc::clone(default_audio_bus()),
            ring: Mutex::new(None),
            focus: Mutex::new(None),
            volume_getter: Mutex::new(None),
            volume: AtomicU16::new(u16::MAX),
            cached_attenuation: AtomicU64::new(1.0_f64.to_bits()),
            normalisation_factor: Arc::new(AtomicU64::new(1.0_f64.to_bits())),
            waiting_for_track: AtomicBool::new(false),
            crossfade_handoff_pending: AtomicBool::new(false),
            pending_seek_flush: AtomicBool::new(false),
            pending_track_boundaries: AtomicU64::new(0),
            requested_seek_flushes: AtomicU64::new(0),
            requested_track_boundaries: AtomicU64::new(0),
            applied_seek_flushes: AtomicU64::new(0),
            applied_track_boundaries: AtomicU64::new(0),
            discarded_packets: AtomicU64::new(0),
            background_paused: AtomicBool::new(false),
            ducked: AtomicBool::new(false),
            focus_released: AtomicBool::new(false),
        }
    }
}

impl SinkBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_bus(bus: Arc<AudioRuntimeBus>) -> Arc<Self> {
        Arc::new(Self {
            bus,
            ..Self::default()
        })
    }

    pub fn bus(&self) -> &Arc<AudioRuntimeBus> {
        &self.bus
    }

    pub(super) fn bind_ring(&self, ring: AudioRingBuffer) {
        *lock_unpoisoned(&self.ring) = Some(ring);
    }

    fn bind_focus(&self, focus: Arc<AudioFocusController>) {
        *lock_unpoisoned(&self.focus) = Some(focus);
    }

    /// Binds the `SoftMixer`'s [`VolumeGetter`] so volume changes apply at the
    /// output stage with zero decoder-buffer lag (matching `NoOpVolume` in `Player::new`).
    pub fn bind_volume_getter(&self, getter: Box<dyn VolumeGetter + Send>) {
        let atten = getter.attenuation_factor().clamp(0.0, 1.0);
        *lock_unpoisoned(&self.volume_getter) = Some(getter);
        self.cached_attenuation
            .store(atten.to_bits(), Ordering::Relaxed);
    }

    /// Returns a clone of the lock-free `normalisation_factor` atomic shared with
    /// `librespot`'s `PlayerConfig`.
    pub fn normalisation_factor_arc(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.normalisation_factor)
    }

    pub fn set_volume(&self, volume: u16) {
        self.volume.store(volume, Ordering::Relaxed);
        let atten = if let Some(getter) = lock_unpoisoned(&self.volume_getter).as_ref() {
            getter.attenuation_factor().clamp(0.0, 1.0)
        } else {
            f64::from(volume) / f64::from(u16::MAX)
        };
        self.cached_attenuation
            .store(atten.to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> u16 {
        self.volume.load(Ordering::Relaxed)
    }

    pub fn normalisation_factor(&self) -> f64 {
        f64::from_bits(self.normalisation_factor.load(Ordering::Relaxed))
    }

    /// Returns the lock-free cached output-stage attenuation factor (`0.0..=1.0`).
    #[inline]
    pub fn output_attenuation(&self) -> f64 {
        f64::from_bits(self.cached_attenuation.load(Ordering::Relaxed))
    }

    /// Closes the write-gate and flushes the ring buffer before a user-requested
    /// track change (`Next`, `Previous`, `LoadUri`, `LoadContext`, `LoadTracks`).
    /// Trailing packets from the old decoder are discarded until `TrackChanged`,
    /// `Seeked`, or `Stopped` arrives (matching `AudioControl::interrupt()`).
    pub fn interrupt(&self) {
        self.crossfade_handoff_pending
            .store(false, Ordering::SeqCst);
        self.waiting_for_track.store(true, Ordering::SeqCst);
        self.request_seek_flush();
    }

    /// Closes the write-gate for a seamless crossfade handoff WITHOUT flushing the
    /// SDL ring buffer or clearing the captured outgoing tail.
    pub fn begin_crossfade_handoff(&self) {
        self.crossfade_handoff_pending.store(true, Ordering::SeqCst);
        self.waiting_for_track.store(true, Ordering::SeqCst);
    }

    /// Aborts a failed or manually interrupted crossfade handoff, reopening the write-gate
    /// and cancelling any pending crossfade state so audio never deadlocks.
    pub fn abort_crossfade_handoff(&self) {
        self.crossfade_handoff_pending
            .store(false, Ordering::SeqCst);
        self.waiting_for_track.store(false, Ordering::SeqCst);
        cancel_crossfade_on(&self.bus);
    }

    /// Opens the write-gate once `librespot` emits `TrackChanged` or `Seeked`.
    /// If a crossfade handoff (or early natural transition during capture) is pending,
    /// synchronously arms equal-power mixing right before opening the write-gate.
    pub fn track_changed(&self) {
        let pending = self.crossfade_handoff_pending.swap(false, Ordering::SeqCst);
        if pending || is_crossfade_capturing_or_ready_on(&self.bus) {
            arm_crossfade_handoff_on(&self.bus);
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    /// Opens the write-gate if the requested replacement stopped instead.
    /// During an active crossfade handoff, `librespot` emits `PlayerEvent::Stopped`
    /// for the outgoing track right before `TrackChanged` for the incoming track —
    /// preserve `crossfade_handoff_pending` so `TrackChanged` still arms mixing!
    pub fn stopped(&self) {
        if self.crossfade_handoff_pending.load(Ordering::SeqCst)
            || is_crossfade_capturing_or_ready_on(&self.bus)
        {
            return;
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    /// Ensures the write-gate is opened if `Playing` arrives after a crossfade handoff.
    pub fn on_playing(&self) {
        if self.crossfade_handoff_pending.swap(false, Ordering::SeqCst)
            || is_crossfade_capturing_or_ready_on(&self.bus)
        {
            arm_crossfade_handoff_on(&self.bus);
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    pub fn waiting_for_track(&self) -> bool {
        self.waiting_for_track.load(Ordering::SeqCst)
    }

    pub fn discarded_packets(&self) -> u64 {
        self.discarded_packets.load(Ordering::Relaxed)
    }

    /// Signals a manual seek/skip/load flush immediately on the lock-free ring
    /// and schedules `WebOsAudioSink::flush_for_seek()` on the audio thread.
    pub fn request_seek_flush(&self) {
        self.requested_seek_flushes.fetch_add(1, Ordering::Relaxed);
        self.pending_seek_flush.store(true, Ordering::Release);
        if let Some(ring) = lock_unpoisoned(&self.ring).as_ref() {
            let _ = ring.request_flush();
        }
    }

    /// Signals a natural gapless track boundary without flushing or resetting DSP.
    pub fn request_track_boundary(&self) {
        self.requested_track_boundaries
            .fetch_add(1, Ordering::Relaxed);
        self.pending_track_boundaries
            .fetch_add(1, Ordering::Release);
    }

    pub fn on_lifecycle_background(&self) {
        self.background_paused.store(true, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.on_lifecycle_background();
        }
    }

    pub fn on_lifecycle_foreground(&self) -> bool {
        self.background_paused.store(false, Ordering::Release);
        self.focus_released.store(false, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.on_lifecycle_foreground()
        } else {
            true
        }
    }

    pub fn set_ducking(&self, duck: bool) {
        self.ducked.store(duck, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.set_ducking(duck);
        }
    }

    pub fn release_focus(&self) {
        self.ducked.store(false, Ordering::Release);
        self.focus_released.store(true, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.set_ducking(false);
            focus.release_focus();
        }
    }

    pub fn is_background_paused(&self) -> bool {
        self.background_paused.load(Ordering::Acquire)
    }

    pub fn is_ducked(&self) -> bool {
        self.ducked.load(Ordering::Acquire)
    }

    pub fn is_focus_released(&self) -> bool {
        self.focus_released.load(Ordering::Acquire)
    }

    pub fn requested_seek_flushes(&self) -> u64 {
        self.requested_seek_flushes.load(Ordering::Relaxed)
    }

    pub fn requested_track_boundaries(&self) -> u64 {
        self.requested_track_boundaries.load(Ordering::Relaxed)
    }

    pub fn applied_seek_flushes(&self) -> u64 {
        self.applied_seek_flushes.load(Ordering::Relaxed)
    }

    pub fn applied_track_boundaries(&self) -> u64 {
        self.applied_track_boundaries.load(Ordering::Relaxed)
    }
}

/// Thin `Sink` adapter wrapping [`WebOsAudioSink`] so the playback engine can
/// deliver lock-free `flush_for_seek()` / `mark_track_boundary()`, enforce the
/// `waiting_for_track` write-gate, and apply output-stage volume with zero lag.
pub(super) struct EngineAudioSink {
    inner: WebOsAudioSink,
    bridge: Arc<SinkBridge>,
}

impl EngineAudioSink {
    pub(super) fn new(inner: WebOsAudioSink, bridge: Arc<SinkBridge>) -> Self {
        bridge.bind_ring(inner.output().ring().clone());
        bridge.bind_focus(inner.focus_controller());
        Self { inner, bridge }
    }

    fn apply_pending_signals(&mut self) {
        if self.bridge.pending_seek_flush.swap(false, Ordering::AcqRel) {
            let _ = self.inner.flush_for_seek();
            self.bridge
                .applied_seek_flushes
                .fetch_add(1, Ordering::Relaxed);
        }
        let boundaries = self
            .bridge
            .pending_track_boundaries
            .swap(0, Ordering::AcqRel);
        for _ in 0..boundaries {
            self.inner.mark_track_boundary();
            self.bridge
                .applied_track_boundaries
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Sink for EngineAudioSink {
    fn start(&mut self) -> SinkResult<()> {
        self.apply_pending_signals();
        self.inner.start()
    }

    fn stop(&mut self) -> SinkResult<()> {
        self.inner.stop()
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        if self.bridge.waiting_for_track() {
            // Discard trailing packets from the interrupted decoder while pacing
            // one packet so it cannot race to EndOfTrack before the new load.
            self.bridge
                .discarded_packets
                .fetch_add(1, Ordering::Relaxed);
            if is_crossfade_capturing_or_ready_on(&self.bridge.bus) {
                // During crossfade handoff, yield only 4 ms so Track B starts mixing
                // immediately once Tokio delivers PlayerEvent::TrackChanged.
                std::thread::sleep(Duration::from_millis(4));
            } else if let Ok(samples) = packet.samples() {
                let frames = samples.len() / 2;
                if frames > 0 {
                    std::thread::sleep(
                        Duration::from_secs_f64(frames as f64 / 44_100.0).min(INTERRUPT_FADE),
                    );
                }
            }
            return Ok(());
        }
        self.apply_pending_signals();
        let gain = self.bridge.output_attenuation();
        self.inner.set_volume(gain as f32);
        self.inner.write(packet, converter)
    }
}
