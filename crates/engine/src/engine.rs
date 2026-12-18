//! Live engine: cpal streams, ring buffer, drift correction, calibration
//! capture, watchdog auto-bypass and device-loss recovery.
//!
//! Threads:
//! - the **input callback** runs [`InputPath`]: downmix, fixed-ratio
//!   resample to 48 kHz, `Processor`, push to the audio ring (and to the
//!   capture ring while a capture is armed);
//! - with AI cleanup, the **AI worker** (owned by the engine, see
//!   [`EnhancerSource`]) runs the model; each stream build gets a fresh
//!   queue to it, so the model is loaded once per engine;
//! - the **output callback** runs [`OutputPath`]: pop through a
//!   drift-corrected async resampler (48 kHz to the device rate), upmix;
//! - the **supervisor** thread owns the cpal streams (they may be `!Send`),
//!   turns flags raised by the callbacks into status changes and rebuilds the
//!   streams after a device comes back.
//!
//! Callbacks never allocate, lock, log or do I/O: every buffer is sized when
//! the streams are built, and they talk to other threads through atomics and
//! SPSC rings only.

use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anc_dsp::{
    lin_to_db, open_threshold_db, Calibration, Enhancer, EnhancerSource, EnhancerState,
    MeterSnapshot, Mode, Processor, SAMPLE_RATE,
};
use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Adjustable, Async, FixedAsync, PolynomialDegree, Resampler};

use crate::{
    downmix, list_inputs, list_outputs, resolve_key, upmix, DeviceKey, DriftController,
    EngineStatus, KeyMatch, OverrunWatch, SharedMeter, SharedParams,
};

const SR: usize = SAMPLE_RATE as usize;
/// Ring fill the drift controller aims for: 240 samples (5 ms). Raised only
/// when the callback sizes make it physically impossible (see
/// [`OutputPath::required_target`]).
const TARGET_FILL: usize = 240;
/// Safety margin added on top of what the callback sizes need (1 ms).
const FILL_MARGIN: usize = 48;
/// Audio ring capacity (0.5 s).
const RING_CAPACITY: usize = SR / 2;
/// Capture ring capacity (12 s, >= 10 s required).
const CAPTURE_CAPACITY: usize = SR * 12;
/// Longest capture accepted.
const MAX_CAPTURE_SECONDS: f32 = 60.0;
/// Fill above `target + RESYNC_EXCESS` (30 ms) is dropped down to the target
/// at once; the +-0.5 % drift correction alone would need seconds.
const RESYNC_EXCESS: usize = SR * 30 / 1000;
/// Largest number of frames handled in one piece; longer callbacks are split.
const MAX_PIECE: usize = 8192;
/// Device-rate frames per input resampler call.
const IN_CHUNK: usize = 64;
/// Device-rate frames per output resampler call.
const OUT_CHUNK: usize = 48;
/// Fade length on underrun and after re-priming (2 ms).
const FADE_MS: usize = 2;
/// Output resampler headroom for drift ratios (+-0.5 % used).
const MAX_RELATIVE_RATIO: f64 = 1.02;
/// Requested callback length (about 2.7 ms), clamped to the device range.
const PREFERRED_BLOCK_SECONDS: f64 = 128.0 / 48_000.0;
/// How often the supervisor checks the callback flags.
const TICK: Duration = Duration::from_millis(100);
/// How often the supervisor re-lists devices while one is lost.
const DEVICE_POLL: Duration = Duration::from_secs(1);
/// Extra time `capture` waits beyond the requested length.
const CAPTURE_GRACE: Duration = Duration::from_secs(2);

const R: Ordering = Ordering::Relaxed;

// ---------------------------------------------------------------------------
// Status

/// What the supervisor observed about the streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamEvent {
    InputLost,
    OutputLost,
    InputBack,
    OutputBack,
    Overrun,
}

/// Pure status transition.
///
/// - Loss and return events track which side is gone; when both are back
///   the status is `Running`.
/// - `Overrun` turns `Running` into `AutoBypassed` and leaves any other
///   status alone. A device loss while auto-bypassed shows `DeviceLost`; the
///   bypass latch itself lives in the engine, which re-applies `Overrun` once
///   the devices are back, so the bypass still holds until
///   `clear_auto_bypass`.
/// - `Stopped` is final.
pub(crate) fn next_status(current: &EngineStatus, event: StreamEvent) -> EngineStatus {
    use EngineStatus::*;
    if *current == Stopped {
        return Stopped;
    }
    let (mut input, mut output) = match *current {
        DeviceLost { input, output } => (input, output),
        _ => (false, false),
    };
    match event {
        StreamEvent::Overrun => {
            return match current {
                Running => AutoBypassed,
                other => other.clone(),
            }
        }
        StreamEvent::InputLost => input = true,
        StreamEvent::OutputLost => output = true,
        StreamEvent::InputBack => input = false,
        StreamEvent::OutputBack => output = false,
    }
    if input || output {
        DeviceLost { input, output }
    } else if matches!(current, DeviceLost { .. }) {
        Running
    } else {
        current.clone()
    }
}

// ---------------------------------------------------------------------------
// State shared by the callbacks, the supervisor and the API

/// Atomics written by the callbacks, read by the supervisor and the API.
#[derive(Default)]
struct Shared {
    meter: SharedMeter,
    /// Set by the watchdog; forces Off until `clear_auto_bypass`.
    bypass: AtomicBool,
    /// Set by the input callback when the processor turned AI off after
    /// repeated worker misses; keeps it off until `clear_ai_auto_disable`.
    ai_disabled: AtomicBool,
    /// The output currently follows the AI path.
    ai_active: AtomicBool,
    ai_misses: AtomicU64,
    /// One-shot "the watchdog tripped" for the supervisor.
    bypass_tripped: AtomicBool,
    input_lost: AtomicBool,
    output_lost: AtomicBool,
    capture_armed: AtomicBool,
    capture_busy: AtomicBool,
    /// Bumped on every stream rebuild; a capture spanning one fails.
    epoch: AtomicU64,
    // Latency parts, in 48 kHz samples.
    ring_fill: AtomicUsize,
    out_pending: AtomicUsize,
    in_pending: AtomicUsize,
    proc_latency: AtomicUsize,
    // Stream facts for diagnostics.
    in_rate: AtomicU32,
    out_rate: AtomicU32,
    in_block: AtomicUsize,
    out_block: AtomicUsize,
    /// Largest recent input callback (see [`WindowedMax`]), in 48 kHz samples.
    in_block_48k: AtomicUsize,
    target_fill: AtomicUsize,
}

/// Facts about the running streams, for diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamInfo {
    pub input_rate: u32,
    pub output_rate: u32,
    /// Frames in the last input / output callback.
    pub input_block: usize,
    pub output_block: usize,
    /// Ring fill the drift controller currently aims for (48 kHz samples).
    pub target_fill: usize,
}

/// Meter values while the processor is Off: the raw block level
/// (`sum_sq` over `n` samples, in dBFS), the gate shown closed, no distance,
/// and the calibrated threshold (or -120 dB without a calibration).
fn off_meter(
    sum_sq: f64,
    n: usize,
    cal: Option<Calibration>,
    max_distance_cm: f32,
) -> MeterSnapshot {
    let rms = if n == 0 {
        0.0
    } else {
        (sum_sq / n as f64).sqrt() as f32
    };
    MeterSnapshot {
        level_db: lin_to_db(rms),
        threshold_db: cal.map_or(-120.0, |c| open_threshold_db(&c, max_distance_cm)),
        gate_open: false,
        distance_cm: None,
    }
}

fn to_48k(frames: usize, rate: u32) -> usize {
    (frames as u64 * SR as u64 / rate.max(1) as u64) as usize
}

/// Callback sizes are remembered for 2.5-5 s (see [`WindowedMax`]).
const IN_BLOCK_WINDOW: usize = SR * 5 / 2;

/// Largest block size seen recently: the max of the current bucket and the
/// previous one, each `window` samples long. One oversized callback is
/// forgotten after two buckets, a steady size is always reported, and the
/// result changes only when a bucket closes or a larger block arrives.
struct WindowedMax {
    window: usize,
    current: usize,
    previous: usize,
    elapsed: usize,
}

impl WindowedMax {
    fn new(window: usize) -> Self {
        Self {
            window,
            current: 0,
            previous: 0,
            elapsed: 0,
        }
    }

    /// Records a block of `samples` (48 kHz); returns the recent maximum.
    fn update(&mut self, samples: usize) -> usize {
        self.current = self.current.max(samples);
        self.elapsed += samples;
        if self.elapsed >= self.window {
            self.previous = self.current;
            self.current = 0;
            self.elapsed = 0;
        }
        self.current.max(self.previous)
    }
}

// ---------------------------------------------------------------------------
// Input path

/// Everything the input callback owns.
struct InputPath {
    channels: usize,
    pick: Option<usize>,
    rate: u32,
    /// Device-rate mono for one piece.
    mono: Vec<f32>,
    /// `None` at 48 kHz.
    resampler: Option<Async<f32>>,
    /// Device-rate mono waiting for a full resampler chunk.
    carry: Vec<f32>,
    carry_len: usize,
    /// 48 kHz mono for one piece.
    buf: Vec<f32>,
    processor: Processor,
    last_generation: u64,
    /// Last applied calibration and max distance, for the Off meter.
    cal: Option<Calibration>,
    max_distance_cm: f32,
    watch: OverrunWatch,
    /// Budget multiplier; 1 in production, 0 in tests to force overruns.
    budget_scale: f64,
    ring: HeapProd<f32>,
    /// The last push found the ring full.
    ring_full: bool,
    block_max: WindowedMax,
    /// Largest recent number of 48 kHz samples one callback can hand to the
    /// processor: the resampler works in whole chunks, so a callback may
    /// deliver more than `to_48k` of its length. Sizes the AI queue margin.
    delivered_max: WindowedMax,
    capture: HeapProd<f32>,
    params: Arc<SharedParams>,
    shared: Arc<Shared>,
}

impl InputPath {
    #[allow(clippy::too_many_arguments)]
    fn new(
        channels: usize,
        pick: Option<usize>,
        rate: u32,
        ring: HeapProd<f32>,
        capture: HeapProd<f32>,
        enhancer: Option<Box<dyn Enhancer>>,
        params: Arc<SharedParams>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        let resampler = if rate as usize == SR {
            None
        } else {
            Some(
                Async::<f32>::new_poly(
                    SR as f64 / rate as f64,
                    1.0,
                    PolynomialDegree::Septic,
                    IN_CHUNK,
                    1,
                    FixedAsync::Input,
                )
                .with_context(|| format!("cannot resample input from {rate} Hz"))?,
            )
        };
        let buf_len = match &resampler {
            None => MAX_PIECE,
            Some(r) => {
                let chunks = (MAX_PIECE + IN_CHUNK) / IN_CHUNK + 1;
                chunks * r.output_frames_max()
            }
        };
        shared.in_rate.store(rate, R);
        let mut processor = Processor::new(MAX_PIECE);
        processor.set_enhancer(enhancer);
        Ok(Self {
            channels: channels.max(1),
            pick,
            rate,
            mono: vec![0.0; MAX_PIECE],
            resampler,
            carry: vec![0.0; MAX_PIECE + IN_CHUNK],
            carry_len: 0,
            buf: vec![0.0; buf_len],
            processor,
            last_generation: u64::MAX,
            cal: None,
            max_distance_cm: 30.0,
            watch: OverrunWatch::new(3, Duration::from_secs(1)),
            budget_scale: 1.0,
            ring,
            ring_full: false,
            block_max: WindowedMax::new(IN_BLOCK_WINDOW),
            delivered_max: WindowedMax::new(IN_BLOCK_WINDOW),
            capture,
            params,
            shared,
        })
    }

    /// Applies changed params, the AI setting and the requested mode.
    /// Calibration first: `Processor` ignores Normal without one.
    fn apply_params(&mut self, block_48k: usize) {
        if let Some(p) = self.params.snapshot() {
            if p.generation != self.last_generation {
                self.processor
                    .set_calibration(p.calibration, p.max_distance_cm);
                self.processor.set_gate_range(p.range_db);
                self.processor.set_noise_strength(p.noise_strength);
                self.last_generation = p.generation;
                self.cal = p.calibration;
                self.max_distance_cm = p.max_distance_cm;
            }
        }
        let ai_disabled = self.shared.ai_disabled.load(Ordering::Acquire);
        if !ai_disabled && self.processor.ai_auto_disabled() {
            self.processor.clear_ai_auto_disable();
        }
        self.processor.set_block_hint(block_48k);
        self.processor
            .set_ai(self.params.ai_cleanup() && !ai_disabled);
        let wanted = if self.shared.bypass.load(Ordering::Acquire) {
            Mode::Off
        } else {
            self.params.mode()
        };
        if wanted != self.processor.mode() {
            self.processor.set_mode(wanted);
        }
    }

    /// The input callback body.
    fn process(&mut self, data: &[f32]) {
        let frames = data.len() / self.channels;
        self.shared.in_block.store(frames, R);
        let recent_max = self.block_max.update(to_48k(frames, self.rate));
        self.shared.in_block_48k.store(recent_max, R);
        let deliverable = match &self.resampler {
            None => frames,
            // A fixed-ratio chunk makes floor or ceil of its 48 kHz length.
            Some(_) => frames.div_ceil(IN_CHUNK) * (to_48k(IN_CHUNK, self.rate) + 1),
        };
        let ai_block = self.delivered_max.update(deliverable);
        self.apply_params(ai_block);

        let mut dsp_time = Duration::ZERO;
        let mut sum_sq = 0.0f64;
        let mut n_raw = 0usize;
        let piece = MAX_PIECE * self.channels;
        for chunk in data.chunks(piece) {
            let n = chunk.len() / self.channels;
            downmix(chunk, self.channels, self.pick, &mut self.mono[..n]);
            let len = self.resample(n);
            let block = &mut self.buf[..len];
            if self.shared.capture_armed.load(Ordering::Acquire) {
                // Raw input, before the in-place processing.
                self.capture.push_slice(block);
            }
            sum_sq += block.iter().map(|&x| f64::from(x * x)).sum::<f64>();
            n_raw += len;
            let t0 = Instant::now();
            self.processor.process(block);
            dsp_time += t0.elapsed();
            // Ring full (the output stalled): one count per episode.
            let full = self.ring.push_slice(block) < len;
            if full && !self.ring_full {
                self.shared.meter.add_overrun();
            }
            self.ring_full = full;
        }

        let budget = Duration::from_secs_f64(frames as f64 / self.rate as f64 * self.budget_scale);
        if self.watch.record(Instant::now(), dsp_time, budget) {
            self.params.set_mode(Mode::Off);
            self.shared.bypass.store(true, Ordering::Release);
            self.shared.bypass_tripped.store(true, Ordering::Release);
            self.shared.meter.add_overrun();
            self.processor.set_mode(Mode::Off);
        }

        let meter = if self.processor.mode() == Mode::Off {
            off_meter(sum_sq, n_raw, self.cal, self.max_distance_cm)
        } else {
            self.processor.meter()
        };
        self.shared.meter.store(&meter);
        // While Normal warms up or fades in, the latency it settles at.
        let latency = match self.processor.latency_samples() {
            0 if self.processor.mode() == Mode::Normal => self.processor.normal_latency_samples(),
            l => l,
        };
        self.shared.proc_latency.store(latency, R);
        if self.processor.ai_auto_disabled() && !self.shared.ai_disabled.load(Ordering::Acquire) {
            self.shared.ai_disabled.store(true, Ordering::Release);
        }
        self.shared
            .ai_active
            .store(self.processor.ai_active(), Ordering::Release);
        self.shared.ai_misses.store(self.processor.ai_misses(), R);
        self.shared
            .in_pending
            .store(to_48k(self.carry_len, self.rate), R);
    }

    /// Converts `self.mono[..n]` to 48 kHz in `self.buf`; returns the length.
    fn resample(&mut self, n: usize) -> usize {
        let Some(rs) = self.resampler.as_mut() else {
            self.buf[..n].copy_from_slice(&self.mono[..n]);
            return n;
        };
        self.carry[self.carry_len..self.carry_len + n].copy_from_slice(&self.mono[..n]);
        self.carry_len += n;
        let mut read = 0;
        let mut written = 0;
        while self.carry_len - read >= rs.input_frames_next() {
            let need = rs.input_frames_next();
            let out_max = rs.output_frames_next();
            let (Ok(input), Ok(mut output)) = (
                InterleavedSlice::new(&self.carry[read..read + need], 1, need),
                InterleavedSlice::new_mut(&mut self.buf[written..written + out_max], 1, out_max),
            ) else {
                break;
            };
            match rs.process_into_buffer(&input, &mut output, None) {
                Ok((used, made)) => {
                    read += used;
                    written += made;
                }
                Err(_) => break,
            }
        }
        self.carry.copy_within(read..self.carry_len, 0);
        self.carry_len -= read;
        written
    }
}

// ---------------------------------------------------------------------------
// Output path

/// Everything the output callback owns.
struct OutputPath {
    channels: usize,
    rate: u32,
    ring: HeapCons<f32>,
    resampler: Async<f32>,
    /// 48 kHz input for one resampler call.
    rs_in: Vec<f32>,
    /// Device-rate frames made by the resampler and not played yet.
    stage: Vec<f32>,
    stage_pos: usize,
    stage_len: usize,
    /// Device-rate mono for one piece.
    mono: Vec<f32>,
    drift: DriftController,
    target: usize,
    /// Device frames since the last drift update; updates every ~10 ms.
    since_update: usize,
    update_every: usize,
    /// Recent largest output callback, in 48 kHz samples.
    block_max: WindowedMax,
    /// Fill above which audio is dropped to resync: `target + RESYNC_EXCESS`,
    /// or higher while draining down to a lowered target.
    resync_above: usize,
    /// Output waits for the ring to reach the target before playing.
    primed: bool,
    /// Frames of fade-in left after priming.
    fade_in: usize,
    fade_len: usize,
    /// Last sample played, for the underrun fade.
    last: f32,
    shared: Arc<Shared>,
}

impl OutputPath {
    fn new(channels: usize, rate: u32, ring: HeapCons<f32>, shared: Arc<Shared>) -> Result<Self> {
        let resampler = Async::<f32>::new_poly(
            rate as f64 / SR as f64,
            MAX_RELATIVE_RATIO,
            PolynomialDegree::Septic,
            OUT_CHUNK,
            1,
            FixedAsync::Output,
        )
        .with_context(|| format!("cannot resample output to {rate} Hz"))?;
        shared.out_rate.store(rate, R);
        shared.target_fill.store(TARGET_FILL, R);
        Ok(Self {
            channels: channels.max(1),
            rate,
            ring,
            rs_in: vec![0.0; resampler.input_frames_max()],
            stage: vec![0.0; resampler.output_frames_max()],
            resampler,
            stage_pos: 0,
            stage_len: 0,
            mono: vec![0.0; MAX_PIECE],
            drift: DriftController::new(TARGET_FILL),
            target: TARGET_FILL,
            since_update: 0,
            update_every: (rate as usize / 100).max(1),
            block_max: WindowedMax::new(IN_BLOCK_WINDOW),
            resync_above: TARGET_FILL + RESYNC_EXCESS,
            primed: false,
            fade_in: 0,
            fade_len: (rate as usize * FADE_MS / 1000).max(1),
            last: 0.0,
            shared,
        })
    }

    /// Fill the ring needs at output-callback start so a callback of
    /// `out_48k` samples never finds it empty while input arrives in blocks
    /// of `in_48k`: on average half an input block is missing.
    fn required_target(out_48k: usize, in_48k: usize) -> usize {
        TARGET_FILL.max(out_48k + in_48k / 2 + FILL_MARGIN)
    }

    /// The output callback body.
    fn render(&mut self, data: &mut [f32]) {
        let frames = data.len() / self.channels;
        self.shared.out_block.store(frames, R);
        let fill_start = self.ring.occupied_len();

        // Follows the recent callback sizes both ways, so one oversized
        // callback does not raise the latency for the whole session.
        let out_48k = self.block_max.update(to_48k(frames, self.rate));
        let needed = Self::required_target(out_48k, self.shared.in_block_48k.load(R));
        if needed != self.target {
            // A lower target is reached by draining through the drift
            // controller, not by skipping audio: the old resync limit holds
            // until the fill is down.
            self.resync_above = self.resync_above.max(needed + RESYNC_EXCESS);
            self.target = needed;
            self.drift = DriftController::new(needed);
            self.shared.target_fill.store(needed, R);
        }

        let mut fill = fill_start;
        // While draining, the limit follows the fill down (30 ms above it)
        // to `target + RESYNC_EXCESS`; at a steady fill it is exactly that.
        self.resync_above = self
            .resync_above
            .min((fill + RESYNC_EXCESS).max(self.target + RESYNC_EXCESS));
        if fill > self.resync_above {
            self.ring.skip(fill - self.target);
            fill = self.target;
            // Dropping audio that piled up while nothing played (start-up,
            // re-priming) is not a glitch.
            if self.primed {
                self.shared.meter.add_overrun();
            }
        }

        self.since_update += frames;
        if self.since_update >= self.update_every {
            self.since_update = 0;
            let ratio = self.drift.update(fill);
            let _ = self.resampler.set_resample_ratio_relative(ratio, true);
        }

        if !self.primed && fill >= self.target {
            self.primed = true;
            self.fade_in = self.fade_len;
        }

        let piece = MAX_PIECE * self.channels;
        for chunk in data.chunks_mut(piece) {
            let n = chunk.len() / self.channels;
            self.fill_mono(n);
            upmix(&self.mono[..n], self.channels, chunk);
        }

        let fill_end = self.ring.occupied_len();
        self.shared.ring_fill.store((fill + fill_end) / 2, R);
        let pending = self.stage_len - self.stage_pos + self.resampler.output_delay();
        self.shared.out_pending.store(to_48k(pending, self.rate), R);
    }

    /// Writes `n` device-rate frames to `self.mono`.
    fn fill_mono(&mut self, n: usize) {
        let mut i = 0;
        while i < n {
            if !self.primed {
                self.fade_out(i, n);
                return;
            }
            if self.stage_pos == self.stage_len && !self.refill_stage() {
                // Underrun: one count per episode, then wait for the ring to
                // refill to the target.
                self.shared.meter.add_underrun();
                self.primed = false;
                continue;
            }
            let take = (self.stage_len - self.stage_pos).min(n - i);
            let src = &self.stage[self.stage_pos..self.stage_pos + take];
            let dst = &mut self.mono[i..i + take];
            dst.copy_from_slice(src);
            for s in dst.iter_mut() {
                if self.fade_in > 0 {
                    *s *= 1.0 - self.fade_in as f32 / self.fade_len as f32;
                    self.fade_in -= 1;
                }
            }
            self.last = dst[take - 1];
            self.stage_pos += take;
            i += take;
        }
    }

    /// Ramps from the last sample to zero over 2 ms, then silence.
    fn fade_out(&mut self, from: usize, to: usize) {
        let step = 1.0 / self.fade_len as f32;
        for s in &mut self.mono[from..to] {
            let mag = self.last.abs();
            self.last = if mag <= step {
                0.0
            } else {
                self.last - step * self.last.signum()
            };
            *s = self.last;
        }
    }

    /// Runs the resampler once; false when the ring lacks the input.
    fn refill_stage(&mut self) -> bool {
        let need = self.resampler.input_frames_next();
        if self.ring.occupied_len() < need || need > self.rs_in.len() {
            return false;
        }
        self.ring.pop_slice(&mut self.rs_in[..need]);
        let out_len = self.resampler.output_frames_next();
        let (Ok(input), Ok(mut output)) = (
            InterleavedSlice::new(&self.rs_in[..need], 1, need),
            InterleavedSlice::new_mut(&mut self.stage[..out_len], 1, out_len),
        ) else {
            return false;
        };
        match self
            .resampler
            .process_into_buffer(&input, &mut output, None)
        {
            Ok((_, made)) => {
                self.stage_pos = 0;
                self.stage_len = made;
                made > 0
            }
            Err(_) => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Devices and streams (supervisor thread only)

/// Which devices to use. `input_channel` picks one input channel; `None`
/// averages all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    pub input: DeviceKey,
    pub output: DeviceKey,
    pub input_channel: Option<usize>,
}

fn find_device(key: &DeviceKey, input: bool) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let has_dir = |d: &cpal::Device| {
        if input {
            d.default_input_config().is_ok()
        } else {
            d.default_output_config().is_ok()
        }
    };
    if let Ok(id) = cpal::DeviceId::from_str(&key.id) {
        if let Some(d) = host.device_by_id(&id).filter(has_dir) {
            return Some(d);
        }
    }
    let devices = if input {
        host.input_devices().ok()?
    } else {
        host.output_devices().ok()?
    };
    let (devices, keys): (Vec<_>, Vec<_>) = devices
        .filter_map(|d| crate::devices::key_of(&d).map(|k| (d, k)))
        .unzip();
    // Id first; the name only when exactly one device has it.
    match resolve_key(key, &keys) {
        KeyMatch::Exact(i) | KeyMatch::Renamed(i) => devices.into_iter().nth(i),
        KeyMatch::Missing => None,
    }
}

/// The device's current rate and channel count with `f32` samples. With
/// `small`, asks for a ~2.7 ms callback when the device reports a range.
fn stream_config(device: &cpal::Device, input: bool, small: bool) -> Result<cpal::StreamConfig> {
    let def = if input {
        device.default_input_config()
    } else {
        device.default_output_config()
    }
    .map_err(|e| anyhow!("cannot read device config: {e}"))?;
    if def.sample_format() != cpal::SampleFormat::F32 {
        let ok = if input {
            device
                .supported_input_configs()
                .map(|mut c| c.any(|c| f32_fits(&c, &def)))
                .unwrap_or(false)
        } else {
            device
                .supported_output_configs()
                .map(|mut c| c.any(|c| f32_fits(&c, &def)))
                .unwrap_or(false)
        };
        if !ok {
            bail!(
                "device has no 32-bit float format at {} Hz",
                def.sample_rate()
            );
        }
    }
    let mut cfg = def.config();
    cfg.buffer_size = match *def.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } if small => {
            let want = (cfg.sample_rate as f64 * PREFERRED_BLOCK_SECONDS).round() as u32;
            cpal::BufferSize::Fixed(want.clamp(min, max))
        }
        _ => cpal::BufferSize::Default,
    };
    Ok(cfg)
}

fn f32_fits(c: &cpal::SupportedStreamConfigRange, def: &cpal::SupportedStreamConfig) -> bool {
    c.sample_format() == cpal::SampleFormat::F32
        && c.channels() == def.channels()
        && c.min_sample_rate() <= def.sample_rate()
        && c.max_sample_rate() >= def.sample_rate()
}

/// Error callback: counts xruns, ignores notices that leave the stream
/// running, and marks the side lost for anything else.
fn error_handler(shared: Arc<Shared>, input: bool) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e: cpal::Error| match e.kind() {
        cpal::ErrorKind::Xrun => {
            if input {
                shared.meter.add_overrun();
            } else {
                shared.meter.add_underrun();
            }
        }
        cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged => {}
        _ => {
            let flag = if input {
                &shared.input_lost
            } else {
                &shared.output_lost
            };
            flag.store(true, Ordering::Release);
        }
    }
}

/// The running streams; dropping them stops the callbacks.
struct Streams {
    _input: cpal::Stream,
    _output: cpal::Stream,
}

/// Builds both streams with fresh rings and callback state and starts them:
/// first with small fixed callbacks, then, if the backend refuses, with the
/// device defaults.
fn build_streams(
    cfg: &EngineConfig,
    params: &Arc<SharedParams>,
    shared: &Arc<Shared>,
    capture_slot: &Mutex<Option<HeapCons<f32>>>,
    ai: Option<&Arc<dyn EnhancerSource>>,
) -> Result<Streams> {
    let in_dev = find_device(&cfg.input, true)
        .ok_or_else(|| anyhow!("input device not found: {}", cfg.input.name))?;
    let out_dev = find_device(&cfg.output, false)
        .ok_or_else(|| anyhow!("output device not found: {}", cfg.output.name))?;
    let devs = (&in_dev, &out_dev);
    match try_build(cfg, devs, true, params, shared, capture_slot, ai) {
        Ok(s) => Ok(s),
        Err(_) => try_build(cfg, devs, false, params, shared, capture_slot, ai),
    }
}

fn try_build(
    cfg: &EngineConfig,
    (in_dev, out_dev): (&cpal::Device, &cpal::Device),
    small: bool,
    params: &Arc<SharedParams>,
    shared: &Arc<Shared>,
    capture_slot: &Mutex<Option<HeapCons<f32>>>,
    ai: Option<&Arc<dyn EnhancerSource>>,
) -> Result<Streams> {
    let in_cfg = stream_config(in_dev, true, small).context("input")?;
    let out_cfg = stream_config(out_dev, false, small).context("output")?;

    let (ring_prod, ring_cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
    let (cap_prod, cap_cons) = HeapRb::<f32>::new(CAPTURE_CAPACITY).split();
    let mut input = InputPath::new(
        in_cfg.channels as usize,
        cfg.input_channel,
        in_cfg.sample_rate,
        ring_prod,
        cap_prod,
        // A fresh queue to the engine's one model.
        ai.map(|a| a.connect()),
        params.clone(),
        shared.clone(),
    )?;
    let mut output = OutputPath::new(
        out_cfg.channels as usize,
        out_cfg.sample_rate,
        ring_cons,
        shared.clone(),
    )?;
    shared.epoch.fetch_add(1, Ordering::AcqRel);
    *capture_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap_cons);
    shared.in_block_48k.store(0, R);
    shared.input_lost.store(false, Ordering::Release);
    shared.output_lost.store(false, Ordering::Release);

    let in_stream = in_dev
        .build_input_stream::<f32, _, _>(
            in_cfg,
            move |data: &[f32], _: &cpal::InputCallbackInfo| input.process(data),
            error_handler(shared.clone(), true),
            None,
        )
        .map_err(|e| anyhow!("cannot open input stream on {}: {e}", cfg.input.name))?;
    let out_stream = out_dev
        .build_output_stream::<f32, _, _>(
            out_cfg,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| output.render(data),
            error_handler(shared.clone(), false),
            None,
        )
        .map_err(|e| anyhow!("cannot open output stream on {}: {e}", cfg.output.name))?;
    // Output first, so input does not pile up while the output starts.
    out_stream
        .play()
        .map_err(|e| anyhow!("cannot start output stream: {e}"))?;
    in_stream
        .play()
        .map_err(|e| anyhow!("cannot start input stream: {e}"))?;
    Ok(Streams {
        _input: in_stream,
        _output: out_stream,
    })
}

// ---------------------------------------------------------------------------
// Supervisor

/// Owns the streams; runs on its own thread.
struct Supervisor {
    cfg: EngineConfig,
    params: Arc<SharedParams>,
    shared: Arc<Shared>,
    status: Arc<Mutex<EngineStatus>>,
    capture_slot: Arc<Mutex<Option<HeapCons<f32>>>>,
    ai: Option<Arc<dyn EnhancerSource>>,
    streams: Option<Streams>,
    last_poll: Instant,
}

impl Supervisor {
    fn build(&self) -> Result<Streams> {
        build_streams(
            &self.cfg,
            &self.params,
            &self.shared,
            &self.capture_slot,
            self.ai.as_ref(),
        )
    }

    fn status(&self) -> EngineStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn apply(&self, event: StreamEvent) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        *s = next_status(&s, event);
    }

    /// Runs until `stop` sends or its sender is dropped.
    fn run(mut self, stop: mpsc::Receiver<()>) {
        while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(TICK) {
            self.tick();
        }
        self.streams = None;
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = EngineStatus::Stopped;
    }

    fn tick(&mut self) {
        if self.shared.bypass_tripped.swap(false, Ordering::AcqRel) {
            self.apply(StreamEvent::Overrun);
        }

        let (was_in, was_out) = lost_sides(&self.status());
        if self.shared.input_lost.load(Ordering::Acquire) && !was_in {
            self.apply(StreamEvent::InputLost);
        }
        if self.shared.output_lost.load(Ordering::Acquire) && !was_out {
            self.apply(StreamEvent::OutputLost);
        }
        let (lost_in, lost_out) = lost_sides(&self.status());
        if !(lost_in || lost_out) {
            return;
        }
        // Stop both sides: a lone survivor would only produce xruns.
        self.streams = None;
        if self.last_poll.elapsed() < DEVICE_POLL {
            return;
        }
        self.last_poll = Instant::now();
        let listed = |key: &DeviceKey, devs: Vec<crate::DeviceInfo>| {
            let keys: Vec<DeviceKey> = devs.into_iter().map(|d| d.key).collect();
            resolve_key(key, &keys) != KeyMatch::Missing
        };
        let in_ok = !lost_in || listed(&self.cfg.input, list_inputs());
        let out_ok = !lost_out || listed(&self.cfg.output, list_outputs());
        if !(in_ok && out_ok) {
            return;
        }
        // A failed rebuild stays lost and is retried on the next poll.
        if let Ok(streams) = self.build() {
            self.streams = Some(streams);
            if lost_in {
                self.apply(StreamEvent::InputBack);
            }
            if lost_out {
                self.apply(StreamEvent::OutputBack);
            }
            if self.shared.bypass.load(Ordering::Acquire) {
                self.apply(StreamEvent::Overrun);
            }
        }
    }
}

fn lost_sides(status: &EngineStatus) -> (bool, bool) {
    match *status {
        EngineStatus::DeviceLost { input, output } => (input, output),
        _ => (false, false),
    }
}

// ---------------------------------------------------------------------------
// Engine

/// The live engine. `Send + Sync`: the cpal streams live on the supervisor
/// thread, everything here is atomics, channels and non-realtime mutexes.
pub struct Engine {
    params: Arc<SharedParams>,
    shared: Arc<Shared>,
    status: Arc<Mutex<EngineStatus>>,
    capture_slot: Arc<Mutex<Option<HeapCons<f32>>>>,
    ai: Option<Arc<dyn EnhancerSource>>,
    stop_tx: Option<mpsc::Sender<()>>,
    supervisor: Option<JoinHandle<()>>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Engine>();
};

/// Clears the capture flags however `capture` returns.
struct CaptureGuard<'a>(&'a Shared);

impl Drop for CaptureGuard<'_> {
    fn drop(&mut self) {
        self.0.capture_armed.store(false, Ordering::Release);
        self.0.capture_busy.store(false, Ordering::Release);
    }
}

impl Engine {
    /// Opens both devices and starts streaming. Returns once the streams run,
    /// or with the error that prevented it.
    pub fn start(cfg: EngineConfig, params: Arc<SharedParams>) -> Result<Engine> {
        Self::start_with_ai(cfg, params, None)
    }

    /// Like [`start`](Self::start), with an AI enhancer for the AI cleanup
    /// setting. The engine keeps `ai` (and so its model) for its life.
    pub fn start_with_ai(
        cfg: EngineConfig,
        params: Arc<SharedParams>,
        ai: Option<Arc<dyn EnhancerSource>>,
    ) -> Result<Engine> {
        let shared = Arc::new(Shared::default());
        let status = Arc::new(Mutex::new(EngineStatus::Stopped));
        let capture_slot = Arc::new(Mutex::new(None));
        let sup = Supervisor {
            cfg,
            params: params.clone(),
            shared: shared.clone(),
            status: status.clone(),
            capture_slot: capture_slot.clone(),
            ai: ai.clone(),
            streams: None,
            last_poll: Instant::now(),
        };
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let (stop_tx, stop_rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("anc-engine".into())
            .spawn(move || {
                let mut sup = sup;
                match sup.build() {
                    Ok(streams) => {
                        sup.streams = Some(streams);
                        *sup.status.lock().unwrap_or_else(|e| e.into_inner()) =
                            EngineStatus::Running;
                        let _ = ready_tx.send(Ok(()));
                        sup.run(stop_rx);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .context("cannot spawn the engine thread")?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Engine {
                params,
                shared,
                status,
                capture_slot,
                ai,
                stop_tx: Some(stop_tx),
                supervisor: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                bail!("the engine thread exited during start")
            }
        }
    }

    pub fn params(&self) -> &Arc<SharedParams> {
        &self.params
    }

    pub fn meter(&self) -> MeterSnapshot {
        self.shared.meter.snapshot()
    }

    pub fn status(&self) -> EngineStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// App-internal latency in ms, from the input callback to the output
    /// callback: ring fill, resampler buffers and delay, and the processor's
    /// latency (the one Normal settles at while it is still settling; with
    /// AI active this includes the model and its queue margin).
    pub fn latency_ms(&self) -> f32 {
        let s = &self.shared;
        let samples = s.ring_fill.load(R)
            + s.out_pending.load(R)
            + s.in_pending.load(R)
            + s.proc_latency.load(R);
        samples as f32 * 1000.0 / SR as f32
    }

    /// Underrun and overrun counts since start (xruns are counted, never
    /// logged, by the callbacks).
    pub fn xruns(&self) -> (u64, u64) {
        (self.shared.meter.underruns(), self.shared.meter.overruns())
    }

    pub fn stream_info(&self) -> StreamInfo {
        let s = &self.shared;
        StreamInfo {
            input_rate: s.in_rate.load(R),
            output_rate: s.out_rate.load(R),
            input_block: s.in_block.load(R),
            output_block: s.out_block.load(R),
            target_fill: s.target_fill.load(R),
        }
    }

    /// Records `seconds` of raw input (mono, 48 kHz, before processing).
    /// Blocks; call from a non-realtime thread. Fails when the input does
    /// not deliver within `seconds + 2 s`, or when the streams are rebuilt
    /// meanwhile.
    pub fn capture(&self, seconds: f32) -> Result<Vec<f32>> {
        if !(seconds > 0.0 && seconds <= MAX_CAPTURE_SECONDS) {
            bail!("capture length must be between 0 and {MAX_CAPTURE_SECONDS} s, got {seconds}");
        }
        if self.shared.capture_busy.swap(true, Ordering::AcqRel) {
            bail!("a capture is already running");
        }
        let _guard = CaptureGuard(&self.shared);
        let n = (seconds * SR as f32).round() as usize;
        let mut out = vec![0.0f32; n];
        let mut len = 0;
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        if let Some(c) = self.lock_capture().as_mut() {
            c.clear();
        }
        self.shared.capture_armed.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs_f32(seconds) + CAPTURE_GRACE;
        loop {
            {
                let mut slot = self.lock_capture();
                if self.shared.epoch.load(Ordering::Acquire) != epoch {
                    bail!("the audio device restarted during the capture");
                }
                if let Some(c) = slot.as_mut() {
                    len += c.pop_slice(&mut out[len..]);
                }
            }
            if len == n {
                return Ok(out);
            }
            if Instant::now() >= deadline {
                bail!(
                    "the input delivered {len} of {n} samples in time; is the microphone working?"
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn lock_capture(&self) -> std::sync::MutexGuard<'_, Option<HeapCons<f32>>> {
        self.capture_slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends an auto-bypass. The mode stays Off (the watchdog stored it);
    /// the caller re-enables Normal when it wants to.
    pub fn clear_auto_bypass(&self) {
        self.shared.bypass_tripped.store(false, Ordering::Release);
        self.shared.bypass.store(false, Ordering::Release);
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if *s == EngineStatus::AutoBypassed {
            *s = EngineStatus::Running;
        }
    }

    /// The AI model's state; `None` when the engine has no enhancer.
    pub fn ai_state(&self) -> Option<EnhancerState> {
        self.ai.as_ref().map(|a| a.state())
    }

    /// The output currently follows the AI path.
    pub fn ai_active(&self) -> bool {
        self.shared.ai_active.load(Ordering::Acquire)
    }

    /// AI was turned off after the worker repeatedly fell behind; it stays
    /// off until [`clear_ai_auto_disable`](Self::clear_ai_auto_disable).
    pub fn ai_auto_disabled(&self) -> bool {
        self.shared.ai_disabled.load(Ordering::Acquire)
    }

    /// Lets AI run again (when the setting is on).
    pub fn clear_ai_auto_disable(&self) {
        self.shared.ai_disabled.store(false, Ordering::Release);
    }

    /// Starts with AI auto-disabled, e.g. to carry the latch over from the
    /// engine this one replaces.
    pub fn latch_ai_auto_disable(&self) {
        self.shared.ai_disabled.store(true, Ordering::Release);
    }

    /// Worker misses on the current streams.
    pub fn ai_misses(&self) -> u64 {
        self.shared.ai_misses.load(R)
    }

    /// Stops the streams and the supervisor.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_tx.take();
        if let Some(h) = self.supervisor.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anc_dsp::Calibration;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    // Counts allocations made on the current thread while `COUNTING` is set.
    struct CountingAlloc;
    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if COUNTING.with(|c| c.get()) {
                ALLOCS.with(|a| a.set(a.get() + 1));
            }
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    const CAL: Calibration = Calibration {
        level_db: -25.0,
        distance_cm: 15.0,
        noise_floor_db: -70.0,
    };

    fn sine(freq: f64, rate: u32, start: usize, out: &mut [f32]) {
        for (i, s) in out.iter_mut().enumerate() {
            let t = (start + i) as f64 / rate as f64;
            *s = (0.5 * (2.0 * std::f64::consts::PI * freq * t).sin()) as f32;
        }
    }

    /// Frequency from rising zero crossings.
    fn frequency(x: &[f32], rate: u32) -> f64 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        let (first, last) = (ups[0], *ups.last().unwrap());
        (ups.len() - 1) as f64 * rate as f64 / (last - first) as f64
    }

    struct Rig {
        params: Arc<SharedParams>,
        shared: Arc<Shared>,
        input: InputPath,
        capture: HeapCons<f32>,
    }

    /// An input path whose ring consumer is returned separately.
    fn input_rig(channels: usize, rate: u32) -> (Rig, HeapCons<f32>) {
        input_rig_with(channels, rate, None)
    }

    fn input_rig_with(
        channels: usize,
        rate: u32,
        enhancer: Option<Box<dyn Enhancer>>,
    ) -> (Rig, HeapCons<f32>) {
        let params = Arc::new(SharedParams::new());
        let shared = Arc::new(Shared::default());
        let (prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let (cap_prod, capture) = HeapRb::<f32>::new(CAPTURE_CAPACITY).split();
        let input = InputPath::new(
            channels,
            None,
            rate,
            prod,
            cap_prod,
            enhancer,
            params.clone(),
            shared.clone(),
        )
        .unwrap();
        // Debug builds are slow; only the watchdog test wants overruns.
        let mut input = input;
        input.budget_scale = 1000.0;
        (
            Rig {
                params,
                shared,
                input,
                capture,
            },
            cons,
        )
    }

    #[test]
    fn engine_status_transitions_on_device_loss() {
        use EngineStatus::*;
        let s = next_status(&Running, StreamEvent::InputLost);
        assert_eq!(
            s,
            DeviceLost {
                input: true,
                output: false
            }
        );
        let s = next_status(&s, StreamEvent::OutputLost);
        assert_eq!(
            s,
            DeviceLost {
                input: true,
                output: true
            }
        );
        let s = next_status(&s, StreamEvent::InputBack);
        assert_eq!(
            s,
            DeviceLost {
                input: false,
                output: true
            }
        );
        let s = next_status(&s, StreamEvent::OutputBack);
        assert_eq!(s, Running);
        assert_eq!(next_status(&Running, StreamEvent::Overrun), AutoBypassed);
    }

    #[test]
    fn status_edge_cases() {
        use EngineStatus::*;
        let lost = DeviceLost {
            input: true,
            output: false,
        };
        // An overrun while a device is lost does not hide the loss.
        assert_eq!(next_status(&lost, StreamEvent::Overrun), lost);
        // Loss while bypassed shows the loss; return gives Running (the
        // supervisor re-applies Overrun while the bypass latch is set).
        let s = next_status(&AutoBypassed, StreamEvent::InputLost);
        assert_eq!(s, lost);
        assert_eq!(next_status(&s, StreamEvent::InputBack), Running);
        // A "back" for a side that was not lost changes nothing.
        assert_eq!(next_status(&Running, StreamEvent::OutputBack), Running);
        assert_eq!(
            next_status(&AutoBypassed, StreamEvent::InputBack),
            AutoBypassed
        );
        // Stopped is final.
        assert_eq!(next_status(&Stopped, StreamEvent::InputLost), Stopped);
        assert_eq!(next_status(&Stopped, StreamEvent::Overrun), Stopped);
    }

    #[test]
    fn input_resamples_44k1_to_48k_keeping_pitch() {
        let (mut rig, mut ring) = input_rig(2, 44_100);
        let mut mono = vec![0.0; 441];
        let mut stereo = vec![0.0; 882];
        let mut got = Vec::new();
        let mut tmp = vec![0.0; RING_CAPACITY];
        for block in 0..100 {
            sine(1000.0, 44_100, block * 441, &mut mono);
            upmix(&mono, 2, &mut stereo);
            rig.input.process(&stereo);
            let n = ring.pop_slice(&mut tmp);
            got.extend_from_slice(&tmp[..n]);
        }
        // One second in -> one second out, less the carry.
        assert!((47_900..=48_000).contains(&got.len()), "len {}", got.len());
        let f = frequency(&got[1000..], 48_000);
        assert!((f - 1000.0).abs() < 1.0, "pitch {f} Hz");
    }

    /// Feeds `out` 48 kHz input at the rate the device consumes it and
    /// renders `secs` of output in `block`-frame callbacks; returns the
    /// first channel.
    fn run_output(
        out_rate: u32,
        channels: usize,
        block: usize,
        secs: f64,
    ) -> (Vec<f32>, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
        let (mut prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let mut path = OutputPath::new(channels, out_rate, cons, shared.clone()).unwrap();
        let mut data = vec![0.0; block * channels];
        let mut src = vec![0.0; 4096];
        let mut produced = 0usize;
        let mut rendered = 0usize;
        let mut left = Vec::new();
        while (rendered as f64) < secs * out_rate as f64 {
            // Input runs ahead of the output by the target fill.
            let due =
                ((rendered + block) as f64 * SR as f64 / out_rate as f64) as usize + TARGET_FILL;
            if due > produced {
                let n = due - produced;
                sine(1000.0, SR as u32, produced, &mut src[..n]);
                prod.push_slice(&src[..n]);
                produced += n;
            }
            path.render(&mut data);
            for frame in data.chunks(channels) {
                assert!(frame.iter().all(|&s| s == frame[0]), "channels differ");
                left.push(frame[0]);
            }
            rendered += block;
        }
        (left, shared)
    }

    #[test]
    fn output_resamples_48k_to_44k1_keeping_pitch() {
        // The drift loop settles over a few seconds; measure the last 3 s.
        let (out, shared) = run_output(44_100, 2, 128, 10.0);
        let f = frequency(&out[out.len() - 3 * 44_100..], 44_100);
        assert!((f - 1000.0).abs() < 1.0, "pitch {f} Hz");
        assert_eq!(shared.meter.underruns(), 0);
    }

    #[test]
    fn output_at_48k_keeps_pitch_without_underruns() {
        let (out, shared) = run_output(48_000, 1, 256, 10.0);
        let f = frequency(&out[out.len() - 3 * 48_000..], 48_000);
        assert!((f - 1000.0).abs() < 1.0, "pitch {f} Hz");
        assert_eq!(shared.meter.underruns(), 0);
        // 256-frame callbacks need more than the 240-sample default target.
        assert_eq!(
            shared.target_fill.load(R),
            OutputPath::required_target(256, 0)
        );
    }

    #[test]
    fn underrun_fades_to_zero_over_2ms_and_counts_once() {
        let shared = Arc::new(Shared::default());
        let (mut prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let mut path = OutputPath::new(1, 48_000, cons, shared.clone()).unwrap();
        prod.push_slice(&[0.5; 2000]);
        let mut out = Vec::new();
        let mut data = [0.0f32; 128];
        for _ in 0..30 {
            path.render(&mut data);
            out.extend_from_slice(&data);
        }
        let fade = 48_000 * FADE_MS / 1000;
        // Every step stays small (no click), including the fade-in after
        // priming and the fade-out at the underrun.
        let max_step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        // The fade-in gain starts while the resampler still emits its
        // (zero) start-up delay, so its first step can be a few fade steps.
        assert!(max_step <= 0.5 * 5.0 / fade as f32, "step {max_step}");
        assert!(
            out.iter().any(|&s| (s - 0.5).abs() < 1e-3),
            "never reached the signal"
        );
        assert_eq!(*out.last().unwrap(), 0.0);
        let last_loud = out.iter().rposition(|&s| s.abs() > 0.45).unwrap();
        let first_zero = out.iter().skip(last_loud).position(|&s| s == 0.0).unwrap();
        assert!(first_zero <= fade + 1, "fade took {first_zero} samples");
        assert_eq!(shared.meter.underruns(), 1, "one underrun episode");
    }

    #[test]
    fn far_overfill_resyncs_to_target() {
        let shared = Arc::new(Shared::default());
        let (mut prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let mut path = OutputPath::new(1, 48_000, cons, shared.clone()).unwrap();
        // Before anything plays, the excess is dropped without an xrun.
        prod.push_slice(&vec![0.1; 10_000]);
        let mut data = [0.0f32; 128];
        path.render(&mut data);
        assert!(shared.ring_fill.load(R) <= TARGET_FILL);
        assert_eq!(shared.meter.overruns(), 0);
        // While playing, a resync is counted.
        prod.push_slice(&vec![0.1; 10_000]);
        path.render(&mut data);
        assert!(shared.ring_fill.load(R) <= TARGET_FILL);
        assert_eq!(shared.meter.overruns(), 1);
    }

    #[test]
    fn off_meter_values() {
        // 0.5-amplitude square wave: RMS 0.5 = -6.02 dBFS.
        let m = off_meter(0.25 * 480.0, 480, None, 30.0);
        assert!((m.level_db + 6.0206).abs() < 1e-3, "{}", m.level_db);
        assert_eq!(
            (m.threshold_db, m.gate_open, m.distance_cm),
            (-120.0, false, None)
        );
        let m = off_meter(0.0, 0, Some(CAL), 30.0);
        assert_eq!(m.level_db, -120.0);
        assert_eq!(m.threshold_db, open_threshold_db(&CAL, 30.0));
        assert_eq!(m.distance_cm, None);
    }

    #[test]
    fn off_mode_meters_raw_level_and_passes_audio_bit_exact() {
        let (mut rig, mut ring) = input_rig(1, 48_000);
        let mut block = [0.0f32; 480];
        sine(1000.0, 48_000, 0, &mut block);
        rig.input.process(&block);
        let m = rig.shared.meter.snapshot();
        // 0.5-amplitude sine: RMS 0.3536 = -9.03 dBFS.
        assert!((m.level_db + 9.03).abs() < 0.05, "{}", m.level_db);
        assert_eq!(
            (m.threshold_db, m.gate_open, m.distance_cm),
            (-120.0, false, None)
        );
        let mut out = [0.0f32; 480];
        assert_eq!(ring.pop_slice(&mut out), 480);
        assert_eq!(out, block, "Off must be bit-exact passthrough");

        rig.params.set_all(60.0, 0.4, None, Some(CAL));
        rig.input.process(&block);
        let m = rig.shared.meter.snapshot();
        assert_eq!(m.threshold_db, open_threshold_db(&CAL, 60.0));
        assert!((m.level_db + 9.03).abs() < 0.05);
        assert!(!m.gate_open);
    }

    #[test]
    fn non_finite_input_never_reaches_the_rings_or_the_meter() {
        let (mut rig, mut ring) = input_rig(2, 44_100);
        rig.params.set_calibration(Some(CAL));
        rig.params.set_mode(Mode::Normal);
        rig.shared.capture_armed.store(true, R);
        let mut mono = vec![0.0; 441];
        let mut stereo = vec![0.0; 882];
        for i in 0..100 {
            sine(440.0, 44_100, i * 441, &mut mono);
            upmix(&mono, 2, &mut stereo);
            if i == 50 {
                stereo[10] = f32::NAN;
                stereo[11] = f32::INFINITY;
            }
            rig.input.process(&stereo);
            assert!(rig.shared.meter.snapshot().level_db.is_finite());
        }
        let mut got = vec![0.0; 48_000];
        let n = rig.capture.pop_slice(&mut got);
        assert!(n > 40_000 && got[..n].iter().all(|x| x.is_finite()));
        let n = ring.pop_slice(&mut got);
        assert!(n > 20_000 && got[..n].iter().all(|x| x.is_finite()));
        // The gate opened again after the bad samples.
        assert!(rig.shared.meter.snapshot().gate_open);
    }

    #[test]
    fn windowed_max_forgets_an_outlier_within_five_seconds() {
        let mut m = WindowedMax::new(IN_BLOCK_WINDOW);
        assert_eq!(m.update(4096), 4096);
        let mut frames = 4096;
        let mut last = 0;
        while frames < 2 * SR {
            last = m.update(128);
            frames += 128;
        }
        assert_eq!(last, 4096, "still remembered after 2 s");
        while frames < 5 * SR + 128 {
            last = m.update(128);
            frames += 128;
        }
        assert_eq!(last, 128, "forgotten after 5 s");
        // A steady size is always reported.
        assert_eq!(m.update(256), 256);
    }

    #[test]
    fn ring_target_comes_down_after_one_oversized_callback() {
        let (mut rig, ring) = input_rig(1, 48_000);
        let mut out = OutputPath::new(1, 48_000, ring, rig.shared.clone()).unwrap();
        let mut data = vec![0.0; 128];
        rig.input.process(&[0.1; 4096]);
        out.render(&mut data);
        let high = rig.shared.target_fill.load(R);
        assert_eq!(high, OutputPath::required_target(128, 4096));
        let fill_before = rig.shared.ring_fill.load(R);
        // The target comes down after 2.5-5 s; draining at the drift
        // controller's 0.5 % takes several seconds more.
        for _ in 0..(16 * SR / 128) {
            rig.input.process(&[0.1; 128]);
            out.render(&mut data);
        }
        assert_eq!(
            rig.shared.target_fill.load(R),
            OutputPath::required_target(128, 128)
        );
        // The excess drains through the drift controller: no audio is
        // dropped, so no overrun is counted.
        assert_eq!(rig.shared.meter.overruns(), 0);
        let fill_after = rig.shared.ring_fill.load(R);
        assert!(
            fill_after <= OutputPath::required_target(128, 128) + RESYNC_EXCESS
                && fill_after < fill_before,
            "fill {fill_before} -> {fill_after}"
        );
    }

    #[test]
    fn full_ring_counts_one_overrun_per_episode() {
        let (mut rig, mut ring) = input_rig(1, 48_000);
        let block = [0.1f32; 4800];
        for _ in 0..20 {
            rig.input.process(&block); // 96 000 samples into a 24 000 ring
        }
        assert_eq!(rig.shared.meter.overruns(), 1);
        ring.clear();
        rig.input.process(&block);
        for _ in 0..10 {
            rig.input.process(&block);
        }
        assert_eq!(rig.shared.meter.overruns(), 2);
    }

    #[test]
    fn params_apply_on_generation_change_and_mode_follows() {
        let (mut rig, _ring) = input_rig(1, 48_000);
        let block = [0.0f32; 480];
        rig.params.set_calibration(Some(CAL));
        rig.params.set_mode(Mode::Normal);
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Normal);
        let t30 = rig.shared.meter.snapshot().threshold_db;
        rig.params.set_max_distance_cm(60.0);
        rig.input.process(&block);
        let t60 = rig.shared.meter.snapshot().threshold_db;
        assert!(t60 < t30 - 5.0, "threshold {t30} -> {t60}");
        // While Normal is settling the latency reports the full 480.
        assert_eq!(rig.shared.proc_latency.load(R), 480);
        rig.params.set_mode(Mode::Off);
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Off);
    }

    #[test]
    fn normal_requested_before_calibration_applies_once_it_arrives() {
        let (mut rig, _ring) = input_rig(1, 48_000);
        let block = [0.0f32; 480];
        rig.params.set_mode(Mode::Normal);
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Off);
        rig.params.set_calibration(Some(CAL));
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Normal);
    }

    #[test]
    fn watchdog_trip_forces_off_and_latches() {
        let (mut rig, _ring) = input_rig(1, 48_000);
        rig.input.budget_scale = 0.0;
        rig.params.set_calibration(Some(CAL));
        rig.params.set_mode(Mode::Normal);
        let mut block = [0.0f32; 480];
        sine(300.0, 48_000, 0, &mut block);
        for _ in 0..3 {
            rig.input.process(&block);
        }
        assert_eq!(rig.params.mode(), Mode::Off);
        assert!(rig.shared.bypass.load(R));
        assert!(rig.shared.bypass_tripped.load(R));
        assert!(rig.shared.meter.overruns() >= 1);
        assert_eq!(rig.input.processor.mode(), Mode::Off);
        // Requests for Normal are refused until the latch is cleared.
        rig.input.budget_scale = 1000.0;
        rig.params.set_mode(Mode::Normal);
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Off);
        rig.shared.bypass.store(false, R);
        rig.input.process(&block);
        assert_eq!(rig.input.processor.mode(), Mode::Normal);
    }

    #[test]
    fn capture_copies_raw_input_only_while_armed() {
        let (mut rig, _ring) = input_rig(1, 48_000);
        rig.params.set_calibration(Some(CAL));
        rig.params.set_mode(Mode::Normal);
        let mut block = [0.0f32; 480];
        sine(300.0, 48_000, 0, &mut block);
        rig.input.process(&block);
        assert_eq!(rig.capture.occupied_len(), 0);
        rig.shared.capture_armed.store(true, R);
        for _ in 0..3 {
            rig.input.process(&block);
        }
        let mut got = vec![0.0; 2000];
        assert_eq!(rig.capture.pop_slice(&mut got), 1440);
        for c in got[..1440].chunks(480) {
            assert_eq!(c, &block[..], "capture must be the raw input");
        }
    }

    #[test]
    fn callbacks_do_not_allocate() {
        let (mut rig, ring) = input_rig(2, 44_100);
        let shared = rig.shared.clone();
        let mut out = OutputPath::new(2, 44_100, ring, shared.clone()).unwrap();
        rig.params.set_calibration(Some(CAL));
        rig.params.set_mode(Mode::Normal);
        rig.shared.capture_armed.store(true, R);
        let mut mono = vec![0.0; 441];
        let mut stereo = vec![0.0; 882];
        let mut data = vec![0.0; 882];
        let mut run = |rig: &mut Rig, out: &mut OutputPath, i: usize| {
            sine(440.0, 44_100, i * 441, &mut mono);
            upmix(&mono, 2, &mut stereo);
            rig.input.process(&stereo);
            out.render(&mut data);
            let mut sink = [0.0f32; 1024];
            while rig.capture.pop_slice(&mut sink) > 0 {}
        };
        for i in 0..50 {
            run(&mut rig, &mut out, i);
        }
        COUNTING.with(|c| c.set(true));
        for i in 50..300 {
            run(&mut rig, &mut out, i);
            rig.params.mode(); // params reads too
        }
        COUNTING.with(|c| c.set(false));
        assert_eq!(ALLOCS.with(|a| a.get()), 0, "callbacks allocated");
        assert_eq!(rig.input.processor.mode(), Mode::Normal);
    }

    /// Identity "model" with the DFN latency that processes every full hop
    /// at once inside `push`, unless stalled.
    struct InstantFake {
        raw: Vec<f32>,
        line: std::collections::VecDeque<f32>,
        out: std::collections::VecDeque<f32>,
        stalled: Arc<AtomicBool>,
    }

    impl InstantFake {
        fn new() -> (Self, Arc<AtomicBool>) {
            let stalled = Arc::new(AtomicBool::new(false));
            (
                Self {
                    raw: Vec::new(),
                    line: std::iter::repeat_n(0.0, 1440).collect(),
                    out: Default::default(),
                    stalled: stalled.clone(),
                },
                stalled,
            )
        }
    }

    impl Enhancer for InstantFake {
        fn hop(&self) -> usize {
            480
        }
        fn latency_samples(&self) -> usize {
            1440
        }
        fn request(&mut self) {}
        fn state(&self) -> EnhancerState {
            EnhancerState::Ready
        }
        fn set_atten_lim_db(&mut self, _: f32) {}
        fn push(&mut self, raw: &[f32]) -> usize {
            self.raw.extend_from_slice(raw);
            if !self.stalled.load(R) {
                while self.raw.len() >= 480 {
                    for x in self.raw.drain(..480) {
                        self.line.push_back(x);
                        self.out.push_back(self.line.pop_front().unwrap());
                    }
                }
            }
            raw.len()
        }
        fn available(&self) -> usize {
            self.out.len()
        }
        fn pop(&mut self, out: &mut [f32]) -> usize {
            let n = out.len().min(self.out.len());
            for o in &mut out[..n] {
                *o = self.out.pop_front().unwrap();
            }
            n
        }
        fn skip(&mut self, n: usize) -> usize {
            let n = n.min(self.out.len());
            self.out.drain(..n);
            n
        }
    }

    #[test]
    fn ai_latency_and_auto_disable_reach_the_shared_state() {
        let (fake, stalled) = InstantFake::new();
        let (mut rig, mut ring) = input_rig_with(1, 48_000, Some(Box::new(fake)));
        rig.params.set_calibration(Some(CAL));
        rig.params.set_ai_cleanup(true);
        rig.params.set_mode(Mode::Normal);
        let mut block = [0.0f32; 128];
        let mut sink = [0.0f32; 4096];
        let mut run = |rig: &mut Rig, n: usize, start: usize| {
            for i in 0..n {
                sine(300.0, 48_000, start + i * 128, &mut block);
                rig.input.process(&block);
                while ring.pop_slice(&mut sink) > 0 {}
            }
        };
        // While settling, the latency Normal will have with AI.
        run(&mut rig, 1, 0);
        let ai_lat = 128 + 48 + 2 * 480 - 1 + 1440;
        assert_eq!(rig.shared.proc_latency.load(R), ai_lat);
        run(&mut rig, 100, 128);
        assert!(rig.input.processor.ai_active());
        assert!(rig.shared.ai_active.load(R));
        assert_eq!(rig.shared.proc_latency.load(R), ai_lat);

        // A stalled worker: AI goes off, latched in the shared state, and
        // classic Normal continues.
        stalled.store(true, R);
        run(&mut rig, 100, 101 * 128);
        assert!(rig.shared.ai_disabled.load(R));
        assert!(!rig.shared.ai_active.load(R));
        assert!(rig.shared.ai_misses.load(R) >= 1);
        assert_eq!(rig.input.processor.mode(), Mode::Normal);
        assert_eq!(rig.shared.proc_latency.load(R), 480);
        // The setting is untouched; the latch keeps AI off.
        assert!(rig.params.ai_cleanup());
        stalled.store(false, R);
        run(&mut rig, 100, 201 * 128);
        assert!(!rig.input.processor.ai_active());

        // Clearing the latch brings it back.
        rig.shared.ai_disabled.store(false, R);
        run(&mut rig, 100, 301 * 128);
        assert!(!rig.input.processor.ai_auto_disabled());
        assert!(rig.shared.ai_active.load(R));
        // And the setting turns it off.
        rig.params.set_ai_cleanup(false);
        run(&mut rig, 20, 401 * 128);
        assert!(!rig.shared.ai_active.load(R));
        assert_eq!(rig.shared.proc_latency.load(R), 480);
    }

    /// The real model on its worker thread: the callbacks still never
    /// allocate with AI on. Between callbacks the test waits for the worker
    /// to finish the hops it was given, so CPU load cannot starve it into
    /// auto-disable; misses would be allowed anyway (the fallback must be
    /// allocation-free too). Real-time keeping-up is checked separately by
    /// the ignored `ai_keeps_up_in_real_time`.
    #[test]
    fn callbacks_do_not_allocate_with_ai_on() {
        let worker = anc_ai::AiWorker::spawn().unwrap();
        let (mut rig, ring) = input_rig_with(2, 44_100, Some(worker.connect()));
        let shared = rig.shared.clone();
        let mut out = OutputPath::new(2, 44_100, ring, shared.clone()).unwrap();
        rig.params.set_calibration(Some(CAL));
        rig.params.set_ai_cleanup(true);
        rig.params.set_mode(Mode::Normal);
        rig.shared.capture_armed.store(true, R);
        let mut mono = vec![0.0; 441];
        let mut stereo = vec![0.0; 882];
        let mut data = vec![0.0; 882];
        let mut run = |rig: &mut Rig, out: &mut OutputPath, i: usize| {
            sine(440.0, 44_100, i * 441, &mut mono);
            upmix(&mono, 2, &mut stereo);
            rig.input.process(&stereo);
            out.render(&mut data);
            let mut sink = [0.0f32; 1024];
            while rig.capture.pop_slice(&mut sink) > 0 {}
        };
        // The first callback asks for the model; wait for it to load.
        run(&mut rig, &mut out, 0);
        let t0 = Instant::now();
        while worker.state() != EnhancerState::Ready {
            assert!(t0.elapsed() < Duration::from_secs(60), "model never loaded");
            std::thread::sleep(Duration::from_millis(10));
        }
        let idle = Duration::from_secs(30);
        for i in 1..50 {
            run(&mut rig, &mut out, i);
            worker.wait_idle(idle);
        }
        let mut active = 0;
        for i in 50..300 {
            COUNTING.with(|c| c.set(true));
            run(&mut rig, &mut out, i);
            rig.params.mode();
            COUNTING.with(|c| c.set(false));
            active += usize::from(rig.input.processor.ai_active());
            worker.wait_idle(idle);
        }
        assert_eq!(ALLOCS.with(|a| a.get()), 0, "callbacks allocated");
        assert!(active > 0, "AI never ran while counting");
        drop(rig);
    }

    /// Paced at real time, the worker keeps up: no misses. Timing-sensitive,
    /// so not run by default:
    /// `cargo test -p anc-engine --release ai_keeps_up_in_real_time -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn ai_keeps_up_in_real_time() {
        for (rate, block) in [(48_000u32, 128usize), (44_100, 441), (48_000, 480)] {
            let r = measure_end_to_end(rate, block, true, true);
            assert_eq!(r.misses, 0, "{rate}/{block}: the worker fell behind");
        }
    }

    /// Drives both callbacks with noise (gate open, noise strength 0, so the
    /// AI path passes half the noise) and returns the delay found by
    /// cross-correlating the output with the input, the latency the engine
    /// reports (averaged over the last seconds) and the processor's latency.
    /// With `paced` the loop runs at real time so the worker runs as live;
    /// otherwise it waits for the worker after every callback, which makes
    /// the result independent of CPU speed and load.
    fn measure_end_to_end(rate: u32, block: usize, ai: bool, paced: bool) -> EndToEnd {
        let worker = anc_ai::AiWorker::spawn().unwrap();
        let (mut rig, ring) = input_rig_with(1, rate, Some(worker.connect()));
        let mut out = OutputPath::new(1, rate, ring, rig.shared.clone()).unwrap();
        let low = Calibration {
            level_db: -60.0,
            distance_cm: 15.0,
            noise_floor_db: -100.0,
        };
        rig.params.set_all(30.0, 0.0, None, Some(low));
        rig.params.set_ai_cleanup(ai);
        rig.params.set_mode(Mode::Normal);
        let total = 3 * rate as usize;
        let mut seed = 0x1234_5678_u64;
        let input: Vec<f32> = (0..total)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                ((seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * 0.3
            })
            .collect();
        let mut output = Vec::with_capacity(total);
        let mut data = vec![0.0; block];
        // The first callback asks for the model; wait until it is loaded.
        rig.input.process(&vec![0.0; block]);
        out.render(&mut data);
        let t0 = Instant::now();
        while ai && worker.state() != EnhancerState::Ready {
            assert!(t0.elapsed() < Duration::from_secs(30), "model never loaded");
            std::thread::sleep(Duration::from_millis(5));
        }
        let pace = Duration::from_secs_f64(block as f64 / rate as f64);
        let mut next = Instant::now();
        let mut reported = Vec::new();
        for (i, chunk) in input.chunks_exact(block).enumerate() {
            rig.input.process(chunk);
            out.render(&mut data);
            output.extend_from_slice(&data);
            if i * block > rate as usize {
                let s = &rig.shared;
                let samples = s.ring_fill.load(R)
                    + s.out_pending.load(R)
                    + s.in_pending.load(R)
                    + s.proc_latency.load(R);
                reported.push(samples as f32 * 1000.0 / SR as f32);
            }
            if ai && paced {
                next += pace;
                if let Some(d) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
            } else if ai {
                worker.wait_idle(Duration::from_secs(30));
            }
        }
        if !paced {
            assert_eq!(rig.input.processor.ai_active(), ai, "{rate}/{block}");
            assert_eq!(rig.input.processor.ai_misses(), 0, "{rate}/{block}");
        }
        // 0.3 s of the settled stretch is plenty for a sharp peak.
        let (from, to) = (
            2 * rate as usize,
            2 * rate as usize + rate as usize * 3 / 10,
        );
        let lag = (0..rate as usize / 10)
            .max_by(|&a, &b| {
                let c = |d: usize| -> f64 {
                    (from..to)
                        .map(|i| f64::from(input[i]) * f64::from(output[i + d]))
                        .sum()
                };
                c(a).total_cmp(&c(b))
            })
            .unwrap();
        let measured = lag as f32 * 1000.0 / rate as f32;
        let avg = reported.iter().sum::<f32>() / reported.len() as f32;
        let misses = rig.input.processor.ai_misses();
        eprintln!(
            "AI {ai}, {rate} Hz / {block}-frame callbacks: measured {measured:.2} ms, \
             reported {avg:.2} ms, processor {} samples, misses {misses}",
            rig.input.processor.latency_samples()
        );
        EndToEnd {
            measured,
            reported: avg,
            processor: rig.input.processor.latency_samples(),
            misses,
        }
    }

    /// App-added delay accepted with 10 ms callbacks (ruling: <= 70 ms).
    const AI_LIMIT_10MS: f32 = 70.0;

    struct EndToEnd {
        /// Cross-correlation delay, ms.
        measured: f32,
        /// The engine's own latency figure, averaged, ms.
        reported: f32,
        /// Processor latency, samples.
        processor: usize,
        misses: u64,
    }

    /// The real model end to end through both callbacks: what AI adds to
    /// the measured delay is exactly the processor latency it reports, the
    /// engine's estimate is off by the same amount with and without AI (its
    /// ring-fill average, not the AI stage), and with ~2.7 ms callbacks the
    /// app-added delay stays under the 60 ms target.
    #[test]
    fn ai_end_to_end_delay_matches_the_reported_latency() {
        for (rate, block) in [(48_000u32, 128usize), (44_100, 441), (48_000, 480)] {
            let ai = measure_end_to_end(rate, block, true, false);
            let cl = measure_end_to_end(rate, block, false, false);
            let added_ms = (ai.processor - cl.processor) as f32 * 1000.0 / SR as f32;
            assert!(
                ((ai.measured - cl.measured) - added_ms).abs() < 0.5,
                "{rate}/{block}: AI added {:.2} ms, reported {added_ms:.2} ms",
                ai.measured - cl.measured
            );
            assert!(
                ((ai.reported - ai.measured) - (cl.reported - cl.measured)).abs() < 0.5,
                "{rate}/{block}: estimate error {:.2} ms with AI, {:.2} ms without",
                ai.reported - ai.measured,
                cl.reported - cl.measured
            );
            assert!(
                ai.measured <= ai.reported + 0.5,
                "{rate}/{block}: under-reported"
            );
            let limit = if block <= 128 { 60.0 } else { AI_LIMIT_10MS };
            assert!(ai.measured < limit, "{rate}/{block}: {:.2} ms", ai.measured);
        }
    }

    /// Needs real devices and mic permission; run with `--ignored` and
    /// `ANC_TEST_INPUT` / `ANC_TEST_OUTPUT` set to device names (never route
    /// a built-in mic to built-in speakers).
    #[test]
    #[ignore]
    fn live_capture_smoke() {
        let (Ok(i), Ok(o)) = (
            std::env::var("ANC_TEST_INPUT"),
            std::env::var("ANC_TEST_OUTPUT"),
        ) else {
            eprintln!("ANC_TEST_INPUT / ANC_TEST_OUTPUT not set; skipped");
            return;
        };
        let find = |devs: Vec<crate::DeviceInfo>, q: &str| {
            devs.into_iter()
                .find(|d| d.key.name.contains(q))
                .unwrap()
                .key
        };
        let cfg = EngineConfig {
            input: find(list_inputs(), &i),
            output: find(list_outputs(), &o),
            input_channel: None,
        };
        let engine = Engine::start(cfg, Arc::new(SharedParams::new())).unwrap();
        assert_eq!(engine.status(), EngineStatus::Running);
        let t0 = Instant::now();
        let got = engine.capture(1.0).unwrap();
        assert_eq!(got.len(), 48_000);
        assert!(t0.elapsed() < Duration::from_secs(3));
        let peak = got.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        eprintln!(
            "captured 1 s, peak {peak}, latency {} ms",
            engine.latency_ms()
        );
        assert!(engine.capture(0.0).is_err());
        engine.stop();
    }

    /// Forces a device-loss rebuild on real devices; same env vars as
    /// `live_capture_smoke`.
    #[test]
    #[ignore]
    fn live_rebuild_and_bypass() {
        let (Ok(i), Ok(o)) = (
            std::env::var("ANC_TEST_INPUT"),
            std::env::var("ANC_TEST_OUTPUT"),
        ) else {
            eprintln!("ANC_TEST_INPUT / ANC_TEST_OUTPUT not set; skipped");
            return;
        };
        let find = |devs: Vec<crate::DeviceInfo>, q: &str| {
            devs.into_iter()
                .find(|d| d.key.name.contains(q))
                .unwrap()
                .key
        };
        let cfg = EngineConfig {
            input: find(list_inputs(), &i),
            output: find(list_outputs(), &o),
            input_channel: None,
        };
        let engine = Engine::start(cfg, Arc::new(SharedParams::new())).unwrap();
        let wait_for = |want: &EngineStatus, limit: Duration| {
            let t0 = Instant::now();
            while engine.status() != *want {
                assert!(
                    t0.elapsed() < limit,
                    "status {:?}, wanted {want:?}",
                    engine.status()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        // A capture in flight when the streams are rebuilt errors out.
        let epoch = engine.shared.epoch.load(R);
        std::thread::scope(|s| {
            let cap = s.spawn(|| engine.capture(3.0));
            std::thread::sleep(Duration::from_millis(300));
            engine.shared.input_lost.store(true, Ordering::Release);
            wait_for(
                &EngineStatus::DeviceLost {
                    input: true,
                    output: false,
                },
                Duration::from_millis(500),
            );
            wait_for(&EngineStatus::Running, Duration::from_secs(3));
            let err = cap.join().unwrap().unwrap_err();
            eprintln!("in-flight capture: {err}");
        });
        assert!(
            engine.shared.epoch.load(R) > epoch,
            "streams were not rebuilt"
        );
        // The rebuilt streams deliver audio.
        assert_eq!(engine.capture(0.5).unwrap().len(), 24_000);

        // Auto-bypass shows, survives a loss, and clears.
        engine.shared.bypass.store(true, Ordering::Release);
        engine.shared.bypass_tripped.store(true, Ordering::Release);
        wait_for(&EngineStatus::AutoBypassed, Duration::from_millis(500));
        engine.shared.output_lost.store(true, Ordering::Release);
        wait_for(
            &EngineStatus::DeviceLost {
                input: false,
                output: true,
            },
            Duration::from_millis(500),
        );
        wait_for(&EngineStatus::AutoBypassed, Duration::from_secs(3));
        engine.clear_auto_bypass();
        assert_eq!(engine.status(), EngineStatus::Running);
        engine.stop();
    }
}
