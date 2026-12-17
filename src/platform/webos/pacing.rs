//! Event-driven frame pacing and runtime CPU/GPU telemetry for LG webOS 3.5.
//!
//! Designed for `ARM Mali-400 MP` + `Cortex-A9` where continuous 60 FPS polling
//! wastes CPU/GPU cycles and causes thermal throttling. When the UI is idle,
//! [`FramePacer`] parks the SDL2 event loop for up to 500 ms (waking
//! immediately on SDL events or `SdlWaker::wake()`), achieving 0% GPU and <1%
//! CPU usage at rest while pacing animations smoothly at `target_fps`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Default target frame rate when `SPOTIFAST_WEBOS_TARGET_FPS` is unset or invalid.
pub const DEFAULT_TARGET_FPS: u32 = 80;

/// Minimum allowed target frame rate.
pub const MIN_TARGET_FPS: u32 = 15;

/// Maximum allowed target frame rate.
pub const MAX_TARGET_FPS: u32 = 120;

/// Maximum SDL event-wait timeout in milliseconds (used when idle or in background).
pub const IDLE_WAIT_TIMEOUT_MS: i32 = 500;

/// Sliding window size for per-frame telemetry statistics.
pub const TELEMETRY_WINDOW_FRAMES: usize = 120;

/// Repaint delay threshold at or below which the UI is considered actively animating.
pub const ANIMATION_DELAY_THRESHOLD: Duration = Duration::from_millis(100);

/// Grace period after the last active animation repaint before returning to [`PowerMode::Idle`].
pub const ANIMATION_MODE_WINDOW: Duration = Duration::from_millis(500);

/// Parses `SPOTIFAST_WEBOS_TARGET_FPS` value, clamping to `[MIN_TARGET_FPS, MAX_TARGET_FPS]`.
#[must_use]
pub fn parse_target_fps(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_TARGET_FPS)
        .clamp(MIN_TARGET_FPS, MAX_TARGET_FPS)
}

/// Event-driven frame scheduler for the webOS SDL2 + `egui_glow` loop.
#[derive(Debug, Clone)]
pub struct FramePacer {
    target_fps: u32,
    target_frame_interval: Duration,
    vsync_enabled: bool,
    needs_immediate_repaint: bool,
    next_repaint_at: Option<Instant>,
    last_frame_rendered_at: Option<Instant>,
}

impl FramePacer {
    /// Creates a new `FramePacer` with `target_fps` clamped to `[15, 120]`.
    ///
    /// Starts dirty (`needs_immediate_repaint = true`) so the first frame renders immediately.
    #[must_use]
    pub fn new(target_fps: u32, vsync_enabled: bool) -> Self {
        let clamped_fps = target_fps.clamp(MIN_TARGET_FPS, MAX_TARGET_FPS);
        let interval_nanos = 1_000_000_000_u64 / u64::from(clamped_fps);
        Self {
            target_fps: clamped_fps,
            target_frame_interval: Duration::from_nanos(interval_nanos),
            vsync_enabled,
            needs_immediate_repaint: true,
            next_repaint_at: None,
            last_frame_rendered_at: None,
        }
    }

    /// Creates a `FramePacer` reading `SPOTIFAST_WEBOS_TARGET_FPS` from the environment.
    #[must_use]
    pub fn from_env(vsync_enabled: bool) -> Self {
        let env_val = std::env::var("SPOTIFAST_WEBOS_TARGET_FPS").ok();
        let fps = parse_target_fps(env_val.as_deref());
        Self::new(fps, vsync_enabled)
    }

    /// Configured target FPS (clamped to `[15, 120]`).
    #[must_use]
    pub const fn target_fps(&self) -> u32 {
        self.target_fps
    }

    /// Target interval between frames (`1 / target_fps`).
    #[must_use]
    pub const fn target_frame_interval(&self) -> Duration {
        self.target_frame_interval
    }

    /// Whether EGL/SDL swap interval vsync is active.
    #[must_use]
    pub const fn vsync_enabled(&self) -> bool {
        self.vsync_enabled
    }

    /// Updates whether vsync is active.
    pub fn set_vsync_enabled(&mut self, enabled: bool) {
        self.vsync_enabled = enabled;
    }

    /// Returns `true` if an immediate repaint has been requested.
    #[must_use]
    pub const fn needs_immediate_repaint(&self) -> bool {
        self.needs_immediate_repaint
    }

    /// Returns the scheduled timestamp for the next repaint, if any.
    #[must_use]
    pub const fn next_repaint_at(&self) -> Option<Instant> {
        self.next_repaint_at
    }

    /// Returns `true` when no immediate or timed repaint is pending.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        !self.needs_immediate_repaint && self.next_repaint_at.is_none()
    }

    /// Marks the UI as dirty (input, resize, foreground resume, context restore).
    pub fn mark_dirty(&mut self) {
        self.needs_immediate_repaint = true;
    }

    /// Updates pacing state from `egui::ViewportOutput::repaint_delay` after a frame.
    ///
    /// - `Duration::ZERO` schedules an immediate next frame.
    /// - Finite delay `d` schedules a repaint at `now + d`.
    /// - `Duration::MAX` (or overflowing delay) puts the pacer into idle mode until the next event.
    pub fn record_repaint_delay(&mut self, now: Instant, delay: Duration) {
        self.last_frame_rendered_at = Some(now);
        if delay.is_zero() {
            self.needs_immediate_repaint = true;
            self.next_repaint_at = Some(now);
        } else if delay == Duration::MAX {
            self.needs_immediate_repaint = false;
            self.next_repaint_at = None;
        } else {
            self.needs_immediate_repaint = false;
            self.next_repaint_at = now.checked_add(delay);
        }
    }

    /// Computes the timeout in milliseconds to pass to `SDL_WaitEventTimeout`.
    ///
    /// - In background (`in_background == true`): always `500` ms.
    /// - Immediate frame due (`needs_immediate_repaint` or `next_repaint_at <= now`):
    ///   - `0` ms when `vsync_enabled == true`.
    ///   - Remaining time until `last_frame_rendered_at + target_frame_interval` (at least `1` ms
    ///     if any remainder exists) when `vsync_enabled == false`, preventing a 100% CPU busy-loop.
    /// - Future timed repaint (`next_repaint_at > now`): `min(remaining_ms, 500)`.
    /// - Idle (`next_repaint_at.is_none()`): `500` ms.
    #[must_use]
    pub fn compute_wait_timeout_ms(&self, now: Instant, in_background: bool) -> i32 {
        if in_background {
            return IDLE_WAIT_TIMEOUT_MS;
        }

        let immediate_due = self.needs_immediate_repaint
            || self.next_repaint_at.is_some_and(|deadline| now >= deadline);

        if immediate_due {
            if !self.vsync_enabled
                && let Some(last) = self.last_frame_rendered_at
            {
                let elapsed = now.saturating_duration_since(last);
                if elapsed < self.target_frame_interval {
                    let rem = self.target_frame_interval - elapsed;
                    return ceil_duration_ms(rem).clamp(1, IDLE_WAIT_TIMEOUT_MS);
                }
            }
            return 0;
        }

        match self.next_repaint_at {
            Some(deadline) => {
                let rem = deadline.saturating_duration_since(now);
                ceil_duration_ms(rem).min(IDLE_WAIT_TIMEOUT_MS)
            }
            None => IDLE_WAIT_TIMEOUT_MS,
        }
    }

    /// Returns `true` if a frame should be rendered now.
    ///
    /// - Never renders in background (`in_background == true`).
    /// - Renders on input / `SdlWaker` wake (`got_input_or_wake`), `needs_immediate_repaint`,
    ///   or when `now >= next_repaint_at`.
    /// - Returns `false` when idle with no input and no expired timer.
    #[must_use]
    pub fn should_render_now(
        &self,
        now: Instant,
        in_background: bool,
        got_input_or_wake: bool,
    ) -> bool {
        if in_background {
            return false;
        }
        if got_input_or_wake || self.needs_immediate_repaint {
            return true;
        }
        self.next_repaint_at.is_some_and(|deadline| now >= deadline)
    }
}

fn ceil_duration_ms(d: Duration) -> i32 {
    let whole_ms = d.as_millis();
    let has_sub_ms = !d.as_nanos().is_multiple_of(1_000_000);
    let total = whole_ms.saturating_add(u128::from(has_sub_ms));
    total.min(i32::MAX as u128) as i32
}

/// Current activity mode for CPU/GPU power telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMode {
    Idle,
    Animating,
}

impl PowerMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Animating => "animating",
        }
    }
}

/// Per-frame timing and geometry sample pushed into [`RuntimeTelemetry`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSample {
    pub frame_total_ms: f32,
    pub egui_cpu_ms: f32,
    pub gpu_submit_and_swap_ms: f32,
    pub draw_calls: u32,
    pub vertices: u32,
    pub triangles: u32,
}

/// Fixed capacity of the zero-allocation [`FramePhaseProfiler`] ring buffer.
pub const FRAME_PHASE_RING_CAPACITY: usize = TELEMETRY_WINDOW_FRAMES;

/// Target 60 FPS frame budget threshold in microseconds (16.6 ms).
pub const OVER_16_6MS_THRESHOLD_US: u32 = 16_600;

/// Per-frame microsecond phase breakdown and GPU counter sample (stack-only, zero heap allocs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FramePhaseSample {
    pub input_us: u32,
    pub bridge_sync_us: u32,
    pub ui_build_us: u32,
    pub tessellate_us: u32,
    pub gpu_upload_us: u32,
    pub gpu_draw_us: u32,
    pub swap_us: u32,
    pub total_us: u32,
    pub draw_calls: u32,
    pub triangles: u32,
    pub u32_to_u16_downcasts: u32,
    pub texture_uploads: u32,
}

/// Fixed-size zero-allocation ring buffer of [`FramePhaseSample`]s (120 frames).
#[derive(Debug, Clone)]
pub struct FramePhaseProfiler {
    samples: [FramePhaseSample; FRAME_PHASE_RING_CAPACITY],
    head: usize,
    len: usize,
    total_recorded: u64,
}

impl Default for FramePhaseProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePhaseProfiler {
    /// Creates an empty fixed-size ring buffer without heap allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            samples: [FramePhaseSample {
                input_us: 0,
                bridge_sync_us: 0,
                ui_build_us: 0,
                tessellate_us: 0,
                gpu_upload_us: 0,
                gpu_draw_us: 0,
                swap_us: 0,
                total_us: 0,
                draw_calls: 0,
                triangles: 0,
                u32_to_u16_downcasts: 0,
                texture_uploads: 0,
            }; FRAME_PHASE_RING_CAPACITY],
            head: 0,
            len: 0,
            total_recorded: 0,
        }
    }

    /// Records a new sample into the ring buffer with zero heap allocations.
    #[inline]
    pub fn record(&mut self, sample: FramePhaseSample) {
        self.samples[self.head] = sample;
        self.head = (self.head + 1) % FRAME_PHASE_RING_CAPACITY;
        if self.len < FRAME_PHASE_RING_CAPACITY {
            self.len += 1;
        }
        self.total_recorded = self.total_recorded.saturating_add(1);
    }

    /// Number of samples currently stored in the sliding window (`0..=120`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if no samples have been recorded yet.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total number of frames ever recorded.
    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    /// Most recently recorded sample, if any.
    #[must_use]
    pub fn last(&self) -> Option<FramePhaseSample> {
        if self.len == 0 {
            return None;
        }
        let idx = if self.head == 0 {
            FRAME_PHASE_RING_CAPACITY - 1
        } else {
            self.head - 1
        };
        Some(self.samples[idx])
    }

    fn percentile_total_us(&self, percentile: f64) -> u32 {
        if self.len == 0 {
            return 0;
        }
        let mut scratch = [0_u32; FRAME_PHASE_RING_CAPACITY];
        for (dst, src) in scratch.iter_mut().take(self.len).zip(self.samples.iter()) {
            *dst = src.total_us;
        }
        let active = &mut scratch[..self.len];
        active.sort_unstable();
        let rank = ((percentile / 100.0) * (self.len as f64)).ceil() as usize;
        let idx = rank.saturating_sub(1).min(self.len - 1);
        active[idx]
    }

    /// Median (p50) total frame time in milliseconds.
    #[must_use]
    pub fn p50_ms(&self) -> f32 {
        self.percentile_total_us(50.0) as f32 / 1000.0
    }

    /// 95th percentile total frame time in milliseconds.
    #[must_use]
    pub fn p95_ms(&self) -> f32 {
        self.percentile_total_us(95.0) as f32 / 1000.0
    }

    /// 99th percentile total frame time in milliseconds.
    #[must_use]
    pub fn p99_ms(&self) -> f32 {
        self.percentile_total_us(99.0) as f32 / 1000.0
    }

    /// Effective FPS derived from `p95_ms()` (`1000.0 / p95_ms`), or `0.0` when empty.
    #[must_use]
    pub fn effective_fps_p95(&self) -> f32 {
        let p95 = self.p95_ms();
        if p95 > 0.0 { 1000.0 / p95 } else { 0.0 }
    }

    /// Number of frames in the window exceeding 16.6 ms (`total_us > 16_600`).
    #[must_use]
    pub fn over_16_6ms_count(&self) -> u32 {
        let mut count = 0_u32;
        for sample in self.samples.iter().take(self.len) {
            if sample.total_us > OVER_16_6MS_THRESHOLD_US {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Serializes the phase profiler summary into a compact JSON object fragment.
    #[must_use]
    pub fn to_json_fragment(&self) -> String {
        let n = self.len.max(1) as u64;
        let mut sum_input = 0_u64;
        let mut sum_bridge = 0_u64;
        let mut sum_ui = 0_u64;
        let mut sum_tess = 0_u64;
        let mut sum_upload = 0_u64;
        let mut sum_draw = 0_u64;
        let mut sum_swap = 0_u64;
        for s in self.samples.iter().take(self.len) {
            sum_input += u64::from(s.input_us);
            sum_bridge += u64::from(s.bridge_sync_us);
            sum_ui += u64::from(s.ui_build_us);
            sum_tess += u64::from(s.tessellate_us);
            sum_upload += u64::from(s.gpu_upload_us);
            sum_draw += u64::from(s.gpu_draw_us);
            sum_swap += u64::from(s.swap_us);
        }
        let last = self.last().unwrap_or_default();
        format!(
            concat!(
                "{{\"samples\":{},\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},",
                "\"effective_fps_p95\":{:.2},\"over_16_6ms_count\":{},",
                "\"avg_input_us\":{},\"avg_bridge_sync_us\":{},\"avg_ui_build_us\":{},",
                "\"avg_tessellate_us\":{},\"avg_gpu_upload_us\":{},\"avg_gpu_draw_us\":{},\"avg_swap_us\":{},",
                "\"last_draw_calls\":{},\"last_triangles\":{},\"last_u32_to_u16_downcasts\":{},\"last_texture_uploads\":{}}}"
            ),
            self.len,
            finite_or_zero(self.p50_ms()),
            finite_or_zero(self.p95_ms()),
            finite_or_zero(self.p99_ms()),
            finite_or_zero(self.effective_fps_p95()),
            self.over_16_6ms_count(),
            if self.len == 0 { 0 } else { sum_input / n },
            if self.len == 0 { 0 } else { sum_bridge / n },
            if self.len == 0 { 0 } else { sum_ui / n },
            if self.len == 0 { 0 } else { sum_tess / n },
            if self.len == 0 { 0 } else { sum_upload / n },
            if self.len == 0 { 0 } else { sum_draw / n },
            if self.len == 0 { 0 } else { sum_swap / n },
            last.draw_calls,
            last.triangles,
            last.u32_to_u16_downcasts,
            last.texture_uploads,
        )
    }
}

/// Aggregated telemetry snapshot suitable for diagnostics and `/status.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct TelemetrySnapshot {
    pub power_mode: PowerMode,
    pub target_fps: u32,
    pub vsync_enabled: bool,
    pub cpu_percent: f32,
    pub idle_cpu_percent: Option<f32>,
    pub animating_cpu_percent: Option<f32>,
    pub window_frames: usize,
    pub total_frames: u64,
    pub avg_frame_ms: f32,
    pub p95_frame_ms: f32,
    pub p99_frame_ms: f32,
    pub avg_egui_cpu_ms: f32,
    pub avg_gpu_swap_ms: f32,
    pub fps_estimate: f32,
    pub dropped_frames: u64,
    pub idle_wakeups_skipped: u64,
    pub last_draw_calls: u32,
    pub last_vertices: u32,
    pub last_triangles: u32,
    pub live_vram_bytes: u64,
    pub live_textures: u32,
    pub frame_phases_json: String,
}

impl TelemetrySnapshot {
    /// Serializes the snapshot to a compact, dependency-free JSON object string
    /// ready for embedding into `log_server.rs` `/status.json`.
    #[must_use]
    pub fn to_json_fragment(&self) -> String {
        let idle_cpu = format_opt_f32(self.idle_cpu_percent, 2);
        let anim_cpu = format_opt_f32(self.animating_cpu_percent, 2);
        format!(
            concat!(
                "{{\"power_mode\":\"{}\",\"target_fps\":{},\"vsync_enabled\":{},",
                "\"cpu_percent\":{:.2},\"idle_cpu_percent\":{},\"animating_cpu_percent\":{},",
                "\"window_frames\":{},\"total_frames\":{},",
                "\"avg_frame_ms\":{:.3},\"p95_frame_ms\":{:.3},\"p99_frame_ms\":{:.3},",
                "\"avg_egui_cpu_ms\":{:.3},\"avg_gpu_swap_ms\":{:.3},\"fps_estimate\":{:.2},",
                "\"dropped_frames\":{},\"idle_wakeups_skipped\":{},",
                "\"last_draw_calls\":{},\"last_vertices\":{},\"last_triangles\":{},",
                "\"live_vram_bytes\":{},\"live_textures\":{},\"frame_phases\":{}}}"
            ),
            self.power_mode.as_str(),
            self.target_fps,
            self.vsync_enabled,
            finite_or_zero(self.cpu_percent),
            idle_cpu,
            anim_cpu,
            self.window_frames,
            self.total_frames,
            finite_or_zero(self.avg_frame_ms),
            finite_or_zero(self.p95_frame_ms),
            finite_or_zero(self.p99_frame_ms),
            finite_or_zero(self.avg_egui_cpu_ms),
            finite_or_zero(self.avg_gpu_swap_ms),
            finite_or_zero(self.fps_estimate),
            self.dropped_frames,
            self.idle_wakeups_skipped,
            self.last_draw_calls,
            self.last_vertices,
            self.last_triangles,
            self.live_vram_bytes,
            self.live_textures,
            if self.frame_phases_json.is_empty() {
                "{}"
            } else {
                self.frame_phases_json.as_str()
            },
        )
    }
}

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn format_opt_f32(opt: Option<f32>, precision: usize) -> String {
    match opt {
        Some(v) if v.is_finite() => format!("{v:.precision$}"),
        _ => "null".to_string(),
    }
}

/// Parses `utime + stime` (fields 14 and 15, in kernel clock ticks) from a `/proc/self/stat` line.
///
/// Correctly handles process names (`comm`) containing spaces or nested parentheses by locating
/// the final `')'` before splitting the remaining fields.
#[must_use]
pub fn parse_proc_stat_cpu_ticks(stat_line: &str) -> Option<u64> {
    let rparen_idx = stat_line.rfind(')')?;
    let after_comm = stat_line.get(rparen_idx + 1..)?;
    let mut fields = after_comm.split_whitespace();
    // Fields after `(comm)`:
    // 0: state, 1: ppid, ..., 10: cmajflt, 11: utime, 12: stime
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    utime.checked_add(stime)
}

/// Returns the kernel clock ticks per second (`sysconf(_SC_CLK_TCK)`), falling back to `100`.
#[must_use]
pub fn system_clk_tck() -> u64 {
    #[cfg(unix)]
    {
        let val = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if val > 0 { val as u64 } else { 100 }
    }
    #[cfg(not(unix))]
    {
        100
    }
}

/// Reads `/proc/self/stat` and returns `utime + stime` in kernel ticks.
#[must_use]
pub fn read_self_proc_stat_ticks() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_proc_stat_cpu_ticks(&content)
}

/// Tracks process CPU%, frame timings, dropped frames, idle wakeups, and VRAM usage.
#[derive(Debug, Clone)]
pub struct RuntimeTelemetry {
    target_fps: u32,
    vsync_enabled: bool,
    dropped_threshold_ms: f32,
    frames: VecDeque<FrameSample>,
    total_frames: u64,
    idle_wakeups_skipped: u64,
    live_vram_bytes: u64,
    live_textures: u32,
    last_active_animation_at: Option<Instant>,
    last_cpu_sample_at: Option<Instant>,
    last_cpu_ticks: Option<u64>,
    cpu_percent: f32,
    idle_cpu_percent: Option<f32>,
    animating_cpu_percent: Option<f32>,
    phase_profiler: FramePhaseProfiler,
}

impl RuntimeTelemetry {
    /// Creates a new telemetry tracker for the given `target_fps` and `vsync_enabled`.
    #[must_use]
    pub fn new(target_fps: u32, vsync_enabled: bool) -> Self {
        let clamped_fps = target_fps.clamp(MIN_TARGET_FPS, MAX_TARGET_FPS);
        let target_interval_ms = 1000.0_f32 / (clamped_fps as f32);
        Self {
            target_fps: clamped_fps,
            vsync_enabled,
            dropped_threshold_ms: target_interval_ms * 1.5,
            frames: VecDeque::with_capacity(TELEMETRY_WINDOW_FRAMES),
            total_frames: 0,
            idle_wakeups_skipped: 0,
            live_vram_bytes: 0,
            live_textures: 0,
            last_active_animation_at: None,
            last_cpu_sample_at: None,
            last_cpu_ticks: None,
            cpu_percent: 0.0,
            idle_cpu_percent: None,
            animating_cpu_percent: None,
            phase_profiler: FramePhaseProfiler::new(),
        }
    }

    /// Updates `PowerMode` tracking based on `egui`'s latest `repaint_delay`.
    pub fn record_repaint_delay(&mut self, now: Instant, delay: Duration) {
        if delay <= ANIMATION_DELAY_THRESHOLD {
            self.last_active_animation_at = Some(now);
        }
    }

    /// Returns the current [`PowerMode`] (`Animating` if an active `repaint_delay <= 100ms`
    /// occurred within [`ANIMATION_MODE_WINDOW`], otherwise `Idle`).
    #[must_use]
    pub fn power_mode(&self, now: Instant) -> PowerMode {
        match self.last_active_animation_at {
            Some(ts) if now.saturating_duration_since(ts) <= ANIMATION_MODE_WINDOW => {
                PowerMode::Animating
            }
            _ => PowerMode::Idle,
        }
    }

    /// Records a zero-allocation per-frame phase breakdown sample.
    #[inline]
    pub fn record_phase_sample(&mut self, sample: FramePhaseSample) {
        self.phase_profiler.record(sample);
    }

    /// Returns a reference to the fixed-size [`FramePhaseProfiler`].
    #[must_use]
    pub const fn phase_profiler(&self) -> &FramePhaseProfiler {
        &self.phase_profiler
    }

    /// Serializes the full runtime telemetry (including `frame_phases`) to a compact JSON fragment.
    #[must_use]
    pub fn to_json_fragment(&self, now: Instant) -> String {
        self.snapshot(now).to_json_fragment()
    }

    /// Records a rendered frame sample into the 120-frame sliding window.
    pub fn record_frame(&mut self, sample: FrameSample) {
        if self.frames.len() >= TELEMETRY_WINDOW_FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back(sample);
        self.total_frames = self.total_frames.saturating_add(1);
    }

    /// Increments the counter of event-loop wakeups that skipped rendering because the UI was idle.
    pub fn record_idle_wakeup_skipped(&mut self) {
        self.idle_wakeups_skipped = self.idle_wakeups_skipped.saturating_add(1);
    }

    /// Updates live GPU texture count and estimated VRAM usage in bytes.
    pub fn update_vram_stats(&mut self, live_textures: u32, live_vram_bytes: u64) {
        self.live_textures = live_textures;
        self.live_vram_bytes = live_vram_bytes;
    }

    /// Samples `/proc/self/stat` and updates CPU% using `system_clk_tck()`.
    pub fn sample_process_cpu(&mut self, now: Instant) {
        if let Some(ticks) = read_self_proc_stat_ticks() {
            self.sample_cpu_with_ticks(now, ticks, system_clk_tck());
        }
    }

    /// Updates CPU% from an explicit kernel tick count and `clk_tck` (useful for deterministic tests).
    pub fn sample_cpu_with_ticks(&mut self, now: Instant, cpu_ticks: u64, clk_tck: u64) {
        if let (Some(prev_at), Some(prev_ticks)) = (self.last_cpu_sample_at, self.last_cpu_ticks) {
            let wall_dt = now.saturating_duration_since(prev_at).as_secs_f64();
            if wall_dt > 0.0 && clk_tck > 0 {
                let delta_ticks = cpu_ticks.saturating_sub(prev_ticks);
                let cpu_dt = (delta_ticks as f64) / (clk_tck as f64);
                let pct = ((cpu_dt / wall_dt) * 100.0) as f32;
                self.cpu_percent = pct;
                match self.power_mode(now) {
                    PowerMode::Idle => self.idle_cpu_percent = Some(pct),
                    PowerMode::Animating => self.animating_cpu_percent = Some(pct),
                }
            }
        }
        self.last_cpu_sample_at = Some(now);
        self.last_cpu_ticks = Some(cpu_ticks);
    }

    /// Computes a [`TelemetrySnapshot`] over the current 120-frame window.
    #[must_use]
    pub fn snapshot(&self, now: Instant) -> TelemetrySnapshot {
        let count = self.frames.len();
        let (avg_frame_ms, p95_frame_ms, p99_frame_ms, avg_egui_cpu_ms, avg_gpu_swap_ms, dropped) =
            if count == 0 {
                (0.0, 0.0, 0.0, 0.0, 0.0, 0)
            } else {
                let mut totals: Vec<f32> = Vec::with_capacity(count);
                let mut sum_total = 0.0_f64;
                let mut sum_egui = 0.0_f64;
                let mut sum_gpu = 0.0_f64;
                let mut dropped_count = 0_u64;

                for f in &self.frames {
                    totals.push(f.frame_total_ms);
                    sum_total += f64::from(f.frame_total_ms);
                    sum_egui += f64::from(f.egui_cpu_ms);
                    sum_gpu += f64::from(f.gpu_submit_and_swap_ms);
                    if f.frame_total_ms > self.dropped_threshold_ms {
                        dropped_count = dropped_count.saturating_add(1);
                    }
                }

                totals.sort_by(f32::total_cmp);
                let n = count as f64;
                (
                    (sum_total / n) as f32,
                    percentile_nearest_rank(&totals, 95.0),
                    percentile_nearest_rank(&totals, 99.0),
                    (sum_egui / n) as f32,
                    (sum_gpu / n) as f32,
                    dropped_count,
                )
            };

        let fps_estimate = if avg_frame_ms > 0.0 {
            1000.0 / avg_frame_ms
        } else {
            0.0
        };

        let last = self.frames.back().copied();

        TelemetrySnapshot {
            power_mode: self.power_mode(now),
            target_fps: self.target_fps,
            vsync_enabled: self.vsync_enabled,
            cpu_percent: self.cpu_percent,
            idle_cpu_percent: self.idle_cpu_percent,
            animating_cpu_percent: self.animating_cpu_percent,
            window_frames: count,
            total_frames: self.total_frames,
            avg_frame_ms,
            p95_frame_ms,
            p99_frame_ms,
            avg_egui_cpu_ms,
            avg_gpu_swap_ms,
            fps_estimate,
            dropped_frames: dropped,
            idle_wakeups_skipped: self.idle_wakeups_skipped,
            last_draw_calls: last.map_or(0, |f| f.draw_calls),
            last_vertices: last.map_or(0, |f| f.vertices),
            last_triangles: last.map_or(0, |f| f.triangles),
            live_vram_bytes: self.live_vram_bytes,
            live_textures: self.live_textures,
            frame_phases_json: self.phase_profiler.to_json_fragment(),
        }
    }
}

fn percentile_nearest_rank(sorted: &[f32], percentile: f64) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_fps_parses_and_clamps() {
        assert_eq!(parse_target_fps(None), 80);
        assert_eq!(parse_target_fps(Some("invalid")), 80);
        assert_eq!(parse_target_fps(Some("5")), 15);
        assert_eq!(parse_target_fps(Some("30")), 30);
        assert_eq!(parse_target_fps(Some("240")), 120);
    }

    #[test]
    fn frame_pacer_idle_returns_500ms_and_skips_render() {
        let now = Instant::now();
        let mut pacer = FramePacer::new(60, true);
        // Consume initial dirty frame with Duration::MAX (idle).
        pacer.record_repaint_delay(now, Duration::MAX);

        assert!(pacer.is_idle());
        assert!(!pacer.should_render_now(now, false, false));
        assert_eq!(pacer.compute_wait_timeout_ms(now, false), 500);
    }

    #[test]
    fn frame_pacer_renders_on_input_or_mark_dirty() {
        let now = Instant::now();
        let mut pacer = FramePacer::new(60, true);
        pacer.record_repaint_delay(now, Duration::MAX);

        // Input or SdlWaker wakeup triggers immediate render.
        assert!(pacer.should_render_now(now, false, true));

        // mark_dirty triggers immediate render and 0ms wait timeout (with vsync).
        pacer.mark_dirty();
        assert!(pacer.should_render_now(now, false, false));
        assert_eq!(pacer.compute_wait_timeout_ms(now, false), 0);
    }

    #[test]
    fn frame_pacer_background_never_renders_even_when_dirty() {
        let now = Instant::now();
        let mut pacer = FramePacer::new(60, true);
        pacer.mark_dirty();

        assert!(!pacer.should_render_now(now, true, true));
        assert!(!pacer.should_render_now(now, true, false));
        assert_eq!(pacer.compute_wait_timeout_ms(now, true), 500);
    }

    #[test]
    fn frame_pacer_animation_16ms_timeout_and_deadline() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(60, true);
        pacer.record_repaint_delay(t0, Duration::from_millis(16));

        assert!(!pacer.should_render_now(t0, false, false));
        assert_eq!(pacer.compute_wait_timeout_ms(t0, false), 16);

        let t_mid = t0 + Duration::from_millis(6);
        assert!(!pacer.should_render_now(t_mid, false, false));
        assert_eq!(pacer.compute_wait_timeout_ms(t_mid, false), 10);

        let t_due = t0 + Duration::from_millis(16);
        assert!(pacer.should_render_now(t_due, false, false));
        assert_eq!(pacer.compute_wait_timeout_ms(t_due, false), 0);
    }

    #[test]
    fn frame_pacer_without_vsync_avoids_zero_ms_busy_loop() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(60, false);
        pacer.record_repaint_delay(t0, Duration::ZERO);

        // Immediately after a frame without vsync, wait timeout must respect ~16ms frame interval.
        let wait_ms = pacer.compute_wait_timeout_ms(t0 + Duration::from_millis(2), false);
        assert!(
            (14..=15).contains(&wait_ms),
            "expected 14..=15ms wait without vsync, got {wait_ms}"
        );

        // After the full interval elapses, timeout drops to 0ms.
        let after_interval = t0 + Duration::from_millis(17);
        assert_eq!(pacer.compute_wait_timeout_ms(after_interval, false), 0);
    }

    #[test]
    fn parse_proc_stat_handles_spaces_and_parentheses_in_comm() {
        // Real /proc/self/stat format with spaces & parens inside comm:
        // pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime ...
        let line = "4219 (spotifast (webOS 3.5) main) S 1 4219 4219 0 -1 4194304 1234 0 5 0 150 45 0 0 20 0 4 0 99999";
        assert_eq!(parse_proc_stat_cpu_ticks(line), Some(195));

        let simple = "100 (spotifast) R 1 100 100 0 -1 0 10 0 0 0 42 8 0 0";
        assert_eq!(parse_proc_stat_cpu_ticks(simple), Some(50));

        assert_eq!(parse_proc_stat_cpu_ticks("malformed"), None);
        assert_eq!(parse_proc_stat_cpu_ticks("1 (a) S 1 2 3"), None);
    }

    #[test]
    fn telemetry_percentiles_dropped_frames_power_mode_and_json() {
        let t0 = Instant::now();
        let mut tel = RuntimeTelemetry::new(60, true);

        // 100 frames: 95 frames at 10ms, 4 frames at 26ms (> 1.5 * 16.67ms = 25ms -> dropped),
        // 1 frame at 40ms (also dropped).
        for i in 0..100 {
            let total_ms = if i < 95 {
                10.0
            } else if i < 99 {
                26.0
            } else {
                40.0
            };
            tel.record_frame(FrameSample {
                frame_total_ms: total_ms,
                egui_cpu_ms: 3.0,
                gpu_submit_and_swap_ms: total_ms - 3.0,
                draw_calls: 12,
                vertices: 480,
                triangles: 240,
            });
        }
        tel.record_idle_wakeup_skipped();
        tel.record_idle_wakeup_skipped();
        tel.update_vram_stats(4, 2_097_152);

        // Active animation repaint_delay <= 100ms puts telemetry in Animating mode.
        tel.record_repaint_delay(t0, Duration::from_millis(16));
        assert_eq!(
            tel.power_mode(t0 + Duration::from_millis(100)),
            PowerMode::Animating
        );

        // Sample CPU ticks: +50 ticks in 1.0s at 100 Hz = 50% CPU.
        tel.sample_cpu_with_ticks(t0, 1000, 100);
        tel.sample_cpu_with_ticks(t0 + Duration::from_secs(1), 1050, 100);
        // Wait: at t0 + 1s, >500ms passed since t0 animation, so mode transitioned to Idle.
        let snap_idle = tel.snapshot(t0 + Duration::from_secs(1));
        assert_eq!(snap_idle.power_mode, PowerMode::Idle);
        assert_eq!(snap_idle.window_frames, 100);
        assert_eq!(snap_idle.total_frames, 100);
        assert_eq!(snap_idle.dropped_frames, 5);
        assert_eq!(snap_idle.idle_wakeups_skipped, 2);
        assert!((snap_idle.p95_frame_ms - 10.0).abs() < 0.001);
        assert!((snap_idle.p99_frame_ms - 26.0).abs() < 0.001);
        assert!((snap_idle.cpu_percent - 50.0).abs() < 0.01);
        assert_eq!(snap_idle.live_vram_bytes, 2_097_152);
        assert_eq!(snap_idle.live_textures, 4);

        let json = snap_idle.to_json_fragment();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(json.contains("\"power_mode\":\"idle\""));
        assert!(json.contains("\"dropped_frames\":5"));
        assert!(json.contains("\"p95_frame_ms\":10.000"));
        assert!(json.contains("\"p99_frame_ms\":26.000"));
        assert!(json.contains("\"live_vram_bytes\":2097152"));
        assert!(json.contains("\"frame_phases\":{"));
    }

    #[test]
    fn frame_phase_profiler_ring_buffer_percentiles_and_json() {
        let mut profiler = FramePhaseProfiler::new();
        assert!(profiler.is_empty());
        assert_eq!(profiler.p50_ms(), 0.0);
        assert_eq!(profiler.effective_fps_p95(), 0.0);

        for i in 0..140_u32 {
            let total_us = if i < 130 {
                8_000
            } else if i < 138 {
                12_000
            } else {
                20_000
            };
            profiler.record(FramePhaseSample {
                input_us: 200,
                bridge_sync_us: 300,
                ui_build_us: 3_000,
                tessellate_us: 1_500,
                gpu_upload_us: 500,
                gpu_draw_us: 2_000,
                swap_us: 500,
                total_us,
                draw_calls: 24,
                triangles: 1_200,
                u32_to_u16_downcasts: 24,
                texture_uploads: 1,
            });
        }

        assert_eq!(profiler.len(), FRAME_PHASE_RING_CAPACITY);
        assert_eq!(profiler.total_recorded(), 140);
        assert!((profiler.p50_ms() - 8.0).abs() < 0.001);
        assert!((profiler.p95_ms() - 12.0).abs() < 0.001);
        assert!((profiler.p99_ms() - 20.0).abs() < 0.001);
        assert!((profiler.effective_fps_p95() - (1000.0 / 12.0)).abs() < 0.05);
        assert_eq!(profiler.over_16_6ms_count(), 2);

        let frag = profiler.to_json_fragment();
        assert!(frag.contains("\"samples\":120"));
        assert!(frag.contains("\"over_16_6ms_count\":2"));
        assert!(frag.contains("\"last_u32_to_u16_downcasts\":24"));
    }
}
