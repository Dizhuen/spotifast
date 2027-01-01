use super::*;

/// Result of feeding a pre-volume, post-EQ/Limiter/Resampler stereo packet into the crossfade
/// engine during the capture/wait phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStep {
    /// Not capturing — proceed with normal playback pipeline.
    PassThrough,
    /// Packet is part of the live cushion (first `cushion_len` interleaved samples must be
    /// played normally through volume/sleep/ring); any remaining samples were already captured
    /// into the outgoing tail.
    CushionSlice {
        cushion_len: usize,
        /// Yield briefly (`3 ms`) every few packets so cushion fill never starves TV UI.
        should_yield: bool,
    },
    /// Entire packet was absorbed into the outgoing tail (do not push to live ring).
    AbsorbedIntoTail {
        /// Whether caller should yield briefly (`3 ms`) to pace CPU decode burst.
        should_yield: bool,
    },
    /// Tail is already full and waiting for Track B handoff — drop packet before DSP.
    DropWaitingHandoff,
}

/// Per-sink crossfade DSP & buffer engine owned exclusively by the audio sink thread.
pub struct CrossfadeEngine {
    pub(super) bus: Arc<AudioRuntimeBus>,
    pub(super) capture_seen: u64,
    pub(super) cancel_seen: u64,
    pub(super) capturing: bool,
    pub(super) waiting_handoff: bool,
    pub(super) mixing: bool,
    pub(super) target_samples: usize,
    pub(super) tail: Vec<i16>,
    pub(super) tail_sample_rate: u32,
    pub(super) capture_packets: u32,
    pub(super) mix_pos_frames: usize,
    pub(super) mix_total_frames: usize,
    pub(super) active_curve: CrossfadeCurve,
    pub(super) smart_silence_active: bool,
    pub(super) leading_silence_skipped_frames: usize,
    pub(super) max_leading_silence_frames: usize,
    pub(super) underruns_at_handoff: u64,
    pub(super) target_cushion_samples: usize,
    pub(super) cushion_pushed_samples: usize,
    pub(super) capture_started_at: Option<std::time::Instant>,
    pub(super) last_yield_at: Option<std::time::Instant>,
    pub(super) mix_started_at: Option<std::time::Instant>,
    pub(super) cushion_logged: bool,
}

impl Default for CrossfadeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CrossfadeEngine {
    pub fn new() -> Self {
        Self::with_bus(Arc::clone(default_audio_bus()))
    }

    pub fn with_bus(bus: Arc<AudioRuntimeBus>) -> Self {
        let last_cap = bus.crossfade_capture_seq.load(Ordering::Acquire);
        let last_can = bus.crossfade_cancel_seq.load(Ordering::Acquire);
        Self {
            bus,
            capture_seen: last_cap,
            cancel_seen: last_can,
            capturing: false,
            waiting_handoff: false,
            mixing: false,
            target_samples: 0,
            tail: Vec::new(),
            tail_sample_rate: 48_000,
            capture_packets: 0,
            mix_pos_frames: 0,
            mix_total_frames: 0,
            active_curve: CrossfadeCurve::EqualPower,
            smart_silence_active: true,
            leading_silence_skipped_frames: 0,
            max_leading_silence_frames: 0,
            underruns_at_handoff: 0,
            target_cushion_samples: 0,
            cushion_pushed_samples: 0,
            capture_started_at: None,
            last_yield_at: None,
            mix_started_at: None,
            cushion_logged: false,
        }
    }

    /// Ultra-cheap fast-path check: returns `true` only if there is any pending control signal
    /// or local active state. When crossfade is idle, costs 1 `Relaxed` load.
    #[inline(always)]
    pub fn is_idle_fast(&self) -> bool {
        !self.capturing
            && !self.waiting_handoff
            && !self.mixing
            && self.bus.crossfade_phase.load(Ordering::Relaxed) == PHASE_IDLE
    }

    #[inline(always)]
    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    #[inline]
    pub fn is_waiting_handoff(&self) -> bool {
        self.waiting_handoff
    }

    #[inline]
    pub fn is_mixing(&self) -> bool {
        self.mixing
    }

    #[inline]
    pub fn mix_pos_frames(&self) -> usize {
        self.mix_pos_frames
    }

    #[inline]
    pub fn mix_total_frames(&self) -> usize {
        self.mix_total_frames
    }

    #[inline]
    pub fn has_tail(&self) -> bool {
        !self.tail.is_empty()
    }

    /// Returns `true` if `stop()` should preserve the live ring and captured tail rather than
    /// flushing (because a crossfade handoff is in flight and has not been cancelled).
    pub fn should_preserve_on_stop(&mut self) -> bool {
        // Poll cancellation FIRST so a `cancel_crossfade_on(&self.bus)` issued right before `sink.stop()`
        // is honored immediately without waiting for another `write()`.
        self.poll_cancel();

        // If Track B ended mid-crossfade, finish/clear mixing so Track A's leftover tail never
        // bleeds into Track C.
        if self.mixing {
            self.clear();
            return false;
        }

        let preserve = (self.capturing || self.waiting_handoff)
            && !self.tail.is_empty()
            && is_crossfade_capturing_or_ready_on(&self.bus);
        if preserve {
            self.capturing = false;
            self.waiting_handoff = true;
            if self.smart_silence_active {
                self.trim_tail_silence();
            }
            if self.bus.crossfade_phase.load(Ordering::Acquire) == PHASE_CAPTURING {
                self.bus
                    .crossfade_phase
                    .store(PHASE_TAIL_READY, Ordering::Release);
            }
        }
        preserve
    }

    /// Polls `self.bus.crossfade_cancel_seq` and clears local state only if a cancellation happened
    /// *after* the latest capture request (preventing a stale idle-time cancel from swallowing
    /// a newly issued `begin_crossfade_capture()`).
    #[inline]
    pub fn poll_cancel(&mut self) -> bool {
        let cancel_seq = self.bus.crossfade_cancel_seq.load(Ordering::Acquire);
        if cancel_seq != self.cancel_seen {
            self.cancel_seen = cancel_seq;
            let capture_seq = self.bus.crossfade_capture_seq.load(Ordering::Acquire);
            if cancel_seq > capture_seq {
                self.capture_seen = capture_seq;
                self.clear();
                return true;
            }
            // A newer capture was issued after this stale cancel: drop only obsolete local
            // state without advancing `self.capture_seen` or clobbering `PHASE_CAPTURING`.
            self.capturing = false;
            self.waiting_handoff = false;
            self.mixing = false;
            self.tail.clear();
        }
        false
    }

    /// Clears all local crossfade state and trims tail memory if crossfade was shrunk/disabled.
    pub fn clear(&mut self) {
        self.capturing = false;
        self.waiting_handoff = false;
        self.mixing = false;
        self.target_samples = 0;
        self.capture_packets = 0;
        self.mix_pos_frames = 0;
        self.mix_total_frames = 0;
        self.leading_silence_skipped_frames = 0;
        self.tail.clear();

        // Keep memory footprint tight on 1 GB RAM webOS TVs:
        // shrink immediately when disabled, or when capacity exceeds 2x current configured target.
        let cf_ms = crossfade_ms_on(&self.bus);
        if cf_ms == 0 {
            self.tail.shrink_to(0);
        } else {
            let max_needed = ((cf_ms as usize).saturating_mul(self.tail_sample_rate as usize)
                / 1_000)
                .saturating_mul(2)
                .saturating_add(4_096);
            if self.tail.capacity() > max_needed.saturating_mul(2) {
                self.tail.shrink_to(max_needed);
            }
        }

        self.bus
            .crossfade_tail_captured_samples
            .store(0, Ordering::Release);
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
        if self.bus.crossfade_phase.load(Ordering::Acquire) != PHASE_IDLE {
            let _ = self.bus.crossfade_phase.compare_exchange(
                PHASE_MIXING,
                PHASE_IDLE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// Activates crossfade mixing from `Sink::start()`, which `librespot` may invoke for
    /// incoming Track B *before* `PlayerEvent::TrackChanged` arrives on the async event loop.
    ///
    /// Returns `true` if mixing just activated (caller MUST reset EQ/Limiter/Resampler).
    pub fn try_activate_on_start(
        &mut self,
        output_sample_rate: u32,
        current_underruns: u64,
    ) -> bool {
        self.poll_cancel();
        if self.mixing {
            return false;
        }
        let phase = self.bus.crossfade_phase.load(Ordering::Acquire);
        let eligible = phase == PHASE_HANDOFF_ARMED
            || self.waiting_handoff
            || self.capturing
            || matches!(phase, PHASE_CAPTURING | PHASE_TAIL_READY);
        if !eligible || self.tail.len() < 4 {
            return false;
        }
        self.bus
            .crossfade_phase
            .store(PHASE_MIXING, Ordering::Release);
        self.finish_activate_mixing(output_sample_rate, current_underruns)
    }

    /// Checks whether a handoff has been armed for incoming Track B inside `Sink::write()`.
    ///
    /// Returns `true` if mixing just activated (caller MUST reset EQ/Limiter/Resampler so zero
    /// stale Track A delay-line audio leaks into Track B!).
    pub fn try_activate_handoff(
        &mut self,
        output_sample_rate: u32,
        current_underruns: u64,
    ) -> bool {
        self.poll_cancel();

        if self.mixing {
            return false;
        }

        if self.bus.crossfade_phase.load(Ordering::Acquire) != PHASE_HANDOFF_ARMED {
            return false;
        }

        if self
            .bus
            .crossfade_phase
            .compare_exchange(
                PHASE_HANDOFF_ARMED,
                PHASE_MIXING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        self.finish_activate_mixing(output_sample_rate, current_underruns)
    }

    fn finish_activate_mixing(&mut self, output_sample_rate: u32, current_underruns: u64) -> bool {
        if self.tail.len() < 4 {
            // Nothing meaningful to blend — fall back to clean Track B start.
            self.clear();
            return false;
        }

        let underrun_delta = current_underruns.saturating_sub(self.underruns_at_handoff);
        if underrun_delta > 0 {
            crate::platform::webos::log_server::push_log(
                "WARN",
                &format!(
                    "[XFADE] Mixing after {underrun_delta} underrun callbacks during slow load (ring={}ms)",
                    crate::platform::webos::audio::current_ring_buffered_ms()
                ),
            );
        }

        if self.smart_silence_active {
            self.trim_tail_silence();
        }

        let total_frames = self.tail.len() / 2;
        if total_frames < 2 {
            self.clear();
            return false;
        }

        self.capturing = false;
        self.waiting_handoff = false;
        self.mixing = true;
        self.mix_pos_frames = 0;
        self.mix_total_frames = total_frames;
        self.active_curve = crossfade_curve_on(&self.bus);
        self.smart_silence_active = crossfade_smart_silence_on(&self.bus);
        self.leading_silence_skipped_frames = 0;
        self.max_leading_silence_frames = ((output_sample_rate.max(8_000) as usize)
            * MAX_LEADING_SILENCE_SKIP_MS as usize)
            / 1_000;
        self.mix_started_at = Some(std::time::Instant::now());
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
        let dur_ms = (total_frames as u64 * 1_000) / output_sample_rate.max(8_000) as u64;
        crate::platform::webos::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Mixing started: frames={total_frames} ({dur_ms}ms), curve={:?}, smart_silence={}, ring={}ms",
                self.active_curve,
                self.smart_silence_active,
                crate::platform::webos::audio::current_ring_buffered_ms(),
            ),
        );
        true
    }

    /// Polls for a new `begin_crossfade_capture()` trigger.
    ///
    /// Computes the exact cushion delta `needed_cushion = target_cushion - already_buffered`
    /// so we NEVER overflow the SPSC ring buffer or bloat latency beyond `CROSSFADE_CUSHION_MS`.
    pub fn poll_capture_trigger(
        &mut self,
        output_sample_rate: u32,
        ring_buffered_samples: usize,
        current_underruns: u64,
    ) {
        self.poll_cancel();

        let cap_seq = self.bus.crossfade_capture_seq.load(Ordering::Acquire);
        if cap_seq == self.capture_seen {
            return;
        }
        self.capture_seen = cap_seq;

        let cf_ms = crossfade_ms_on(&self.bus);
        if cf_ms == 0 {
            self.clear();
            return;
        }

        let out_rate = output_sample_rate.max(8_000) as usize;
        let target_samples = ((cf_ms as usize).saturating_mul(out_rate) / 1_000)
            .saturating_mul(2)
            .min((MAX_CROSSFADE_MS as usize) * 96 * 2);

        let cushion_ms = effective_cushion_ms(cf_ms);
        let target_cushion_samples =
            ((cushion_ms as usize).saturating_mul(out_rate) / 1_000).saturating_mul(2);

        self.tail.clear();
        if self.tail.capacity() < target_samples {
            self.tail.reserve(target_samples - self.tail.len());
        }
        self.tail_sample_rate = output_sample_rate.max(8_000);
        self.target_samples = target_samples;
        let needed_cushion = target_cushion_samples.saturating_sub(ring_buffered_samples);
        self.target_cushion_samples = target_cushion_samples;
        self.cushion_pushed_samples = 0;
        self.capturing = true;
        self.waiting_handoff = false;
        self.mixing = false;
        self.capture_packets = 0;
        self.mix_pos_frames = 0;
        self.mix_total_frames = 0;
        self.smart_silence_active = crossfade_smart_silence_on(&self.bus);
        self.underruns_at_handoff = current_underruns;
        let now = std::time::Instant::now();
        self.capture_started_at = Some(now);
        self.last_yield_at = Some(now);
        self.cushion_logged = false;

        self.bus
            .crossfade_tail_sample_rate
            .store(self.tail_sample_rate, Ordering::Release);
        crate::platform::webos::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Capture armed: cf={}ms, target_samples={}, needed_cushion_samples={} (ring_buf={}), rate={}",
                cf_ms, target_samples, needed_cushion, ring_buffered_samples, out_rate
            ),
        );
        self.bus
            .crossfade_tail_captured_samples
            .store(0, Ordering::Release);
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
    }

    /// Processes a post-EQ/Limiter/Resampler (pre-volume!) stereo `f32` packet during capture.
    ///
    /// - Cushion samples are returned via `CaptureStep::CushionSlice { cushion_len }` so the
    ///   caller applies live volume + sleep fade + ring push.
    /// - Tail samples are quantized symmetrically (`±32767`) into `self.tail` **pre-volume**,
    ///   so any live volume/sleep changes during the 1–12 s crossfade affect both tracks equally.
    pub fn process_capture_packet(
        &mut self,
        resampled_stereo: &[f32],
        ring_buffered_samples: usize,
        _current_underruns: u64,
    ) -> CaptureStep {
        if self.poll_cancel() {
            return CaptureStep::PassThrough;
        }
        if self.waiting_handoff {
            return CaptureStep::DropWaitingHandoff;
        }
        if !self.capturing {
            return CaptureStep::PassThrough;
        }

        let mut offset = 0usize;
        let mut cushion_len = 0usize;

        // Dynamic net cushion: fill live ring until it genuinely holds `target_cushion_samples`
        // (compensating for real-time SDL2 drain during cushion fill), capped at 1.5x target.
        let max_cushion_push = self.target_cushion_samples.saturating_mul(3) / 2;
        if self.tail.is_empty()
            && ring_buffered_samples < self.target_cushion_samples
            && self.cushion_pushed_samples < max_cushion_push
        {
            let deficit = self
                .target_cushion_samples
                .saturating_sub(ring_buffered_samples)
                .min(max_cushion_push.saturating_sub(self.cushion_pushed_samples));
            let take = (resampled_stereo.len().min(deficit)) & !1;
            if take > 0 {
                cushion_len = take;
                self.cushion_pushed_samples = self.cushion_pushed_samples.saturating_add(take);
                offset = take;
            }
        }

        if offset < resampled_stereo.len() {
            let remaining_needed = self.target_samples.saturating_sub(self.tail.len());
            let tail_slice = &resampled_stereo[offset..];
            let take = tail_slice.len().min(remaining_needed) & !1;
            self.tail.reserve(take);
            for &s in &tail_slice[..take] {
                self.tail.push(f32_to_s16_symmetric(s));
            }
            self.bus.crossfade_tail_captured_samples.store(
                self.tail.len().min(u32::MAX as usize) as u32,
                Ordering::Release,
            );

            if !self.cushion_logged {
                self.cushion_logged = true;
                let elapsed_ms = self
                    .capture_started_at
                    .map(|t| t.elapsed().as_millis())
                    .unwrap_or(0);
                crate::platform::webos::log_server::push_log(
                    "INFO",
                    &format!(
                        "[XFADE] Cushion filled in {elapsed_ms}ms (ring={}ms)",
                        crate::platform::webos::audio::current_ring_buffered_ms()
                    ),
                );
            }
            if self.tail.len() >= self.target_samples {
                let raw_samples = self.tail.len();
                if self.smart_silence_active {
                    self.trim_tail_silence();
                }
                let final_samples = self.tail.len();
                self.capturing = false;
                self.waiting_handoff = true;
                let elapsed_ms = self
                    .capture_started_at
                    .map(|t| t.elapsed().as_millis())
                    .unwrap_or(0);
                crate::platform::webos::log_server::push_log(
                    "INFO",
                    &format!(
                        "[XFADE] Tail ready in {elapsed_ms}ms: raw={raw_samples} trimmed={final_samples} samples, ring={}ms",
                        crate::platform::webos::audio::current_ring_buffered_ms()
                    ),
                );
                // Only transition CAPTURING -> TAIL_READY so a concurrent cancel_crossfade_on(&self.bus)
                // setting PHASE_IDLE can never be resurrected.
                let _ = self.bus.crossfade_phase.compare_exchange(
                    PHASE_CAPTURING,
                    PHASE_TAIL_READY,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }

        self.capture_packets = self.capture_packets.wrapping_add(1);
        // Wall-clock-budgeted cooperative yield every 12 ms (invariant to Vorbis short blocks
        // and immune to ARMv7 Linux timer_slack on thread::sleep).
        let should_yield = if self.capturing {
            let now = std::time::Instant::now();
            let due = self.last_yield_at.is_none_or(|t| {
                now.saturating_duration_since(t) >= std::time::Duration::from_millis(12)
            });
            if due {
                self.last_yield_at = Some(now);
            }
            due
        } else {
            false
        };
        if cushion_len > 0 {
            CaptureStep::CushionSlice {
                cushion_len,
                should_yield,
            }
        } else {
            CaptureStep::AbsorbedIntoTail { should_yield }
        }
    }

    /// Blends an incoming Track B stereo `f32` packet (post-EQ/Limiter/Resampler, pre-volume)
    /// in-place with the captured outgoing Track A tail using 64-frame NEON-friendly micro-blocks
    /// and $C^1$ soft-knee headroom protection.
    ///
    /// Returns `true` if the packet was pure leading digital silence and was skipped by Smart
    /// Silence (caller should return `Ok(())` without pushing this silent packet to the ring).
    pub fn mix_incoming_in_place(&mut self, incoming_stereo: &mut [f32]) -> bool {
        if !self.mixing {
            return false;
        }

        let packet_frames = incoming_stereo.len() / 2;
        if packet_frames == 0 {
            return false;
        }

        // Smart Silence: skip pure leading digital silence at the start of Track B (strictly
        // capped at MAX_LEADING_SILENCE_SKIP_MS so quiet intros are never swallowed).
        if self.smart_silence_active
            && self.mix_pos_frames == 0
            && self.leading_silence_skipped_frames < self.max_leading_silence_frames
            && is_packet_digital_silence(incoming_stereo)
        {
            self.leading_silence_skipped_frames += packet_frames;
            return true;
        }

        let total_frames = self.mix_total_frames.max(1);
        let inv_total = 1.0 / (total_frames as f32);
        let lut = curve_lut(self.active_curve);

        let mut frame_offset = 0usize;
        while frame_offset < packet_frames && self.mix_pos_frames < total_frames {
            let remaining_in_packet = packet_frames - frame_offset;
            let remaining_in_tail = total_frames - self.mix_pos_frames;
            let block_frames = remaining_in_packet
                .min(remaining_in_tail)
                .min(MIX_BLOCK_FRAMES);

            let t0 = (self.mix_pos_frames as f32) * inv_total;
            let t1 = ((self.mix_pos_frames + block_frames) as f32 * inv_total).min(1.0);
            let (g_out_0, g_in_0) = lut.sample(t0);
            let (g_out_1, g_in_1) = lut.sample(t1);

            let inv_block = if block_frames == MIX_BLOCK_FRAMES {
                1.0 / (MIX_BLOCK_FRAMES as f32)
            } else {
                1.0 / (block_frames as f32)
            };
            let dg_out = (g_out_1 - g_out_0) * inv_block;
            let dg_in = (g_in_1 - g_in_0) * inv_block;

            let in_start = frame_offset * 2;
            let in_end = in_start + block_frames * 2;
            let tail_start = self.mix_pos_frames * 2;
            let tail_end = tail_start + block_frames * 2;

            let in_block = &mut incoming_stereo[in_start..in_end];
            let tail_block = &self.tail[tail_start..tail_end];

            // Inner micro-block loop: zero trig, zero division, zero branches, zero bounds checks.
            // LLVM auto-vectorizes this cleanly to ARMv7 NEON vmla.f32.
            let mut g_out = g_out_0;
            let mut g_in = g_in_0;
            for (in_lr, tail_lr) in in_block
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(tail_block.as_chunks::<2>().0.iter())
            {
                let tl = (tail_lr[0] as f32) * INV_I16_MAX;
                let tr = (tail_lr[1] as f32) * INV_I16_MAX;
                in_lr[0] = tl * g_out + in_lr[0] * g_in;
                in_lr[1] = tr * g_out + in_lr[1] * g_in;
                g_out += dg_out;
                g_in += dg_in;
            }

            // Only run soft-knee headroom protection when the gain sum can exceed 1.0
            // (skipped completely for Linear curve and near curve endpoints!).
            if (g_out_0 + g_in_0) > 1.0001 || (g_out_1 + g_in_1) > 1.0001 {
                for s in in_block.iter_mut() {
                    *s = soft_knee_limit(*s);
                }
            }

            frame_offset += block_frames;
            self.mix_pos_frames += block_frames;
        }

        if self.mix_pos_frames >= total_frames {
            self.mixing = false;
            self.tail.clear();
            let elapsed_ms = self
                .mix_started_at
                .take()
                .map(|t| t.elapsed().as_millis())
                .unwrap_or(0);
            crate::platform::webos::log_server::push_log(
                "INFO",
                &format!(
                    "[XFADE] Mixing completed in {elapsed_ms}ms (frames={total_frames}, skipped_silence_frames={}, ring={}ms)",
                    self.leading_silence_skipped_frames,
                    crate::platform::webos::audio::current_ring_buffered_ms(),
                ),
            );
            let cf_ms = crossfade_ms_on(&self.bus);
            if cf_ms == 0 {
                self.tail.shrink_to(0);
            }
            self.bus
                .crossfade_tail_captured_samples
                .store(0, Ordering::Release);
            self.bus
                .crossfade_progress_per_mille
                .store(1_000, Ordering::Release);
            self.bus
                .crossfade_phase
                .store(PHASE_IDLE, Ordering::Release);
        } else {
            // Avoid 64-bit integer division (`__aeabi_uldivmod`) on Cortex-A9: use VFPv3 f32.
            let permille = ((self.mix_pos_frames as f32) * inv_total * 1_000.0) as u32;
            self.bus
                .crossfade_progress_per_mille
                .store(permille.min(999), Ordering::Relaxed);
        }

        false
    }

    /// Scans `self.tail` backward in 10 ms stereo blocks and trims trailing dead air below
    /// `-48 dBFS` while preserving at least `400 ms` (or the full tail if shorter) plus a
    /// `20 ms` reverb safety margin. Runs once per track transition (< 50 µs on Cortex-A9).
    pub(super) fn trim_tail_silence(&mut self) {
        let rate = self.tail_sample_rate.max(8_000) as usize;
        let chunk_samples = ((rate / 100) * 2).max(2); // 10 ms stereo
        let min_keep_samples = ((rate * 400) / 1_000) * 2;
        if self.tail.len() <= min_keep_samples {
            return;
        }

        let mut end = self.tail.len() & !1;
        while end > min_keep_samples {
            let start = end.saturating_sub(chunk_samples).max(min_keep_samples) & !1;
            let peak = self.tail[start..end]
                .iter()
                .fold(0u16, |acc, &s| acc.max(s.unsigned_abs()));
            if peak >= TRAILING_SILENCE_PEAK_I16 {
                break;
            }
            end = start;
        }

        // Preserve 20 ms of natural decay margin after the last audible block.
        let margin = chunk_samples * 2;
        let new_len = (end + margin).min(self.tail.len()) & !1;
        if new_len < self.tail.len() {
            self.tail.truncate(new_len);
            self.bus.crossfade_tail_captured_samples.store(
                self.tail.len().min(u32::MAX as usize) as u32,
                Ordering::Release,
            );
        }
    }
}

/// Fast peak detector for pure digital leading silence (`-54 dBFS`).
#[inline]
pub fn is_packet_digital_silence(samples: &[f32]) -> bool {
    for &s in samples {
        if s.abs() >= LEADING_SILENCE_PEAK_F32 {
            return false;
        }
    }
    true
}
