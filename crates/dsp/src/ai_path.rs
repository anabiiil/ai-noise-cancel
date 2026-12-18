//! The AI path inside [`Processor`](crate::Processor): feeds an
//! [`Enhancer`], aligns its output with the classic path, falls back to the
//! classic path for samples the worker has not delivered in time, and
//! auto-disables after repeated misses.
//!
//! Timing. Raw sample `r` is pushed when it arrives; the output for it is
//! enhanced sample `r - margin`, which is raw sample
//! `r - margin - latency`. The margin covers the hop quantisation (up to a
//! hop minus one), the callback length (every 1 ms piece of a callback is
//! pushed and pulled back to back, so the worker only runs between
//! callbacks), the miss fade below, and one more hop of slack for the
//! worker. Enhanced samples are counted, not timed, so a sample that comes
//! too late is dropped when it arrives and the delay never drifts.
//!
//! Misses. Before each sample is used, the sample [`MISS_FADE`] further on
//! must already be there; if it is not, the AI weight ramps down over
//! `MISS_FADE` samples so it reaches zero by the time the data runs out,
//! and the classic path, delayed to the same timeline, fills in. The weight
//! ramps back up once data is ahead again. One run of missing samples is one
//! miss; [`MAX_MISSES`] within [`MISS_WINDOW`] samples, or one run longer
//! than [`LONG_MISS`], trips the auto-disable.

use crate::{Enhancer, EnhancerState};

/// AI on/off crossfade (30 ms). Longer than the 10 ms mode fade: the two
/// paths are about 44 ms apart, and a longer fade masks the repeat or skip
/// better. It adds no latency.
pub(crate) const FADE: usize = 1_440;
/// Fallback crossfade at both edges of a miss (1 ms).
pub(crate) const MISS_FADE: usize = 48;
/// Misses within [`MISS_WINDOW`] that turn AI off.
pub(crate) const MAX_MISSES: usize = 3;
/// 1 s of processed audio.
pub(crate) const MISS_WINDOW: u64 = 48_000;
/// A single run of missing samples this long (100 ms) also turns AI off: a
/// stalled worker is one long miss.
pub(crate) const LONG_MISS: usize = 4_800;
/// Largest callback length the margin is sized for, in 48 kHz samples:
/// the engine's largest piece (8192 device frames) at 44.1 kHz, plus a
/// resampler chunk.
pub(crate) const MAX_BLOCK_HINT: usize = 9_216;
/// Samples per processing piece (the processor's 1 ms sub-block).
const PIECE: usize = 48;
/// Enhancer output below this is flushed to zero.
const DENORMAL: f32 = 1e-30;

pub(crate) struct AiPath {
    enhancer: Box<dyn Enhancer>,
    /// Latency of the classic path the fallback is aligned with.
    classic_latency: usize,
    /// The setting.
    want: bool,
    /// Latched by repeated misses; cleared by `clear_auto_disable`.
    auto_disabled: bool,
    /// The AI path is the target (wanted, ready, not auto-disabled).
    on: bool,
    /// Samples left before the fade-in starts.
    warmup: usize,
    /// AI path weight against the classic path, `0..=FADE`.
    fade: usize,
    /// AI weight against the aligned fallback, `0..=MISS_FADE`.
    gain: usize,
    /// Largest recent callback length in samples.
    block_hint: usize,
    /// Current queue margin; fixed while the path runs.
    margin: usize,
    /// Raw samples pushed and enhanced samples popped or dropped.
    pushed: u64,
    consumed: u64,
    /// Classic output delayed onto the AI timeline.
    delay: Vec<f32>,
    delay_pos: usize,
    delay_len: usize,
    ai_buf: Vec<f32>,
    /// Samples processed while the path runs; the miss clock.
    clock: u64,
    /// Clock values of the most recent misses (ring).
    miss_at: [u64; MAX_MISSES],
    miss_head: usize,
    miss_count: usize,
    in_miss: bool,
    miss_len: usize,
    misses_total: u64,
}

impl AiPath {
    pub(crate) fn new(enhancer: Box<dyn Enhancer>, classic_latency: usize) -> Self {
        let max_delay = (max_margin(enhancer.hop()) + enhancer.latency_samples())
            .saturating_sub(classic_latency);
        Self {
            enhancer,
            classic_latency,
            want: false,
            auto_disabled: false,
            on: false,
            warmup: 0,
            fade: 0,
            gain: 0,
            block_hint: 0,
            margin: 0,
            pushed: 0,
            consumed: 0,
            delay: vec![0.0; max_delay.max(1)],
            delay_pos: 0,
            delay_len: 0,
            ai_buf: vec![0.0; PIECE],
            clock: 0,
            miss_at: [0; MAX_MISSES],
            miss_head: 0,
            miss_count: 0,
            in_miss: false,
            miss_len: 0,
            misses_total: 0,
        }
    }

    pub(crate) fn set_want(&mut self, on: bool) {
        self.want = on;
        if on {
            self.enhancer.request();
        }
    }

    pub(crate) fn set_block_hint(&mut self, samples: usize) {
        self.block_hint = samples.min(MAX_BLOCK_HINT);
    }

    pub(crate) fn set_atten_lim_db(&mut self, db: f32) {
        self.enhancer.set_atten_lim_db(db);
    }

    pub(crate) fn auto_disabled(&self) -> bool {
        self.auto_disabled
    }

    pub(crate) fn clear_auto_disable(&mut self) {
        self.auto_disabled = false;
        self.miss_count = 0;
    }

    pub(crate) fn misses(&self) -> u64 {
        self.misses_total
    }

    pub(crate) fn state(&self) -> EnhancerState {
        self.enhancer.state()
    }

    /// The path should be (or become) the output.
    fn target(&self) -> bool {
        self.want && !self.auto_disabled && self.enhancer.state() == EnhancerState::Ready
    }

    /// Delay of the AI path from raw input to output: with the margin in
    /// use once the path runs, else the one it would start with.
    pub(crate) fn total_latency(&self) -> usize {
        let margin = if self.running() {
            self.margin
        } else {
            self.margin_for(self.block_hint)
        };
        margin + self.enhancer.latency_samples()
    }

    fn margin_for(&self, block: usize) -> usize {
        block + MISS_FADE + 2 * self.enhancer.hop() - 1
    }

    /// Starts the path from silence: new margin, warm-up for the whole AI
    /// latency so stale queue contents and model state are flushed.
    fn start(&mut self) {
        self.margin = self.margin_for(self.block_hint);
        let lat = self.margin + self.enhancer.latency_samples();
        self.delay_len = lat - self.classic_latency.min(lat);
        self.delay.fill(0.0);
        self.delay_pos = 0;
        self.gain = 0;
        self.in_miss = false;
        self.miss_len = 0;
        self.warmup = lat;
    }

    /// Mode change to Normal from a silent processed path. When the path
    /// is the target it starts at full weight and the caller warms up for
    /// [`total_latency`](Self::total_latency) before the output is heard.
    pub(crate) fn enter_normal(&mut self) -> bool {
        self.on = self.target();
        if self.on {
            self.start();
            self.warmup = 0;
            self.fade = FADE;
        } else {
            self.fade = 0;
        }
        self.on
    }

    /// Follows the setting and the model state; call once per piece.
    pub(crate) fn update(&mut self) {
        let target = self.target();
        if target && !self.on {
            self.on = true;
            if self.fade == 0 {
                self.start();
            }
        } else if !target && self.on {
            self.on = false;
            self.warmup = 0;
        }
    }

    /// The enhancer is being fed.
    pub(crate) fn running(&self) -> bool {
        self.on || self.fade > 0
    }

    /// The output follows the AI path only.
    pub(crate) fn settled_on(&self) -> bool {
        // (The processor adds that Normal itself has settled.)
        self.on && self.warmup == 0 && self.fade == FADE
    }

    pub(crate) fn on(&self) -> bool {
        self.on
    }

    /// Mixes the AI path into `block` (the classic output, same length as
    /// `raw`, at most one piece). `count_misses` is false while the
    /// processor's own warm-up hides the output.
    pub(crate) fn process(&mut self, raw: &[f32], block: &mut [f32], count_misses: bool) {
        let n = raw.len();
        let accepted = self.enhancer.push(raw);
        let w0 = self.pushed as i64 - self.margin as i64;
        self.pushed += accepted as u64;

        // Drop samples that came too late to be used.
        if w0 > self.consumed as i64 {
            let late = (w0 - self.consumed as i64) as usize;
            self.consumed += self.enhancer.skip(late) as u64;
        }
        // Samples of this piece before `first` are not in the queue any
        // more (the margin grew) or precede the stream.
        let first = (self.consumed as i64 - w0).clamp(0, accepted as i64) as usize;
        // Pop only when the queue is at this piece's first wanted sample;
        // otherwise it has not caught up yet.
        let got = if first < accepted && self.consumed as i64 >= w0 {
            self.enhancer.pop(&mut self.ai_buf[first..accepted])
        } else {
            0
        };
        self.consumed += got as u64;
        let avail_end = self.consumed + self.enhancer.available() as u64;
        // A non-finite sample from the enhancer is treated as missing (the
        // fallback fills in and it counts as a miss); the weight ramps down
        // ahead of it like ahead of a gap. Denormals are flushed.
        let mut next_bad = [i64::MAX; PIECE];
        let mut bad_at = i64::MAX;
        for k in (first..first + got).rev() {
            let x = self.ai_buf[k];
            if !x.is_finite() {
                bad_at = w0 + k as i64;
            } else if x.abs() < DENORMAL {
                self.ai_buf[k] = 0.0;
            }
            next_bad[k] = bad_at;
        }

        let step = 1.0 / FADE as f32;
        let gstep = 1.0 / MISS_FADE as f32;
        for k in 0..n {
            let classic = block[k];
            let fallback = self.delay_tap(classic);
            let w = w0 + k as i64;
            let has = k >= first && k < first + got && self.ai_buf[k].is_finite();
            let limit = if has {
                next_bad[k].min(avail_end as i64)
            } else {
                0
            };
            let ahead = has && w + (MISS_FADE as i64) < limit;
            if ahead {
                self.gain = (self.gain + 1).min(MISS_FADE);
            } else if has {
                self.gain = self.gain.saturating_sub(1);
            } else {
                self.gain = 0;
            }
            let ai = if has { self.ai_buf[k] } else { fallback };
            let mixed = match self.gain {
                0 => fallback,
                MISS_FADE => ai,
                g => fallback + (ai - fallback) * (g as f32 * gstep),
            };
            block[k] = match self.fade {
                0 => classic,
                FADE => mixed,
                f => classic + (mixed - classic) * (f as f32 * step),
            };

            let counting = count_misses && self.on && self.warmup == 0;
            self.track_miss(!has, counting);
            self.clock += 1;
            if self.on {
                if self.warmup > 0 {
                    self.warmup -= 1;
                } else {
                    self.fade = (self.fade + 1).min(FADE);
                }
            } else {
                self.fade = self.fade.saturating_sub(1);
            }
        }
    }

    /// Writes `x` into the fallback delay line and returns the sample
    /// `delay_len` back.
    fn delay_tap(&mut self, x: f32) -> f32 {
        if self.delay_len == 0 {
            return x;
        }
        let cap = self.delay.len();
        let read = (self.delay_pos + cap - self.delay_len) % cap;
        let out = self.delay[read];
        self.delay[self.delay_pos] = x;
        self.delay_pos = (self.delay_pos + 1) % cap;
        out
    }

    fn track_miss(&mut self, missing: bool, counting: bool) {
        if !(missing && counting) {
            self.in_miss = false;
            self.miss_len = 0;
            return;
        }
        self.miss_len += 1;
        if !self.in_miss {
            self.in_miss = true;
            self.misses_total += 1;
            self.miss_at[self.miss_head] = self.clock;
            self.miss_head = (self.miss_head + 1) % MAX_MISSES;
            self.miss_count = (self.miss_count + 1).min(MAX_MISSES);
            // With a full ring, `miss_head` is the oldest entry.
            if self.miss_count == MAX_MISSES
                && self.clock - self.miss_at[self.miss_head] <= MISS_WINDOW
            {
                self.trip();
                return;
            }
        }
        if self.miss_len > LONG_MISS {
            self.trip();
        }
    }

    fn trip(&mut self) {
        self.auto_disabled = true;
        self.on = false;
        self.warmup = 0;
        self.miss_count = 0;
        self.in_miss = false;
        self.miss_len = 0;
    }
}

/// Largest margin for `hop` (callback at [`MAX_BLOCK_HINT`]).
fn max_margin(hop: usize) -> usize {
    MAX_BLOCK_HINT + MISS_FADE + 2 * hop - 1
}
