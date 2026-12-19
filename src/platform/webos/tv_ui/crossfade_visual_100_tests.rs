use std::sync::Arc;

use egui::{Pos2, Rect, Vec2};

use super::*;
use crate::platform::webos::audio::{self, CrossfadeUiPhase, cancel_crossfade, set_crossfade_ms};
use crate::platform::webos::crossfade::record_speaker_mix_window;
use crate::platform::webos::live_bridge::{LiveNowPlaying, LiveTrackItem};

const SR: u32 = 48_000;
const DT_60: f32 = 1.0 / 60.0;

fn make_track(idx: usize, dur_ms: u32) -> LiveTrackItem {
    LiveTrackItem {
        uri: format!("spotify:track:test_track_{idx:03}"),
        title: format!("Track Title {idx}"),
        artist: format!("Artist {idx}"),
        album: format!("Album {idx}"),
        duration_ms: dur_ms,
        image_url: None,
    }
}

fn make_np(tr: &LiveTrackItem, pos_ms: u32, is_playing: bool) -> LiveNowPlaying {
    LiveNowPlaying {
        uri: Some(tr.uri.clone()),
        title: tr.title.clone(),
        artist: tr.artist.clone(),
        album: tr.album.clone(),
        duration_ms: tr.duration_ms,
        position_ms: pos_ms,
        is_playing,
        local_audio_active: true,
        status_hint: None,
        image_url: tr.image_url.clone(),
    }
}

#[derive(Clone, Debug)]
enum ActionKind {
    PauseFor(f32),
    SeekTo(u32),
    ScrubTo(u32),
    PressNext,
    PressPrev,
    ToggleQueue,
    ToggleLyrics,
    ToggleVinyl,
    ToggleVisualizer,
    ToggleSleep,
    ToggleKaraoke,
    WakeIdle,
    OpenContextMenu,
    CloseContextMenu,
    ClosePlayer,
    OpenPlayer,
    SwapUpNextToTrack4,
    ClearQueue,
    ChangeCrossfadeMs(u32),
    EarlyCrossfadeEnd,
    InjectStutter(f32),
}

#[derive(Clone, Debug)]
struct ScheduledEvent {
    /// Time in seconds relative to crossfade start (`t = 0.0` is Mixing start).
    at_rel_secs: f32,
    kind: ActionKind,
    fired: bool,
}

#[derive(Clone, Debug)]
struct ScenarioConfig {
    id: usize,
    name: &'static str,
    cf_ms: u32,
    cushion_secs: f32,
    track1_dur_ms: u32,
    track2_dur_ms: u32,
    start_idle: bool,
    repeat_one: bool,
    no_up_next_after_t2: bool,
    no_up_next_at_all: bool,
    /// When `live.now_playing` switches from Track 1 to Track 2 (relative to `Mixing` start `t = 0.0`).
    np_switch_rel_secs: f32,
    /// Delay (seconds) after `np_switch_rel_secs` before `live.queue` shifts Track 2 -> Track 3.
    queue_shift_delay_secs: f32,
    /// Whether speaker-locked telemetry is used (true) or fallback non-speaker-locked.
    speaker_locked: bool,
    /// Optional second crossfade after the first one (back-to-back test).
    back_to_back: bool,
    /// Scheduled user actions.
    events: Vec<ScheduledEvent>,
}

impl ScenarioConfig {
    fn base(id: usize, name: &'static str) -> Self {
        Self {
            id,
            name,
            cf_ms: 6_000,
            cushion_secs: 1.0,
            track1_dur_ms: 180_000,
            track2_dur_ms: 180_000,
            start_idle: false,
            repeat_one: false,
            no_up_next_after_t2: false,
            no_up_next_at_all: false,
            np_switch_rel_secs: -1.0, // Typical librespot: Track B starts decoding during Preparing
            queue_shift_delay_secs: 0.0,
            speaker_locked: true,
            back_to_back: false,
            events: Vec::new(),
        }
    }

    fn with_ev(mut self, at_rel_secs: f32, kind: ActionKind) -> Self {
        self.events.push(ScheduledEvent {
            at_rel_secs,
            kind,
            fired: false,
        });
        self
    }
}

#[derive(Clone, Debug)]
struct Artifact {
    code: &'static str,
    rel_t: f32,
    detail: String,
}

fn build_100_scenarios() -> Vec<ScenarioConfig> {
    let mut list = Vec::with_capacity(100);
    let mut id = 1usize;
    let mut push = |mut s: ScenarioConfig| {
        s.id = id;
        id += 1;
        list.push(s);
    };

    // === GROUP 1 (1..12): Core durations & Active vs Idle ===
    for &cf_ms in &[12_000u32, 6_000, 3_000, 1_000] {
        let mut s = ScenarioConfig::base(0, "core_active");
        s.cf_ms = cf_ms;
        push(s);
    }
    for &cf_ms in &[12_000u32, 6_000, 3_000, 1_000] {
        let mut s = ScenarioConfig::base(0, "core_idle");
        s.cf_ms = cf_ms;
        s.start_idle = true;
        push(s);
    }
    // 9..10: Zero crossfade Active & Idle
    {
        let mut s = ScenarioConfig::base(0, "zero_cf_active");
        s.cf_ms = 0;
        s.cushion_secs = 0.0;
        s.np_switch_rel_secs = 0.0;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "zero_cf_idle");
        s.cf_ms = 0;
        s.cushion_secs = 0.0;
        s.np_switch_rel_secs = 0.0;
        s.start_idle = true;
        push(s);
    }
    // 11..12: Long Preparing cushion (2.5s) Active & Idle
    {
        let mut s = ScenarioConfig::base(0, "long_cushion_active");
        s.cf_ms = 8_000;
        s.cushion_secs = 2.5;
        s.np_switch_rel_secs = -2.5;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "long_cushion_idle");
        s.cf_ms = 8_000;
        s.cushion_secs = 2.5;
        s.np_switch_rel_secs = -2.5;
        s.start_idle = true;
        push(s);
    }

    // === GROUP 2 (13..24): Metadata & Queue Timing Desyncs ===
    for &(name, switch_t, idle) in &[
        ("np_early_preparing_active", -2.0, false),
        ("np_mid_preparing_idle", -0.5, true),
        ("np_exact_mix_start_active", 0.0, false),
        ("np_delayed_25pct_active", 1.5, false),
        ("np_delayed_48pct_idle", 2.88, true),
        ("np_delayed_65pct_after_mid", 3.9, false),
        ("np_delayed_95pct_near_end", 5.7, false),
        ("np_delayed_after_cf_end", 6.3, true),
    ] {
        let mut s = ScenarioConfig::base(0, name);
        s.cf_ms = 6_000;
        s.cushion_secs = 2.0;
        s.np_switch_rel_secs = switch_t;
        s.start_idle = idle;
        push(s);
    }
    // 21..22: Queue shift lags behind Track B by 0.5s and 1.5s after crossfade end
    {
        let mut s = ScenarioConfig::base(0, "queue_lag_0p5s_post_cf");
        s.cf_ms = 4_000;
        s.np_switch_rel_secs = -0.5;
        s.queue_shift_delay_secs = 5.0; // Shifts 0.5s AFTER cf end!
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "queue_lag_1p5s_post_cf_idle");
        s.cf_ms = 4_000;
        s.start_idle = true;
        s.np_switch_rel_secs = -0.5;
        s.queue_shift_delay_secs = 6.0; // Shifts 1.5s AFTER cf end!
        push(s);
    }
    // 23..24: Last track in queue / empty up_next
    {
        let mut s = ScenarioConfig::base(0, "last_track_no_t3_after_t2");
        s.cf_ms = 6_000;
        s.no_up_next_after_t2 = true;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "empty_queue_from_start");
        s.cf_ms = 6_000;
        s.no_up_next_at_all = true;
        push(s);
    }

    // === GROUP 3 (25..36): User Actions BEFORE Crossfade (-3s..0s) ===
    push(ScenarioConfig::base(0, "pre_pause_at_m2s").with_ev(-2.0, ActionKind::PauseFor(1.2)));
    {
        let mut s = ScenarioConfig::base(0, "pre_pause_at_m0p5s_idle");
        s.start_idle = true;
        push(s.with_ev(-0.5, ActionKind::PauseFor(1.0)));
    }
    push(
        ScenarioConfig::base(0, "pre_pause_during_preparing")
            .with_ev(-0.8, ActionKind::PauseFor(1.5)),
    );
    push(
        ScenarioConfig::base(0, "pre_seek_back_at_m2s").with_ev(-2.0, ActionKind::SeekTo(120_000)),
    );
    push(
        ScenarioConfig::base(0, "pre_seek_back_at_m0p5s")
            .with_ev(-0.5, ActionKind::SeekTo(140_000)),
    );
    push(
        ScenarioConfig::base(0, "pre_scrub_during_preparing")
            .with_ev(-0.7, ActionKind::ScrubTo(100_000)),
    );
    push(ScenarioConfig::base(0, "pre_next_at_m1p5s").with_ev(-1.5, ActionKind::PressNext));
    push(ScenarioConfig::base(0, "pre_prev_at_m1p5s").with_ev(-1.5, ActionKind::PressPrev));
    push(ScenarioConfig::base(0, "pre_next_during_preparing").with_ev(-0.5, ActionKind::PressNext));
    push(
        ScenarioConfig::base(0, "pre_swap_queue_at_m2s")
            .with_ev(-2.0, ActionKind::SwapUpNextToTrack4),
    );
    push(ScenarioConfig::base(0, "pre_clear_queue_at_m2s").with_ev(-2.0, ActionKind::ClearQueue));
    push(
        ScenarioConfig::base(0, "pre_swap_queue_during_preparing")
            .with_ev(-0.4, ActionKind::SwapUpNextToTrack4),
    );

    // === GROUP 4 (37..52): User Actions FIRST HALF of Crossfade (0.0..0.5*D) ===
    push(ScenarioConfig::base(0, "h1_pause_15pct_active").with_ev(0.9, ActionKind::PauseFor(1.5)));
    {
        let mut s = ScenarioConfig::base(0, "h1_pause_25pct_idle");
        s.start_idle = true;
        push(s.with_ev(1.5, ActionKind::PauseFor(1.5)));
    }
    push(ScenarioConfig::base(0, "h1_pause_40pct_active").with_ev(2.4, ActionKind::PauseFor(1.2)));
    push(ScenarioConfig::base(0, "h1_seek_back_20pct").with_ev(1.2, ActionKind::SeekTo(10_000)));
    push(ScenarioConfig::base(0, "h1_seek_fwd_35pct").with_ev(2.1, ActionKind::SeekTo(90_000)));
    push(ScenarioConfig::base(0, "h1_scrub_25pct").with_ev(1.5, ActionKind::ScrubTo(45_000)));
    push(ScenarioConfig::base(0, "h1_next_20pct").with_ev(1.2, ActionKind::PressNext));
    push(ScenarioConfig::base(0, "h1_prev_25pct").with_ev(1.5, ActionKind::PressPrev));
    push(
        ScenarioConfig::base(0, "h1_double_next_15pct_35pct")
            .with_ev(0.9, ActionKind::PressNext)
            .with_ev(2.1, ActionKind::PressNext),
    );
    push(
        ScenarioConfig::base(0, "h1_queue_open_close")
            .with_ev(0.6, ActionKind::ToggleQueue)
            .with_ev(2.4, ActionKind::ToggleQueue),
    );
    push(
        ScenarioConfig::base(0, "h1_queue_open_and_swap")
            .with_ev(0.6, ActionKind::ToggleQueue)
            .with_ev(1.5, ActionKind::SwapUpNextToTrack4)
            .with_ev(2.4, ActionKind::ToggleQueue),
    );
    push(
        ScenarioConfig::base(0, "h1_queue_open_across_midpoint")
            .with_ev(1.5, ActionKind::ToggleQueue)
            .with_ev(4.5, ActionKind::ToggleQueue),
    );
    push(
        ScenarioConfig::base(0, "h1_lyrics_open_stay_through_end")
            .with_ev(0.9, ActionKind::ToggleLyrics),
    );
    push(
        ScenarioConfig::base(0, "h1_lyrics_open_close_before_mid")
            .with_ev(0.6, ActionKind::ToggleLyrics)
            .with_ev(2.4, ActionKind::ToggleLyrics),
    );
    push(ScenarioConfig::base(0, "h1_toggle_vinyl").with_ev(1.2, ActionKind::ToggleVinyl));
    push(
        ScenarioConfig::base(0, "h1_visualizer_open_close")
            .with_ev(1.0, ActionKind::ToggleVisualizer)
            .with_ev(2.7, ActionKind::ToggleVisualizer),
    );

    // === GROUP 5 (53..62): User Actions RIGHT AT MIDPOINT (0.45..0.55*D) ===
    push(ScenarioConfig::base(0, "mid_pause_49pct").with_ev(2.94, ActionKind::PauseFor(1.0)));
    {
        let mut s = ScenarioConfig::base(0, "mid_pause_49pct_idle");
        s.start_idle = true;
        push(s.with_ev(2.94, ActionKind::PauseFor(1.0)));
    }
    push(ScenarioConfig::base(0, "mid_open_lyrics_48pct").with_ev(2.88, ActionKind::ToggleLyrics));
    {
        let mut s = ScenarioConfig::base(0, "mid_open_lyrics_48pct_idle");
        s.start_idle = true;
        push(s.with_ev(2.88, ActionKind::ToggleLyrics));
    }
    push(
        ScenarioConfig::base(0, "mid_close_lyrics_at_50pct")
            .with_ev(-2.5, ActionKind::ToggleLyrics)
            .with_ev(3.0, ActionKind::ToggleLyrics),
    );
    {
        let mut s = ScenarioConfig::base(0, "mid_close_lyrics_at_50pct_idle");
        s.start_idle = true;
        push(
            s.with_ev(-2.5, ActionKind::ToggleLyrics)
                .with_ev(3.0, ActionKind::ToggleLyrics),
        );
    }
    {
        let mut s = ScenarioConfig::base(0, "mid_wake_idle_at_48pct");
        s.start_idle = true;
        push(s.with_ev(2.88, ActionKind::WakeIdle));
    }
    {
        let mut s = ScenarioConfig::base(0, "mid_wake_idle_at_52pct");
        s.start_idle = true;
        push(s.with_ev(3.12, ActionKind::WakeIdle));
    }
    push(
        ScenarioConfig::base(0, "mid_toggle_karaoke_49pct")
            .with_ev(2.94, ActionKind::ToggleKaraoke),
    );
    push(
        ScenarioConfig::base(0, "mid_context_menu_across_50pct")
            .with_ev(2.85, ActionKind::OpenContextMenu)
            .with_ev(3.35, ActionKind::CloseContextMenu),
    );

    // === GROUP 6 (63..76): User Actions SECOND HALF of Crossfade (0.5..1.0*D) ===
    push(ScenarioConfig::base(0, "h2_pause_65pct_active").with_ev(3.9, ActionKind::PauseFor(1.5)));
    {
        let mut s = ScenarioConfig::base(0, "h2_pause_75pct_idle");
        s.start_idle = true;
        push(s.with_ev(4.5, ActionKind::PauseFor(1.5)));
    }
    push(ScenarioConfig::base(0, "h2_pause_92pct_active").with_ev(5.52, ActionKind::PauseFor(1.2)));
    push(ScenarioConfig::base(0, "h2_seek_zero_70pct").with_ev(4.2, ActionKind::SeekTo(0)));
    push(ScenarioConfig::base(0, "h2_seek_fwd_70pct").with_ev(4.2, ActionKind::SeekTo(30_000)));
    push(ScenarioConfig::base(0, "h2_scrub_85pct").with_ev(5.1, ActionKind::ScrubTo(60_000)));
    push(ScenarioConfig::base(0, "h2_next_70pct").with_ev(4.2, ActionKind::PressNext));
    push(ScenarioConfig::base(0, "h2_prev_70pct").with_ev(4.2, ActionKind::PressPrev));
    push(
        ScenarioConfig::base(0, "h2_swap_queue_75pct").with_ev(4.5, ActionKind::SwapUpNextToTrack4),
    );
    push(ScenarioConfig::base(0, "h2_clear_queue_75pct").with_ev(4.5, ActionKind::ClearQueue));
    push(
        ScenarioConfig::base(0, "h2_sleep_open_close")
            .with_ev(3.6, ActionKind::ToggleSleep)
            .with_ev(5.1, ActionKind::ToggleSleep),
    );
    push(
        ScenarioConfig::base(0, "h2_sleep_open_across_end")
            .with_ev(4.8, ActionKind::ToggleSleep)
            .with_ev(7.2, ActionKind::ToggleSleep),
    );
    push(
        ScenarioConfig::base(0, "h2_close_reopen_player_60_88pct")
            .with_ev(3.6, ActionKind::ClosePlayer)
            .with_ev(5.28, ActionKind::OpenPlayer),
    );
    push(
        ScenarioConfig::base(0, "h2_close_reopen_player_post_end")
            .with_ev(3.6, ActionKind::ClosePlayer)
            .with_ev(7.5, ActionKind::OpenPlayer),
    );

    // === GROUP 7 (77..88): User Actions AFTER Crossfade (+0.0s..+3.0s) ===
    for &(name, cf_ms) in &[
        ("post_idle_12s_full_decay", 12_000u32),
        ("post_idle_6s_full_decay", 6_000),
        ("post_idle_3s_full_decay", 3_000),
    ] {
        let mut s = ScenarioConfig::base(0, name);
        s.cf_ms = cf_ms;
        s.start_idle = true;
        push(s);
    }
    push(
        ScenarioConfig::base(0, "post_next_during_completing_out")
            .with_ev(6.2, ActionKind::PressNext),
    );
    push(
        ScenarioConfig::base(0, "post_next_during_revealing_in")
            .with_ev(6.65, ActionKind::PressNext),
    );
    push(ScenarioConfig::base(0, "post_next_during_post_hold").with_ev(7.5, ActionKind::PressNext));
    push(
        ScenarioConfig::base(0, "post_seek_zero_during_completing_out")
            .with_ev(6.25, ActionKind::SeekTo(0)),
    );
    push(
        ScenarioConfig::base(0, "post_seek_zero_during_post_hold")
            .with_ev(7.2, ActionKind::SeekTo(0)),
    );
    push(
        ScenarioConfig::base(0, "post_pause_during_completing_out")
            .with_ev(6.2, ActionKind::PauseFor(1.0)),
    );
    push(
        ScenarioConfig::base(0, "post_pause_during_post_hold")
            .with_ev(7.5, ActionKind::PauseFor(1.0)),
    );
    push(
        ScenarioConfig::base(0, "post_swap_queue_during_completing_out")
            .with_ev(6.25, ActionKind::SwapUpNextToTrack4),
    );
    push(
        ScenarioConfig::base(0, "post_clear_queue_during_post_hold")
            .with_ev(7.2, ActionKind::ClearQueue),
    );

    // === GROUP 8 (89..100): Special Modes, Repeat, Smart Silence, Short Tracks, Stutters ===
    {
        let mut s = ScenarioConfig::base(0, "repeat_one_active");
        s.repeat_one = true;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "repeat_one_idle");
        s.repeat_one = true;
        s.start_idle = true;
        push(s);
    }
    push(
        ScenarioConfig::base(0, "smart_silence_early_end_65pct")
            .with_ev(3.9, ActionKind::EarlyCrossfadeEnd),
    );
    push(
        ScenarioConfig::base(0, "smart_silence_early_end_92pct")
            .with_ev(5.52, ActionKind::EarlyCrossfadeEnd),
    );
    {
        let mut s = ScenarioConfig::base(0, "short_track_5s_cf_12s");
        s.cf_ms = 12_000;
        s.track1_dur_ms = 5_000;
        s.track2_dur_ms = 5_000;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "short_track_10s_cf_8s");
        s.cf_ms = 8_000;
        s.track1_dur_ms = 10_000;
        s.track2_dur_ms = 10_000;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "back_to_back_cf_active");
        s.cf_ms = 3_000;
        s.back_to_back = true;
        push(s);
    }
    {
        let mut s = ScenarioConfig::base(0, "back_to_back_cf_idle");
        s.cf_ms = 3_000;
        s.start_idle = true;
        s.back_to_back = true;
        push(s);
    }
    push(
        ScenarioConfig::base(0, "change_cf_12s_to_0s_mid_flight")
            .with_ev(1.8, ActionKind::ChangeCrossfadeMs(0)),
    );
    {
        let mut s = ScenarioConfig::base(0, "change_cf_0s_to_6s_pre");
        s.cf_ms = 0;
        s.cushion_secs = 0.0;
        push(s.with_ev(-1.5, ActionKind::ChangeCrossfadeMs(6_000)));
    }
    push(
        ScenarioConfig::base(0, "cortex_a9_stutter_spikes")
            .with_ev(2.92, ActionKind::InjectStutter(0.18))
            .with_ev(5.92, ActionKind::InjectStutter(0.22)),
    );
    {
        let mut s = ScenarioConfig::base(0, "non_speaker_locked_fallback");
        s.speaker_locked = false;
        push(s);
    }

    assert_eq!(list.len(), 100, "must define exactly 100 scenarios");
    list
}

fn run_single_scenario(
    mut cfg: ScenarioConfig,
    ctx: &egui::Context,
    palette: &crate::theme::Palette,
    guard: &crate::platform::webos::assets::WebOsTextureGuard,
) -> Vec<Artifact> {
    cancel_crossfade();
    set_crossfade_ms(cfg.cf_ms);
    audio::set_test_speaker_frame(1_000_000, SR);

    let t1 = make_track(1, cfg.track1_dur_ms);
    let t2 = if cfg.repeat_one {
        t1.clone()
    } else {
        make_track(2, cfg.track2_dur_ms)
    };
    let t3 = if cfg.repeat_one {
        t1.clone()
    } else {
        make_track(3, 180_000)
    };
    let t4 = make_track(4, 180_000);

    let mut state = TvUiState::default();
    state.live.signed_in = true;
    state.live.crossfade_ms = cfg.cf_ms;
    state.crossfade_ms = cfg.cf_ms;
    state.live.repeat_mode = if cfg.repeat_one {
        RepeatMode::Track
    } else {
        RepeatMode::Context
    };
    state.repeat_mode = state.live.repeat_mode;

    // Initial playback position: 3s before crossfade start.
    let eff_cf_ms = if cfg.cf_ms > 0 {
        cfg.cf_ms.min(cfg.track1_dur_ms / 2)
    } else {
        0
    };
    let start_pos_ms = cfg
        .track1_dur_ms
        .saturating_sub(eff_cf_ms)
        .saturating_sub(3_000);

    let mut active_track = t1.clone();
    let mut track_pos_ms: f64 = f64::from(start_pos_ms);
    let mut is_playing = true;
    state.is_playing = true;
    state.live.now_playing = Some(make_np(&active_track, start_pos_ms, true));
    state.live.queue_tracks = if cfg.no_up_next_at_all {
        Arc::new(vec![t1.clone()])
    } else if cfg.no_up_next_after_t2 {
        Arc::new(vec![t1.clone(), t2.clone()])
    } else {
        Arc::new(vec![t1.clone(), t2.clone(), t3.clone()])
    };
    state.live.queue_index = 0;
    state.open_player();
    state.player_sheet_progress = 1.0;
    state.page_trans_progress = 1.0;
    state.track_trans_progress = 1.0;
    if cfg.start_idle {
        state.idle_secs = 25.0;
        state.idle_fade = 1.0;
    }

    let info = WebOsShowcaseInfo {
        gles_version: (2, 0),
        gl_vendor: "Mesa",
        gl_renderer: "llvmpipe",
        lan_url: "http://127.0.0.1:8787/",
        guard,
    };

    // Prime 3 frames at t = -3.0s so initial state settles cleanly.
    let mut speaker_frame: u64 = 1_000_000;
    let mut ui_time: f64 = 10.0;
    for _ in 0..3 {
        audio::set_test_speaker_frame(speaker_frame, SR);
        state.tick(DT_60);
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
            time: Some(ui_time),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            render_tv_ui(ui, palette, &info, &mut state);
        });
        out.textures_delta.clear();
        ui_time += f64::from(DT_60);
    }

    let cf_secs = eff_cf_ms as f32 / 1000.0;
    let total_sim_secs = if cfg.back_to_back {
        3.0 + cf_secs + 4.0 + cf_secs + 3.5
    } else {
        3.0 + cf_secs + 3.5
    };
    let cf_start_sim_t: f32 = 3.0;
    let prep_start_sim_t: f32 = (cf_start_sim_t - cfg.cushion_secs).max(0.1);

    let mut artifacts = Vec::new();
    let mut sim_t: f32 = 0.0;
    let mut audio_t: f32 = 0.0; // Advances only while is_playing
    let mut pause_rem: f32 = 0.0;
    let mut cf_latched = false;
    let mut cf2_latched = false;
    let mut cf_cancelled = false;
    let mut np_switched_to_t2 = false;
    let mut queue_shifted_to_t3 = false;
    let mut user_intervened_cancel = false;
    let mut recent_seek_glide_secs: f32 = 0.0;

    let mut prev_visual_frac = state.timeline.visual_frac;
    let mut prev_display_uri = state.display_now_playing().and_then(|n| n.uri.clone());
    let mut prev_droplet_alpha: f32 = 0.0;
    let mut prev_ring_progress: f32 = 0.0;
    let mut prev_droplet_phase = state.droplet.phase;
    let mut saw_sweep = false;
    let mut saw_post_sweep_ring = false;
    let mut saw_midpoint_switch = false;
    let mut track_trans_fires: usize = 0;
    let mut prev_trans_progress = state.track_trans_progress;
    let mut frame_idx: usize = 0;

    while sim_t <= total_sim_secs {
        let mut dt = DT_60;
        let rel_t = audio_t - cf_start_sim_t;

        // Fire scheduled events.
        let mut manual_action_this_frame = false;
        for ev in &mut cfg.events {
            if !ev.fired && rel_t >= ev.at_rel_secs {
                ev.fired = true;
                manual_action_this_frame = true;
                match ev.kind {
                    ActionKind::PauseFor(secs) => {
                        is_playing = false;
                        state.is_playing = false;
                        pause_rem = secs;
                    }
                    ActionKind::SeekTo(ms) => {
                        track_pos_ms = f64::from(ms);
                        cancel_crossfade();
                        cf_cancelled = true;
                        user_intervened_cancel = true;
                        recent_seek_glide_secs = 0.6;
                    }
                    ActionKind::ScrubTo(ms) => {
                        state.seek_scrub_target_ms = Some(ms);
                        state.seek_scrub_debounce_secs = 0.25;
                        track_pos_ms = f64::from(ms);
                        cancel_crossfade();
                        cf_cancelled = true;
                        user_intervened_cancel = true;
                    }
                    ActionKind::PressNext => {
                        cancel_crossfade();
                        cf_cancelled = true;
                        user_intervened_cancel = true;
                        active_track = if active_track.uri == t1.uri {
                            t2.clone()
                        } else if active_track.uri == t2.uri {
                            t3.clone()
                        } else {
                            t4.clone()
                        };
                        track_pos_ms = 0.0;
                        if active_track.uri == t2.uri {
                            state.live.queue_tracks =
                                if cfg.no_up_next_after_t2 || cfg.no_up_next_at_all {
                                    Arc::new(vec![t1.clone(), t2.clone()])
                                } else {
                                    Arc::new(vec![t1.clone(), t2.clone(), t3.clone(), t4.clone()])
                                };
                            state.live.queue_index = 1;
                        } else if active_track.uri == t3.uri {
                            state.live.queue_tracks =
                                Arc::new(vec![t1.clone(), t2.clone(), t3.clone(), t4.clone()]);
                            state.live.queue_index = 2;
                        }
                        state.handle_action(TvAction::Next);
                    }
                    ActionKind::PressPrev => {
                        cancel_crossfade();
                        cf_cancelled = true;
                        user_intervened_cancel = true;
                        active_track = t1.clone();
                        track_pos_ms = 0.0;
                        state.live.queue_tracks =
                            Arc::new(vec![t1.clone(), t2.clone(), t3.clone()]);
                        state.live.queue_index = 0;
                        state.handle_action(TvAction::Previous);
                        recent_seek_glide_secs = 0.6;
                    }
                    ActionKind::ToggleQueue => {
                        state.queue_open = !state.queue_open;
                    }
                    ActionKind::ToggleLyrics => {
                        state.lyrics_open = !state.lyrics_open;
                    }
                    ActionKind::ToggleVinyl => {
                        state.vinyl_open = !state.vinyl_open;
                    }
                    ActionKind::ToggleVisualizer => {
                        state.visualizer_open = !state.visualizer_open;
                    }
                    ActionKind::ToggleSleep => {
                        state.sleep_open = !state.sleep_open;
                    }
                    ActionKind::ToggleKaraoke => {
                        let cur = audio::karaoke_enabled();
                        audio::set_karaoke_enabled(!cur);
                    }
                    ActionKind::WakeIdle => {
                        state.idle_secs = 0.0;
                        state.handle_action(TvAction::Right);
                    }
                    ActionKind::OpenContextMenu => {
                        state.handle_action(TvAction::ContextMenu);
                    }
                    ActionKind::CloseContextMenu => {
                        state.handle_action(TvAction::Back);
                    }
                    ActionKind::ClosePlayer => {
                        state.close_player();
                        state.player_sheet_progress = 0.0;
                    }
                    ActionKind::OpenPlayer => {
                        state.open_player();
                        state.player_sheet_progress = 1.0;
                    }
                    ActionKind::SwapUpNextToTrack4 => {
                        state.live.queue_tracks = Arc::new(vec![active_track.clone(), t4.clone()]);
                        state.live.queue_index = 0;
                    }
                    ActionKind::ClearQueue => {
                        state.live.queue_tracks = Arc::new(vec![active_track.clone()]);
                        state.live.queue_index = 0;
                    }
                    ActionKind::ChangeCrossfadeMs(new_ms) => {
                        set_crossfade_ms(new_ms);
                        state.live.crossfade_ms = new_ms;
                        state.crossfade_ms = new_ms;
                        if new_ms == 0 {
                            cancel_crossfade();
                            cf_cancelled = true;
                            user_intervened_cancel = true;
                        }
                    }
                    ActionKind::EarlyCrossfadeEnd => {
                        cancel_crossfade();
                        cf_cancelled = true;
                    }
                    ActionKind::InjectStutter(spike_dt) => {
                        dt = spike_dt;
                    }
                }
            }
        }

        // Handle timed pause resume.
        if pause_rem > 0.0 {
            pause_rem -= dt;
            if pause_rem <= 0.0 {
                pause_rem = 0.0;
                is_playing = true;
                state.is_playing = true;
            }
        }

        // Advance audio speaker clock when playing.
        if is_playing {
            let frames_adv = (f64::from(dt) * f64::from(SR)).round() as u64;
            speaker_frame += frames_adv;
            audio_t += dt;
            track_pos_ms =
                (track_pos_ms + f64::from(dt) * 1000.0).min(f64::from(active_track.duration_ms));
        }
        sim_t += dt;
        recent_seek_glide_secs = (recent_seek_glide_secs - dt).max(0.0);
        let rel_t_now = audio_t - cf_start_sim_t;

        // Latch crossfade #1 when audio enters Preparing window.
        if !cf_latched && !cf_cancelled && eff_cf_ms > 0 && audio_t >= prep_start_sim_t {
            cf_latched = true;
            if cfg.speaker_locked {
                let remaining_cushion_secs = (cf_start_sim_t - audio_t).max(0.0);
                let start_f = speaker_frame
                    + (f64::from(remaining_cushion_secs) * f64::from(SR)).round() as u64;
                let total_f = (u64::from(eff_cf_ms) * u64::from(SR)) / 1000;
                record_speaker_mix_window(start_f, total_f, SR);
            } else {
                audio::begin_crossfade_capture();
            }
        }

        if !cfg.speaker_locked && cf_latched && !cf_cancelled && rel_t_now >= cf_secs {
            cancel_crossfade();
            cf_cancelled = true;
        }

        // Back-to-back crossfade #2 (starts 3.5s after cf #1 ends).
        if cfg.back_to_back && !cf2_latched && !cf_cancelled && rel_t_now >= cf_secs + 3.0 {
            cf2_latched = true;
            let start_f = speaker_frame + (0.5 * f64::from(SR)).round() as u64;
            let total_f = (u64::from(eff_cf_ms) * u64::from(SR)) / 1000;
            record_speaker_mix_window(start_f, total_f, SR);
            active_track = t3.clone();
            track_pos_ms = 0.0;
            state.live.queue_tracks = Arc::new(vec![active_track.clone(), t4.clone()]);
            state.live.queue_index = 0;
        }

        // Switch live.now_playing to Track 2 according to scenario timing.
        if !np_switched_to_t2 && !user_intervened_cancel && rel_t_now >= cfg.np_switch_rel_secs {
            np_switched_to_t2 = true;
            active_track = t2.clone();
            track_pos_ms = 0.0;
        }
        if np_switched_to_t2
            && !queue_shifted_to_t3
            && !user_intervened_cancel
            && rel_t_now >= cfg.np_switch_rel_secs + cfg.queue_shift_delay_secs
        {
            queue_shifted_to_t3 = true;
            if !cfg.no_up_next_at_all {
                state.live.queue_tracks = if cfg.no_up_next_after_t2 {
                    Arc::new(vec![t1.clone(), t2.clone()])
                } else {
                    Arc::new(vec![t1.clone(), t2.clone(), t3.clone()])
                };
                state.live.queue_index = 1;
            }
        }

        state.live.now_playing = Some(make_np(&active_track, track_pos_ms as u32, is_playing));
        audio::set_test_speaker_frame(speaker_frame, SR);

        // Step REAL TvUiState animations & timeline & droplet.
        state.tick(dt);

        // Render REAL 1280x720 egui frame & tessellate (every 3rd frame for speed, plus EVERY frame near transitions/events).
        let near_key_moment = manual_action_this_frame
            || rel_t_now.abs() < 0.25
            || (rel_t_now - cf_secs * 0.5).abs() < 0.35
            || (rel_t_now - cf_secs).abs() < 0.65
            || frame_idx.is_multiple_of(3);
        let mut rendered_texts: Vec<String> = Vec::new();
        if near_key_moment {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
                time: Some(ui_time),
                ..Default::default()
            };
            let mut full_output = ctx.run_ui(raw, |ui| {
                render_tv_ui(ui, palette, &info, &mut state);
            });
            full_output.textures_delta.clear();
            // Verify zero NaN/inf vertices and collect rendered text strings.
            let primitives = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
            let mut total_verts = 0usize;
            for prim in &primitives {
                if !prim.clip_rect.min.x.is_finite()
                    || !prim.clip_rect.min.y.is_finite()
                    || !prim.clip_rect.max.x.is_finite()
                    || !prim.clip_rect.max.y.is_finite()
                {
                    artifacts.push(Artifact {
                        code: "A7_NAN_CLIP",
                        rel_t: rel_t_now,
                        detail: format!("non-finite clip_rect {:?}", prim.clip_rect),
                    });
                }
                if let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive {
                    total_verts += mesh.vertices.len();
                    for v in &mesh.vertices {
                        if !v.pos.x.is_finite() || !v.pos.y.is_finite() {
                            artifacts.push(Artifact {
                                code: "A7_NAN_VERT",
                                rel_t: rel_t_now,
                                detail: format!("non-finite vertex {:?}", v.pos),
                            });
                            break;
                        }
                    }
                }
            }
            if state.player_open && !state.sleep_screen_blanked && total_verts == 0 {
                artifacts.push(Artifact {
                    code: "A7_BLANK_FRAME",
                    rel_t: rel_t_now,
                    detail: "player open rendered 0 vertices".into(),
                });
            }
            // Check 60 FPS repaint request when player is open and playing.
            if state.player_open
                && !state.sleep_screen_blanked
                && !state.visualizer_open
                && is_playing
            {
                let needs_repaint = full_output
                    .viewport_output
                    .values()
                    .any(|vo| vo.repaint_delay.is_zero());
                if !needs_repaint && !state.lyrics_open && !state.queue_open && !state.sleep_open {
                    artifacts.push(Artifact {
                        code: "A7_NO_60FPS_REPAINT",
                        rel_t: rel_t_now,
                        detail: "player playing without 60 FPS repaint request".into(),
                    });
                }
            }
            let _ = &mut rendered_texts;
        }
        ui_time += f64::from(dt);
        frame_idx += 1;

        // === STRICT VISUAL & BEHAVIORAL INVARIANT CHECKS ===
        let cf = audio::crossfade_telemetry_at_frame(speaker_frame);
        let chrome_alpha = (1.0 - state.idle_fade).clamp(0.0, 1.0);
        let droplet_base =
            chrome_alpha
                .max(state.droplet.hold_alpha)
                .max(if state.droplet.is_ring_visible() {
                    state.droplet.ring_alpha
                } else {
                    0.0
                });
        let droplet_alpha = (droplet_base * state.droplet.fade_alpha).clamp(0.0, 1.0);
        let cur_display_uri = state.display_now_playing().and_then(|n| n.uri.clone());

        if state.track_trans_progress < prev_trans_progress - 0.5 {
            track_trans_fires += 1;
        }
        prev_trans_progress = state.track_trans_progress;

        // A1: Timeline backward jump without seek/track switch
        let uri_just_switched = cur_display_uri != prev_display_uri;
        if !manual_action_this_frame
            && !uri_just_switched
            && state.seek_scrub_target_ms.is_none()
            && !cfg.repeat_one
            && recent_seek_glide_secs <= 0.0
            && state.timeline.visual_frac + 0.004 < prev_visual_frac
        {
            artifacts.push(Artifact {
                code: "A1_TIMELINE_BACKWARD",
                rel_t: rel_t_now,
                detail: format!(
                    "visual_frac jumped backward {:.4} -> {:.4} (cf={:?} prog={:.3})",
                    prev_visual_frac, state.timeline.visual_frac, cf.phase, cf.progress
                ),
            });
        }

        // A2: Midpoint track switch alignment (standard speaker-locked cf without user cancel or late NP)
        if cfg.speaker_locked
            && eff_cf_ms >= 2_000
            && !user_intervened_cancel
            && !cf_cancelled
            && !cfg.repeat_one
            && !cfg.back_to_back
            && cfg.np_switch_rel_secs <= 0.0
        {
            if cf.phase == CrossfadeUiPhase::Mixing && cf.progress < 0.45 {
                if cur_display_uri.as_deref() == Some(t2.uri.as_str()) {
                    artifacts.push(Artifact {
                        code: "A2_EARLY_TRACK_SWITCH",
                        rel_t: rel_t_now,
                        detail: format!(
                            "display_now_playing switched to Track 2 early at cf.progress={:.3}",
                            cf.progress
                        ),
                    });
                }
            }
            if cf.phase == CrossfadeUiPhase::Mixing && cf.progress > 0.56 {
                if cur_display_uri.as_deref() == Some(t1.uri.as_str()) {
                    artifacts.push(Artifact {
                        code: "A2_LATE_TRACK_SWITCH",
                        rel_t: rel_t_now,
                        detail: format!(
                            "display_now_playing still stuck on Track 1 at cf.progress={:.3}",
                            cf.progress
                        ),
                    });
                } else {
                    saw_midpoint_switch = true;
                }
            }
        }

        // A3: Droplet showing WRONG track (e.g., showing currently playing Track 2 after crossfade finishes!)
        if let Some(vis_tr) = state.droplet.visible_track(state.up_next_track()) {
            if matches!(
                state.droplet.phase,
                DropletPhase::RevealingIn | DropletPhase::PostRevealHold
            ) && !cfg.repeat_one
                && !user_intervened_cancel
                && cur_display_uri.as_deref() == Some(vis_tr.uri.as_str())
                && droplet_alpha > 0.05
            {
                artifacts.push(Artifact {
                    code: "A3_DROPLET_SHOWS_CURRENT_TRACK",
                    rel_t: rel_t_now,
                    detail: format!(
                        "droplet phase {:?} shows currently playing track {} (alpha={:.2})",
                        state.droplet.phase, vis_tr.uri, droplet_alpha
                    ),
                });
            }
        }

        // A4a: Outline visible during Preparing
        if cf.phase == CrossfadeUiPhase::Preparing
            && eff_cf_ms > 0
            && state.droplet.is_ring_visible()
        {
            artifacts.push(Artifact {
                code: "A4_RING_IN_PREPARING",
                rel_t: rel_t_now,
                detail: format!(
                    "ring visible during Preparing (ring_prog={:.3}, ring_alpha={:.3})",
                    state.droplet.ring_progress, state.droplet.ring_alpha
                ),
            });
        }

        // A4b: Droplet visible in Idle mode during Preparing
        if cfg.start_idle
            && chrome_alpha < 0.05
            && cf.phase == CrossfadeUiPhase::Preparing
            && eff_cf_ms > 0
            && !manual_action_this_frame
            && state.droplet.phase == DropletPhase::Arming
            && droplet_alpha > 0.05
        {
            artifacts.push(Artifact {
                code: "A5_IDLE_DROPLET_IN_PREPARING",
                rel_t: rel_t_now,
                detail: format!(
                    "idle droplet visible during Preparing (alpha={:.3}, phase={:?})",
                    droplet_alpha, state.droplet.phase
                ),
            });
        }

        // A4c: Track CrossfadeSweep & verify NO duplicate ring after sweep completes!
        if state.droplet.phase == DropletPhase::CrossfadeSweep {
            saw_sweep = true;
            if state.droplet.ring_progress + 0.005 < prev_ring_progress
                && prev_droplet_phase == DropletPhase::CrossfadeSweep
            {
                artifacts.push(Artifact {
                    code: "A4_RING_BACKWARD",
                    rel_t: rel_t_now,
                    detail: format!(
                        "ring_progress dropped {:.3} -> {:.3}",
                        prev_ring_progress, state.droplet.ring_progress
                    ),
                });
            }
        }
        if saw_sweep
            && !cfg.back_to_back
            && matches!(
                state.droplet.phase,
                DropletPhase::RevealingIn | DropletPhase::PostRevealHold | DropletPhase::Idle
            )
            && state.droplet.is_ring_visible()
            && !user_intervened_cancel
        {
            saw_post_sweep_ring = true;
            artifacts.push(Artifact {
                code: "A4_SECOND_RING_POST_CF",
                rel_t: rel_t_now,
                detail: format!(
                    "outline appeared again in {:?} (ring_prog={:.3}, ring_alpha={:.3})",
                    state.droplet.phase, state.droplet.ring_progress, state.droplet.ring_alpha
                ),
            });
        }

        // A5: Abrupt droplet visibility pop/disappear (single-frame alpha jump > 0.45 without manual action)
        if frame_idx > 2
            && !manual_action_this_frame
            && dt <= 0.05
            && (droplet_alpha - prev_droplet_alpha).abs() > 0.45
        {
            artifacts.push(Artifact {
                code: "A5_DROPLET_ABRUPT_POP",
                rel_t: rel_t_now,
                detail: format!(
                    "droplet alpha jumped {:.3} -> {:.3} ({:?} -> {:?})",
                    prev_droplet_alpha, droplet_alpha, prev_droplet_phase, state.droplet.phase
                ),
            });
        }

        prev_visual_frac = state.timeline.visual_frac;
        prev_display_uri = cur_display_uri;
        prev_droplet_alpha = droplet_alpha;
        prev_ring_progress = state.droplet.ring_progress;
        prev_droplet_phase = state.droplet.phase;
    }

    // End-of-scenario checks:
    // 1. After crossfade + 3.5s, if no pause is active, droplet should not be stuck in CrossfadeSweep or Arming.
    if is_playing
        && !cfg.back_to_back
        && matches!(
            state.droplet.phase,
            DropletPhase::CrossfadeSweep | DropletPhase::Arming
        )
    {
        artifacts.push(Artifact {
            code: "A5_DROPLET_STUCK",
            rel_t: total_sim_secs - cf_start_sim_t,
            detail: format!("droplet stuck in {:?} at end of run", state.droplet.phase),
        });
    }

    // 2. Track transition should not fire more than once on a clean single crossfade.
    if !user_intervened_cancel && !cfg.back_to_back && track_trans_fires > 1 {
        artifacts.push(Artifact {
            code: "A6_DOUBLE_TRACK_TRANSITION",
            rel_t: total_sim_secs - cf_start_sim_t,
            detail: format!("track_trans_progress fired {track_trans_fires} times in single cf"),
        });
    }

    let _ = (saw_post_sweep_ring, saw_midpoint_switch);
    cancel_crossfade();
    artifacts
}

#[test]
fn crossfade_100_real_visual_scenarios_audit() {
    let ctx = egui::Context::default();
    let palette = crate::platform::webos::assets::install_webos_theme_and_fonts(&ctx, 2048);
    let guard = crate::platform::webos::assets::WebOsTextureGuard::default();

    let scenarios = build_100_scenarios();
    let mut total_failed = 0usize;
    let mut by_code: std::collections::BTreeMap<&'static str, Vec<String>> =
        std::collections::BTreeMap::new();

    for cfg in scenarios {
        let id = cfg.id;
        let name = cfg.name;
        let arts = run_single_scenario(cfg, &ctx, &palette, &guard);
        if !arts.is_empty() {
            total_failed += 1;
            let mut seen_codes = std::collections::BTreeSet::new();
            for a in &arts {
                if seen_codes.insert(a.code) {
                    by_code.entry(a.code).or_default().push(format!(
                        "#{id:03}({name}) @t={:+.2}s: {}",
                        a.rel_t, a.detail
                    ));
                }
            }
        }
    }

    eprintln!(
        "\n=== 100 REAL VISUAL CROSSFADE SCENARIOS SUMMARY: {}/100 clean, {} with artifacts ===",
        100 - total_failed,
        total_failed
    );
    for (code, hits) in &by_code {
        eprintln!("\n[{code}] ({} scenarios):", hits.len());
        for h in hits.iter().take(8) {
            eprintln!("  - {h}");
        }
        if hits.len() > 8 {
            eprintln!("  ... +{} more", hits.len() - 8);
        }
    }

    assert_eq!(
        total_failed, 0,
        "Found visual/behavioral artifacts in {total_failed}/100 real crossfade visual runs!"
    );
}
