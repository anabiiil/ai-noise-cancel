//! Processor: mode switching with crossfades, the `[NoiseSuppressor,
//! DistanceGate]` pipeline (or `[enhancer, DistanceGate]` with AI cleanup)
//! and the live meter.

use serde::{Deserialize, Serialize};

use crate::ai_path::AiPath;
use crate::{
    estimate_distance_cm, open_threshold_db, BlockContext, Calibration, Detector, DistanceGate,
    Enhancer, EnhancerState, GateParams, NoiseSuppressor, Stage,
};

/// Mode crossfade length: 10 ms at 48 kHz.
const FADE: usize = 480;
const DEFAULT_NOISE_STRENGTH: f32 = 0.4;
/// Detector sub-block (1 ms); the pipeline runs in pieces aligned to it.
const SUB_BLOCK: usize = 48;
/// Detector levels (1 ms each) that `speech_present` holds after the raw
/// level drops below the gate's close threshold.
const SPEECH_HOLD_MS: u32 = 100;
/// Detector levels (1 ms each) per noise-floor slot.
const FLOOR_SLOT_MS: u32 = 100;
/// Slots in the noise-floor window: 15 x 100 ms = 1.5 s.
const FLOOR_SLOTS: usize = 15;
/// Raw level above the tracked noise floor needed to count as speech.
const SPEECH_OVER_FLOOR_DB: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Off,
    Normal,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MeterSnapshot {
    pub level_db: f32,
    pub threshold_db: f32,
    pub gate_open: bool,
    pub distance_cm: Option<f32>,
}

/// Runs the pipeline and switches modes without clicks.
///
/// Entering `Normal` from a silent processed path resets the stages and runs
/// them for their latency (warm-up) while the output stays the raw input,
/// then crossfades raw to processed over [`FADE`] samples. Leaving `Normal`
/// crossfades back at once. A request that arrives mid-fade reverses the
/// ramp from where it is, so the output never jumps and always settles on
/// the last request. Once the fade to `Off` is complete, `process` leaves
/// the block untouched.
///
/// A second [`Detector`] on the raw, undelayed input drives
/// `BlockContext::speech_present`, so the denoiser stops learning noise as
/// soon as speech reaches it rather than when the (480-sample later) gate
/// opens. The gate keeps its own detector on the denoised signal. Work is
/// split into pieces that end on 1 ms detector boundaries, so the output
/// does not depend on the callback block size.
///
/// With an [`Enhancer`] attached and AI cleanup on, the enhancer's output
/// replaces the denoiser's in front of the gate (see [`AiPath`] for the
/// timing, fallback and auto-disable). The denoiser keeps running, so its
/// noise profile stays learned and it can fill in at once; switching AI on
/// or off while Normal runs crossfades between the two paths (30 ms).
pub struct Processor {
    denoise: NoiseSuppressor,
    gate: DistanceGate,
    ctx: BlockContext,
    gate_params: GateParams,
    noise_strength: f32,
    cal: Option<Calibration>,
    speech_detector: Detector,
    /// Noise floor of the raw detector levels; kept across mode changes.
    floor: FloorTracker,
    /// Detector levels left in the speech hold.
    speech_hold: u32,
    /// Samples into the current detector sub-block.
    sub_phase: usize,
    /// Copy of the raw input while a warm-up or crossfade is running.
    raw: Vec<f32>,
    target: Mode,
    /// Warm-up samples left before the fade-in starts.
    warmup: usize,
    /// Processed-path weight in samples, `0..=FADE`.
    fade: usize,
    ai: Option<AiPath>,
}

impl Processor {
    /// Allocates every buffer; `process` never allocates afterwards.
    /// `max_block` is kept only for API compatibility: blocks of any length
    /// are accepted, and work is done in pieces of at most 1 ms, so no
    /// buffer depends on it.
    pub fn new(_max_block: usize) -> Self {
        let gate_params = GateParams::default();
        Self {
            denoise: NoiseSuppressor::new(DEFAULT_NOISE_STRENGTH),
            gate: DistanceGate::new(gate_params),
            ctx: idle_ctx(),
            gate_params,
            noise_strength: DEFAULT_NOISE_STRENGTH,
            cal: None,
            speech_detector: Detector::new(),
            floor: FloorTracker::new(),
            speech_hold: 0,
            sub_phase: 0,
            raw: vec![0.0; SUB_BLOCK],
            target: Mode::Off,
            warmup: 0,
            fade: 0,
            ai: None,
        }
    }

    /// Attaches the AI enhancer (allocates; call before processing).
    /// `None` removes it. The AI setting starts off.
    pub fn set_enhancer(&mut self, enhancer: Option<Box<dyn Enhancer>>) {
        self.ai = enhancer.map(|e| {
            let mut ai = AiPath::new(e, self.denoise.latency_samples());
            ai.set_atten_lim_db(atten_lim_db(self.noise_strength));
            ai
        });
    }

    /// The AI cleanup setting. Applies in Normal once the enhancer is
    /// ready; until then, and without an enhancer, the classic path runs.
    /// The first `true` starts loading the model.
    pub fn set_ai(&mut self, on: bool) {
        if let Some(ai) = &mut self.ai {
            ai.set_want(on);
        }
    }

    /// Length of the recent audio callbacks in samples, for the AI queue
    /// margin. Takes effect the next time the AI path starts.
    pub fn set_block_hint(&mut self, samples: usize) {
        if let Some(ai) = &mut self.ai {
            ai.set_block_hint(samples);
        }
    }

    /// `None` without an enhancer.
    pub fn ai_state(&self) -> Option<EnhancerState> {
        self.ai.as_ref().map(|a| a.state())
    }

    /// The output follows the AI path only: Normal has settled and AI is
    /// fully faded in. False in Off.
    pub fn ai_active(&self) -> bool {
        self.target == Mode::Normal
            && self.warmup == 0
            && self.fade == FADE
            && self.ai.as_ref().is_some_and(|a| a.settled_on())
    }

    /// Latched after repeated worker misses; AI stays off until cleared.
    pub fn ai_auto_disabled(&self) -> bool {
        self.ai.as_ref().is_some_and(|a| a.auto_disabled())
    }

    pub fn clear_ai_auto_disable(&mut self) {
        if let Some(ai) = &mut self.ai {
            ai.clear_auto_disable();
        }
    }

    /// Worker misses since the enhancer was attached.
    pub fn ai_misses(&self) -> u64 {
        self.ai.as_ref().map_or(0, |a| a.misses())
    }

    /// Requests a mode. `Normal` is ignored without a calibration.
    pub fn set_mode(&mut self, m: Mode) {
        if m == self.target || (m == Mode::Normal && self.cal.is_none()) {
            return;
        }
        self.target = m;
        match m {
            // The learned noise profile and the tracked floor are kept: the
            // room is usually the same, so suppression starts at once.
            Mode::Normal if self.fade == 0 => {
                self.denoise.restart();
                self.gate.reset();
                self.speech_detector.reset();
                self.speech_hold = 0;
                self.sub_phase = 0;
                self.ctx = idle_ctx();
                let ai_on = self.ai.as_mut().is_some_and(|ai| ai.enter_normal());
                let path = match &self.ai {
                    Some(ai) if ai_on => ai.total_latency(),
                    _ => self.denoise.latency_samples(),
                };
                self.warmup = path + self.gate.latency_samples();
            }
            Mode::Normal => {}
            Mode::Off => self.warmup = 0,
        }
    }

    /// The last accepted request.
    pub fn mode(&self) -> Mode {
        self.target
    }

    /// Sets the gate threshold from `cal`. `None` also forces `Off`.
    pub fn set_calibration(&mut self, cal: Option<Calibration>, max_distance_cm: f32) {
        self.cal = cal;
        match cal {
            Some(c) => {
                self.gate_params.open_threshold_db = open_threshold_db(&c, max_distance_cm);
                self.gate.set_params(self.gate_params);
            }
            None => self.set_mode(Mode::Off),
        }
    }

    /// Closed-gate attenuation in dB; `None` is a full mute.
    pub fn set_gate_range(&mut self, range_db: Option<f32>) {
        self.gate_params.range_db = range_db;
        self.gate.set_params(self.gate_params);
    }

    /// Classic path: the denoiser's strength. AI path: the attenuation
    /// limit, `6 + 54 s` dB below 1 and unlimited at 1.
    pub fn set_noise_strength(&mut self, s: f32) {
        self.noise_strength = s;
        self.denoise.set_strength(s);
        if let Some(ai) = &mut self.ai {
            ai.set_atten_lim_db(atten_lim_db(s));
        }
    }

    /// Processes in place.
    pub fn process(&mut self, block: &mut [f32]) {
        let mut pos = 0;
        while pos < block.len() {
            if self.target == Mode::Off && self.fade == 0 {
                return;
            }
            let n = (block.len() - pos).min(SUB_BLOCK - self.sub_phase);
            self.process_piece(&mut block[pos..pos + n]);
            self.sub_phase = (self.sub_phase + n) % SUB_BLOCK;
            pos += n;
        }
    }

    /// Updates `speech_present` from the raw piece; a level is emitted when
    /// the piece completes a sub-block. Speech needs the gate's close
    /// threshold and 10 dB over the tracked noise floor, so a steady noise
    /// near the threshold is still learned by the denoiser.
    fn detect_speech(&mut self, raw: &[f32]) {
        let close_db = self.gate_params.open_threshold_db - self.gate_params.hysteresis_db;
        let mut level = None;
        self.speech_detector.push(raw, &mut |l| level = Some(l));
        if let Some(l) = level {
            self.floor.push(l);
            let over_floor = self
                .floor
                .floor_db()
                .is_none_or(|f| l >= f + SPEECH_OVER_FLOOR_DB);
            let speech = l >= close_db && over_floor;
            if speech {
                self.speech_hold = SPEECH_HOLD_MS;
            } else {
                self.speech_hold = self.speech_hold.saturating_sub(1);
            }
            self.ctx.speech_present = speech || self.speech_hold > 0;
        }
    }

    /// Runs the pipeline and the mode mix over at most one sub-block.
    fn process_piece(&mut self, block: &mut [f32]) {
        // A non-finite sample would poison the denoiser's spectra for good.
        for s in block.iter_mut() {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        let off = self.target == Mode::Off;
        self.detect_speech(block);
        let ai_running = match &mut self.ai {
            Some(ai) => {
                ai.update();
                ai.running()
            }
            None => false,
        };
        let settled_normal = !off && self.warmup == 0 && self.fade == FADE;
        let raw = &mut self.raw[..block.len()];
        if !settled_normal || ai_running {
            raw.copy_from_slice(block);
        }

        self.denoise.process(block, &mut self.ctx);
        if ai_running {
            if let Some(ai) = &mut self.ai {
                // Misses are not counted while the output is still raw.
                ai.process(raw, block, !off && self.warmup == 0);
            }
        }
        self.gate.process(block, &mut self.ctx);
        if settled_normal {
            return;
        }

        let step = 1.0 / FADE as f32;
        for (out, &dry) in block.iter_mut().zip(raw.iter()) {
            if off {
                self.fade = self.fade.saturating_sub(1);
            } else if self.warmup > 0 {
                self.warmup -= 1;
            } else {
                self.fade = (self.fade + 1).min(FADE);
            }
            *out = match self.fade {
                0 => dry,
                FADE => *out,
                f => dry + (*out - dry) * (f as f32 * step),
            };
        }
    }

    pub fn meter(&self) -> MeterSnapshot {
        let level_db = self.ctx.level_db;
        MeterSnapshot {
            level_db,
            threshold_db: self.gate_params.open_threshold_db,
            gate_open: self.ctx.gate_open,
            distance_cm: self.cal.and_then(|c| estimate_distance_cm(&c, level_db)),
        }
    }

    /// Pipeline latency once `Normal` has settled; 0 otherwise. While AI
    /// fades in or out it is the latency of the path being faded to.
    pub fn latency_samples(&self) -> usize {
        if self.target == Mode::Normal && self.warmup == 0 && self.fade == FADE {
            self.normal_latency_samples()
        } else {
            0
        }
    }

    /// The latency Normal has, or settles at, with the current AI state.
    pub fn normal_latency_samples(&self) -> usize {
        let path = match &self.ai {
            Some(ai) if ai.on() => ai.total_latency(),
            _ => self.denoise.latency_samples(),
        };
        path + self.gate.latency_samples()
    }
}

/// DeepFilterNet attenuation limit for noise strength `s` (0..=1): 6 to
/// 60 dB, and 100 (no limit) at 1.
pub fn atten_lim_db(s: f32) -> f32 {
    let s = if s.is_finite() {
        s.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if s >= 1.0 {
        100.0
    } else {
        6.0 + 54.0 * s
    }
}

/// Noise floor of the raw detector levels by minimum statistics: the
/// minimum of each 100 ms slot is kept for the last 15 slots (1.5 s), and
/// the floor is the lowest of those and of the running slot. It follows a
/// drop at once and a rise once the quieter slots have aged out (at most
/// 1.5 s). Allocation-free.
struct FloorTracker {
    slots: [f32; FLOOR_SLOTS],
    pos: usize,
    filled: usize,
    current: f32,
    count: u32,
}

impl FloorTracker {
    fn new() -> Self {
        Self {
            slots: [f32::INFINITY; FLOOR_SLOTS],
            pos: 0,
            filled: 0,
            current: f32::INFINITY,
            count: 0,
        }
    }

    fn push(&mut self, level_db: f32) {
        self.current = self.current.min(level_db);
        self.count += 1;
        if self.count == FLOOR_SLOT_MS {
            self.slots[self.pos] = self.current;
            self.pos = (self.pos + 1) % FLOOR_SLOTS;
            self.filled = (self.filled + 1).min(FLOOR_SLOTS);
            self.current = f32::INFINITY;
            self.count = 0;
        }
    }

    /// `None` until the first 100 ms slot is complete.
    fn floor_db(&self) -> Option<f32> {
        if self.filled == 0 {
            return None;
        }
        let min = self.slots[..self.filled]
            .iter()
            .fold(self.current, |a, &b| a.min(b));
        Some(min)
    }
}

fn idle_ctx() -> BlockContext {
    BlockContext {
        gate_open: false,
        level_db: -120.0,
        speech_present: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db_to_lin, lin_to_db, measure_noise_floor_db, rms};

    const MAX_BLOCK: usize = 512;

    /// Calibration far below any test signal, so the gate is always open.
    fn low_cal() -> Calibration {
        Calibration {
            level_db: -60.0,
            distance_cm: 15.0,
            noise_floor_db: -100.0,
        }
    }

    fn calibrated() -> Processor {
        let mut p = Processor::new(MAX_BLOCK);
        p.set_calibration(Some(low_cal()), 30.0);
        p
    }

    /// Deterministic white noise in [-1, 1).
    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
            })
            .collect()
    }

    /// 440 Hz sine with a peak of -6 dBFS.
    fn sine(n: usize) -> Vec<f32> {
        let amp = db_to_lin(-6.0);
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect()
    }

    fn max_step(x: &[f32]) -> f32 {
        x.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max)
    }

    /// Runs `input` through `p` in `block`-sample blocks, calling
    /// `before(p, i)` ahead of block `i`.
    fn run(
        p: &mut Processor,
        input: &[f32],
        block: usize,
        mut before: impl FnMut(&mut Processor, usize),
    ) -> Vec<f32> {
        let mut out = input.to_vec();
        for (i, chunk) in out.chunks_mut(block).enumerate() {
            before(p, i);
            p.process(chunk);
        }
        out
    }

    #[test]
    fn off_mode_is_bit_exact() {
        let mut input = noise(48_000, 0x9e37_79b9_7f4a_7c15);
        input[100] = -0.0;
        input[200] = f32::MIN_POSITIVE / 2.0;
        let mut p = calibrated();
        let out = run(&mut p, &input, 333, |_, _| {});
        assert_eq!(p.mode(), Mode::Off);
        assert!(out
            .iter()
            .zip(&input)
            .all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn normal_requires_calibration() {
        let mut p = Processor::new(MAX_BLOCK);
        p.set_mode(Mode::Normal);
        assert_eq!(p.mode(), Mode::Off);
        let input = noise(4_800, 3);
        let out = run(&mut p, &input, 480, |_, _| {});
        assert_eq!(out, input);
        assert_eq!(p.latency_samples(), 0);
    }

    #[test]
    fn crossfade_has_no_click() {
        let input = sine(48_000);
        let mut p = calibrated();
        // Off 100 ms, Normal 300 ms, Off 600 ms; 128-sample blocks.
        let out = run(&mut p, &input, 128, |p, i| match i * 128 {
            4_800..=4_927 => p.set_mode(Mode::Normal),
            19_200..=19_327 => p.set_mode(Mode::Off),
            _ => {}
        });
        // Normal really ran: the output differed from the input.
        assert!(out.iter().zip(&input).any(|(a, b)| (a - b).abs() > 0.1));
        let (step_in, step_out) = (max_step(&input), max_step(&out));
        assert!(
            step_out <= 1.5 * step_in,
            "max step {step_out} vs input {step_in}"
        );
        // Back to bit-exact bypass once the fade-out has finished.
        assert_eq!(out[19_328 + 480..], input[19_328 + 480..]);
    }

    #[test]
    fn rapid_mode_toggles_settle_to_last_request() {
        // From settled Off and from settled Normal: 50 requests 1 ms apart,
        // alternating and ending on Off, then 30 ms more.
        for settle_normal in [false, true] {
            let mut p = calibrated();
            let input = sine(48_000);
            let start = if settle_normal {
                p.set_mode(Mode::Normal);
                ms(50)
            } else {
                ms(10)
            };
            let mut out = input[..start].to_vec();
            for chunk in out.chunks_mut(48) {
                p.process(chunk);
            }
            for i in 0..50 {
                p.set_mode(if i % 2 == 0 { Mode::Normal } else { Mode::Off });
                let a = start + ms(i);
                let mut block = input[a..a + ms(1)].to_vec();
                p.process(&mut block);
                out.extend(block);
            }
            assert_eq!(p.mode(), Mode::Off);
            let end = start + ms(50);
            let mut rest = input[end..end + ms(30)].to_vec();
            for chunk in rest.chunks_mut(48) {
                p.process(chunk);
            }
            out.extend(&rest);
            let settled = end + ms(20);
            assert_eq!(out[settled..], input[settled..end + ms(30)]);
            assert_eq!(p.latency_samples(), 0);
            let (step_in, step_out) = (max_step(&input), max_step(&out));
            assert!(
                step_out <= 1.5 * step_in,
                "settle_normal {settle_normal}: max step {step_out} vs input {step_in}"
            );
        }
    }

    fn ms(m: usize) -> usize {
        m * 48
    }

    #[test]
    fn latency_follows_settled_mode() {
        let mut p = calibrated();
        assert_eq!(p.latency_samples(), 0);
        p.set_mode(Mode::Normal);
        run(&mut p, &sine(ms(30)), 64, |_, _| {});
        assert_eq!(p.latency_samples(), 480);
        p.set_mode(Mode::Off);
        run(&mut p, &sine(ms(30)), 64, |_, _| {});
        assert_eq!(p.latency_samples(), 0);
    }

    #[test]
    fn removing_calibration_forces_off() {
        let mut p = calibrated();
        p.set_mode(Mode::Normal);
        run(&mut p, &sine(ms(30)), 64, |_, _| {});
        p.set_calibration(None, 30.0);
        assert_eq!(p.mode(), Mode::Off);
        let input = sine(ms(30));
        let out = run(&mut p, &input, 64, |_, _| {});
        assert_eq!(out[ms(10)..], input[ms(10)..]);
    }

    #[test]
    fn oversized_block_is_processed_in_pieces() {
        let mut p = calibrated();
        p.set_mode(Mode::Normal);
        let input = sine(ms(100));
        let out = run(&mut p, &input, 3 * MAX_BLOCK + 17, |_, _| {});
        assert_eq!(p.latency_samples(), 480);
        assert!(out.iter().all(|x| x.is_finite()));
        assert!(out.iter().zip(&input).any(|(a, b)| (a - b).abs() > 0.1));
    }

    #[test]
    fn meter_reports_level_threshold_and_distance() {
        let mut p = calibrated();
        let m = p.meter();
        assert_eq!(m.level_db, -120.0);
        assert!((m.threshold_db - (-60.0 - 20.0 * 2.0_f32.log10())).abs() < 1e-4);
        p.set_mode(Mode::Normal);
        run(&mut p, &sine(ms(100)), 128, |_, _| {});
        let m = p.meter();
        assert!(m.gate_open);
        // RMS of a -6 dBFS-peak sine is about -9 dBFS.
        assert!((m.level_db + 9.0).abs() < 2.0, "level {}", m.level_db);
        let d = m.distance_cm.expect("distance");
        let want = 15.0 * 10.0_f32.powf((-60.0 - m.level_db) / 20.0);
        assert!((d - want).abs() < 1e-3, "distance {d} want {want}");
        // Off keeps the last values.
        p.set_mode(Mode::Off);
        run(&mut p, &sine(ms(30)), 128, |_, _| {});
        let before = p.meter();
        run(&mut p, &vec![0.0; ms(30)], 128, |_, _| {});
        assert_eq!(p.meter().level_db, before.level_db);
    }

    #[test]
    fn output_independent_of_block_size() {
        // Bursts of noise over a quiet bed, through the fade-in and beyond.
        let bed = noise(ms(1_000), 5);
        let input: Vec<f32> = bed
            .iter()
            .enumerate()
            .map(|(i, x)| x * if (i / ms(150)) % 2 == 1 { 0.3 } else { 0.001 })
            .collect();
        let outs: Vec<Vec<f32>> = [48, 441, 512]
            .iter()
            .map(|&b| {
                let mut p = calibrated();
                p.set_calibration(
                    Some(Calibration {
                        level_db: -20.0,
                        ..low_cal()
                    }),
                    30.0,
                );
                p.set_mode(Mode::Normal);
                run(&mut p, &input, b, |_, _| {})
            })
            .collect();
        for o in &outs[1..] {
            let d = o
                .iter()
                .zip(&outs[0])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(d <= 1e-4, "max diff {d}");
        }
        // Sanity: the gate opened and closed.
        assert!(outs[0].iter().any(|x| x.abs() > 0.1));
        assert!(outs[0][ms(100)..ms(140)].iter().all(|x| *x == 0.0));
    }

    #[test]
    fn speech_present_holds_about_100_ms() {
        let mut p = calibrated();
        p.set_calibration(
            Some(Calibration {
                level_db: -20.0,
                ..low_cal()
            }),
            30.0,
        );
        p.set_mode(Mode::Normal);
        // A quiet bed first, so the tracked floor is the room's.
        run(&mut p, &band_level_noise(ms(200), -80.0, 8), 48, |_, _| {});
        let burst: Vec<f32> = noise(ms(200), 9).iter().map(|x| x * 0.5).collect();
        run(&mut p, &burst, 48, |_, _| {});
        assert!(p.ctx.speech_present);
        // Silence after the burst: one reading per millisecond.
        let mut present = Vec::new();
        run(&mut p, &vec![0.0; ms(150)], 48, |p, _| {
            present.push(p.ctx.speech_present)
        });
        let last = present.iter().rposition(|&x| x).expect("held");
        // The 5 ms detector window plus the 100 ms hold.
        assert!((100..=110).contains(&last), "held for {last} ms");
    }

    /// White noise whose speech-band detector level (median) is `db`.
    fn band_level_noise(n: usize, db: f32, seed: u64) -> Vec<f32> {
        let x = noise(n, seed);
        let g = db_to_lin(db - measure_noise_floor_db(&x));
        x.iter().map(|s| s * g).collect()
    }

    /// Steady fan-like noise at a speech-band level of `noise_db`, 3 s
    /// alone, then four near-speech bursts (speech-band level of the
    /// calibration, -30 dBFS at 15 cm), then 3 s of noise alone. Returns
    /// the gate-open fraction from 1 s after the last burst and the noise
    /// suppression (input minus output RMS) over the same tail.
    fn noise_probe(noise_db: f32, max_cm: f32, block: usize) -> (f32, f32) {
        let cal = Calibration {
            level_db: -30.0,
            distance_cm: 15.0,
            noise_floor_db: noise_db,
        };
        let mut p = Processor::new(MAX_BLOCK);
        p.set_calibration(Some(cal), max_cm);
        p.set_mode(Mode::Normal);
        let (lead, period, bursts) = (ms(3_000), ms(500), 4);
        let speech_end = lead + bursts * period;
        let n = speech_end + ms(3_000);
        let mut input = band_level_noise(n, noise_db, 0x5eed);
        let voice = band_level_noise(n, -30.0, 0xbeef);
        for b in 0..bursts {
            let t = lead + b * period;
            for i in t..t + ms(200) {
                input[i] += voice[i];
            }
        }
        let mut out = input.clone();
        let mut open = Vec::new();
        for chunk in out.chunks_mut(block) {
            p.process(chunk);
            open.push((p.meter().gate_open, chunk.len()));
        }
        // The near voice gets through: gate open through every burst (as
        // the delayed signal reaches it) and every 5 ms window of the
        // burst within BURST_TOLERANCE_DB of the latency-aligned input.
        let mut ends = Vec::with_capacity(open.len());
        let mut end = 0;
        for &(o, len) in &open {
            end += len;
            ends.push((end, o));
        }
        let win = ms(5);
        for b in 0..bursts {
            let t = lead + b * period;
            let closed = ends
                .iter()
                .filter(|(e, _)| (t + LAT + ms(6)..=t + LAT + ms(200)).contains(e))
                .any(|(_, o)| !o);
            assert!(
                !closed,
                "noise {noise_db} max {max_cm} block {block}: gate closed in burst {b}"
            );
            let mut a = t + win;
            while a + win <= t + ms(200) {
                let d_in = lin_to_db(rms(&input[a..a + win]));
                let d_out = lin_to_db(rms(&out[a + LAT..a + LAT + win]));
                assert!(
                    d_out - d_in >= -BURST_TOLERANCE_DB,
                    "noise {noise_db} max {max_cm} block {block}: burst {b} at +{} ms: {:.2} dB",
                    (a - t) / 48,
                    d_out - d_in
                );
                a += ms(1);
            }
        }

        let tail = speech_end + ms(1_000);
        let mut pos = 0;
        let (mut open_n, mut total) = (0, 0);
        for (o, len) in open {
            if pos >= tail {
                total += len;
                if o {
                    open_n += len;
                }
            }
            pos += len;
        }
        let d_in = lin_to_db(rms(&input[tail..n - LAT]));
        let d_out = lin_to_db(rms(&out[tail + LAT..]));
        (open_n as f32 / total as f32, d_in - d_out)
    }

    const LAT: usize = 480;
    /// Same per-window criterion as the acceptance tests (output >= input
    /// - 1 dB); here the input also carries the noise the denoiser removes.
    const BURST_TOLERANCE_DB: f32 = 1.0;

    #[test]
    fn steady_noise_just_under_close_threshold_is_learned_and_gated() {
        // Open at -36.0 dB, close at -40.0 dB; the noise sits just under.
        let close = open_threshold_db(
            &Calibration {
                level_db: -30.0,
                distance_cm: 15.0,
                noise_floor_db: -60.0,
            },
            30.0,
        ) - GateParams::default().hysteresis_db;
        // Measured as the median detector level, the lock-out shows up to
        // about 0.8 dB under the close threshold; check both sides of it.
        for under in [0.5, 1.0] {
            for block in [48, 512] {
                let (open, suppressed) = noise_probe(close - under, 30.0, block);
                assert!(
                    open == 0.0,
                    "{under} dB under, block {block}: gate open {open:.2} of the tail"
                );
                assert!(
                    suppressed >= 6.0,
                    "{under} dB under, block {block}: suppressed {suppressed:.1} dB"
                );
            }
        }
    }

    #[test]
    fn reviewer_fan_noise_probes_are_suppressed() {
        for (noise_db, max_cm, block) in [
            (-54.6, 150.0, 48),
            (-46.6, 60.0, 48),
            (-40.6, 30.0, 48),
            (-54.6, 150.0, 512),
            (-46.6, 60.0, 512),
            (-40.6, 30.0, 512),
        ] {
            let (open, suppressed) = noise_probe(noise_db, max_cm, block);
            assert!(
                open < 0.05,
                "noise {noise_db} max {max_cm}: gate open {open:.2} of the tail"
            );
            assert!(
                suppressed >= 6.0,
                "noise {noise_db} max {max_cm}: suppressed {suppressed:.1} dB"
            );
        }
    }

    #[test]
    fn noise_profile_survives_off_normal_toggle() {
        let mut p = calibrated();
        p.set_mode(Mode::Normal);
        run(
            &mut p,
            &band_level_noise(ms(2_000), -70.0, 4),
            48,
            |_, _| {},
        );
        p.set_mode(Mode::Off);
        run(&mut p, &vec![0.0; ms(30)], 48, |_, _| {});
        let learned = p.denoise.noise_profile_energy();
        assert!(learned > 0.0);
        p.set_mode(Mode::Normal);
        assert_eq!(p.denoise.noise_profile_energy(), learned);
        assert!(p.floor.floor_db().is_some(), "tracked floor kept");
    }

    #[test]
    fn non_finite_input_does_not_latch_the_pipeline() {
        let clean = {
            let mut p = calibrated();
            p.set_mode(Mode::Normal);
            run(&mut p, &sine(ms(400)), 48, |_, _| {})
        };
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut p = calibrated();
            p.set_mode(Mode::Normal);
            let mut input = sine(ms(400));
            input[ms(200)] = bad;
            let mut open_after = Vec::new();
            let out = run(&mut p, &input, 48, |p, i| {
                open_after.push((i, p.meter().gate_open))
            });
            assert!(
                out.iter().all(|x| x.is_finite()),
                "{bad}: non-finite output"
            );
            // The gate is open again within 10 ms of the bad sample and
            // the signal comes through.
            assert!(
                open_after
                    .iter()
                    .filter(|(i, _)| *i >= 211)
                    .all(|(_, o)| *o),
                "{bad}: gate did not recover"
            );
            let (got, want) = (
                lin_to_db(rms(&out[ms(300)..])),
                lin_to_db(rms(&clean[ms(300)..])),
            );
            assert!(
                (got - want).abs() < 1.0,
                "{bad}: output {got} dB vs {want} dB"
            );
        }
    }

    // -----------------------------------------------------------------
    // AI path, with a fake enhancer the test drives by hand.

    mod ai {
        use super::*;
        use crate::ai_path::{LONG_MISS, MISS_FADE};
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};

        const HOP: usize = 480;
        const MODEL_LATENCY: usize = 1440;

        struct FakeState {
            raw: VecDeque<f32>,
            enh: VecDeque<f32>,
            /// Pre-filled with `MODEL_LATENCY` zeros: an identity model.
            line: VecDeque<f32>,
            stalled: bool,
            state: EnhancerState,
            requested: bool,
            atten_db: f32,
            /// Enhanced samples still to replace with this value (NaN, Inf
            /// or a denormal), starting with the next one produced.
            poison: (usize, f32),
        }

        /// Identity "model" with a fixed latency. Hops are only processed
        /// when the test calls [`Fake::tick`], like a worker thread that
        /// runs between audio callbacks.
        #[derive(Clone)]
        struct Fake(Arc<Mutex<FakeState>>);

        impl Fake {
            fn new(state: EnhancerState) -> Self {
                Self(Arc::new(Mutex::new(FakeState {
                    raw: VecDeque::new(),
                    enh: VecDeque::new(),
                    line: std::iter::repeat_n(0.0, MODEL_LATENCY).collect(),
                    stalled: false,
                    state,
                    requested: false,
                    atten_db: 0.0,
                    poison: (0, 0.0),
                })))
            }

            fn tick(&self) {
                let mut s = self.0.lock().unwrap();
                if s.stalled || s.state != EnhancerState::Ready {
                    return;
                }
                while s.raw.len() >= HOP {
                    for _ in 0..HOP {
                        let x = s.raw.pop_front().unwrap();
                        s.line.push_back(x);
                        let mut y = s.line.pop_front().unwrap();
                        if s.poison.0 > 0 {
                            s.poison.0 -= 1;
                            y = s.poison.1;
                        }
                        s.enh.push_back(y);
                    }
                }
            }

            fn stall(&self, on: bool) {
                self.0.lock().unwrap().stalled = on;
            }

            fn set_state(&self, st: EnhancerState) {
                self.0.lock().unwrap().state = st;
            }
        }

        impl Enhancer for Fake {
            fn hop(&self) -> usize {
                HOP
            }
            fn latency_samples(&self) -> usize {
                MODEL_LATENCY
            }
            fn request(&mut self) {
                self.0.lock().unwrap().requested = true;
            }
            fn state(&self) -> EnhancerState {
                self.0.lock().unwrap().state
            }
            fn set_atten_lim_db(&mut self, db: f32) {
                self.0.lock().unwrap().atten_db = db;
            }
            fn push(&mut self, raw: &[f32]) -> usize {
                self.0.lock().unwrap().raw.extend(raw);
                raw.len()
            }
            fn available(&self) -> usize {
                self.0.lock().unwrap().enh.len()
            }
            fn pop(&mut self, out: &mut [f32]) -> usize {
                let mut s = self.0.lock().unwrap();
                let n = out.len().min(s.enh.len());
                for o in &mut out[..n] {
                    *o = s.enh.pop_front().unwrap();
                }
                n
            }
            fn skip(&mut self, n: usize) -> usize {
                let mut s = self.0.lock().unwrap();
                let n = n.min(s.enh.len());
                s.enh.drain(..n);
                n
            }
        }

        /// At noise strength 0 the classic path is the input delayed by
        /// 480 samples, so with the identity fake both paths carry the
        /// same audio and any misalignment shows.
        fn ai_processor(block: usize) -> (Processor, Fake) {
            let fake = Fake::new(EnhancerState::Ready);
            let mut p = calibrated();
            p.set_enhancer(Some(Box::new(fake.clone())));
            p.set_noise_strength(0.0);
            p.set_block_hint(block);
            (p, fake)
        }

        /// No 5 ms window more than 3 dB under the -9 dB sine.
        fn assert_no_dropout(out: &[f32], what: &str) {
            for (i, db) in window_db(out).iter().enumerate() {
                assert!(*db > -12.0, "{what}: window {i} at {db:.1} dB");
            }
        }

        /// `out` is `input` delayed by `lat` over `range` (input indices).
        fn assert_delayed_copy(
            out: &[f32],
            input: &[f32],
            lat: usize,
            range: std::ops::Range<usize>,
            what: &str,
        ) {
            for i in range {
                let d = (out[i + lat] - input[i]).abs();
                assert!(d < 1e-4, "{what}: at {i} differs by {d}");
            }
        }

        /// Like `run`, ticking the fake after every block.
        fn run_ai(
            p: &mut Processor,
            fake: &Fake,
            input: &[f32],
            block: usize,
            mut before: impl FnMut(&mut Processor, &Fake, usize),
        ) -> Vec<f32> {
            let mut out = input.to_vec();
            for (i, chunk) in out.chunks_mut(block).enumerate() {
                before(p, fake, i * block);
                p.process(chunk);
                fake.tick();
            }
            out
        }

        /// Margin plus model latency for callbacks of `block` samples.
        fn ai_latency(block: usize) -> usize {
            block + MISS_FADE + 2 * HOP - 1 + MODEL_LATENCY
        }

        #[test]
        fn atten_limit_follows_noise_strength() {
            assert_eq!(atten_lim_db(0.0), 6.0);
            assert!((atten_lim_db(0.5) - 33.0).abs() < 1e-4);
            assert_eq!(atten_lim_db(1.0), 100.0);
            assert_eq!(atten_lim_db(f32::NAN), 6.0);
            let (mut p, fake) = ai_processor(128);
            p.set_noise_strength(0.25);
            assert!((fake.0.lock().unwrap().atten_db - 19.5).abs() < 1e-4);
        }

        #[test]
        fn first_ai_request_asks_for_the_model() {
            let fake = Fake::new(EnhancerState::Idle);
            let mut p = calibrated();
            p.set_enhancer(Some(Box::new(fake.clone())));
            assert!(!fake.0.lock().unwrap().requested);
            p.set_ai(true);
            assert!(fake.0.lock().unwrap().requested);
        }

        #[test]
        fn reported_latency_matches_an_impulse_through_the_chain() {
            for block in [48, 128, 480, 512] {
                let (mut p, fake) = ai_processor(block);
                p.set_ai(true);
                p.set_mode(Mode::Normal);
                // A noise bed keeps the gate open; one impulse on top.
                let mut input: Vec<f32> = noise(ms(600), 11).iter().map(|x| x * 0.05).collect();
                let at = ms(400) + 7;
                input[at] = 0.9;
                let out = run_ai(&mut p, &fake, &input, block, |_, _, _| {});
                assert!(p.ai_active(), "block {block}: AI not active");
                assert_eq!(p.ai_misses(), 0, "block {block}");
                let lat = p.latency_samples();
                assert_eq!(lat, ai_latency(block), "block {block}");
                let peak = out
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                    .unwrap()
                    .0;
                assert_eq!(peak - at, lat, "block {block}");
                // Identity model, open gate: the output is the input,
                // delayed by the reported latency, sample for sample.
                for i in ms(300)..ms(600) - lat {
                    assert_eq!(out[i + lat], input[i], "block {block} at {i}");
                }
            }
        }

        #[test]
        fn reported_latency_stays_true_when_the_callback_size_changes() {
            // The margin is fixed while the path runs; a new callback size
            // applies only from the next start, and the report follows the
            // margin in use, not the hint.
            for (first, later) in [(128, 512), (128, 48), (512, 128)] {
                let (mut p, fake) = ai_processor(first);
                p.set_ai(true);
                p.set_mode(Mode::Normal);
                let mut input: Vec<f32> = noise(ms(700), 12).iter().map(|x| x * 0.05).collect();
                let at = ms(500) + 3;
                input[at] = 0.9;
                let out = run_ai(&mut p, &fake, &input, 128, |p, _, pos| {
                    if pos >= ms(300) {
                        p.set_block_hint(later);
                    }
                });
                assert!(p.ai_active());
                let lat = p.latency_samples();
                assert_eq!(lat, ai_latency(first), "{first} -> {later}");
                let peak = out
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                    .unwrap()
                    .0;
                assert_eq!(peak - at, lat, "{first} -> {later}");
                // Off and back on: the new size is used and reported.
                p.set_ai(false);
                run_ai(&mut p, &fake, &input[..ms(100)], 128, |_, _, _| {});
                assert_eq!(p.latency_samples(), 480);
                p.set_ai(true);
                let out = run_ai(&mut p, &fake, &input, 128, |p, _, pos| {
                    if pos == 128 {
                        // Warming up: already the latency it will settle at.
                        assert_eq!(p.normal_latency_samples(), ai_latency(later));
                    }
                });
                assert!(p.ai_active());
                assert_eq!(p.latency_samples(), ai_latency(later));
                let peak = out
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                    .unwrap()
                    .0;
                assert_eq!(
                    peak - at,
                    ai_latency(later),
                    "{first} -> {later}, restarted"
                );
            }
        }

        #[test]
        fn ai_toggle_while_normal_runs_has_no_discontinuity() {
            for block in [48, 128, 512] {
                let (mut p, fake) = ai_processor(block);
                p.set_mode(Mode::Normal);
                let input = sine(ms(1_000));
                let out = run_ai(&mut p, &fake, &input, block, |p, _, at| {
                    if at >= ms(200) && at < ms(600) {
                        p.set_ai(true);
                    } else {
                        p.set_ai(false);
                    }
                });
                let (si, so) = (max_step(&input), max_step(&out));
                assert!(so <= 1.5 * si, "block {block}: step {so} vs {si}");
                // Back on the classic path at its own latency.
                assert!(!p.ai_active());
                assert_eq!(p.latency_samples(), 480);
                assert_eq!(p.ai_misses(), 0);
            }
        }

        #[test]
        fn ai_toggle_mid_fade_reverses_without_a_jump() {
            let (mut p, fake) = ai_processor(48);
            p.set_mode(Mode::Normal);
            let input = sine(ms(600));
            let on_at = ms(100);
            let lat = ai_latency(48);
            let out = run_ai(&mut p, &fake, &input, 48, |p, _, at| {
                // On, then off half-way through the fade-in, then on.
                let off_at = on_at + lat + ms(5);
                p.set_ai(at >= on_at && !(off_at..off_at + ms(3)).contains(&at));
            });
            let (si, so) = (max_step(&input), max_step(&out));
            assert!(so <= 1.5 * si, "step {so} vs {si}");
            assert!(p.ai_active());
        }

        #[test]
        fn normal_from_off_goes_straight_to_ai_and_stays_continuous() {
            let (mut p, fake) = ai_processor(128);
            p.set_ai(true);
            let input = sine(ms(500));
            let out = run_ai(&mut p, &fake, &input, 128, |p, _, at| {
                if at == ms(100) / 128 * 128 {
                    p.set_mode(Mode::Normal);
                }
            });
            assert!(p.ai_active());
            assert_eq!(p.latency_samples(), ai_latency(128));
            let (si, so) = (max_step(&input), max_step(&out));
            assert!(so <= 1.5 * si, "step {so} vs {si}");
        }

        #[test]
        fn classic_path_runs_until_the_model_is_ready() {
            let fake = Fake::new(EnhancerState::Loading);
            let mut p = calibrated();
            p.set_enhancer(Some(Box::new(fake.clone())));
            p.set_noise_strength(0.0);
            p.set_block_hint(128);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            let input = sine(ms(1_000));
            let out = run_ai(&mut p, &fake, &input, 128, |p, f, at| {
                if at == ms(200) / 128 * 128 {
                    assert!(!p.ai_active());
                    assert_eq!(p.latency_samples(), 480);
                    f.set_state(EnhancerState::Ready);
                }
            });
            assert!(p.ai_active());
            assert_eq!(p.ai_misses(), 0);
            let (si, so) = (max_step(&input), max_step(&out));
            assert!(so <= 1.5 * si, "step {so} vs {si}");
            // A failed model hands back to the classic path.
            fake.set_state(EnhancerState::Failed);
            let out = run_ai(&mut p, &fake, &input[..ms(100)], 128, |_, _, _| {});
            assert!(!p.ai_active() && !p.ai_auto_disabled());
            assert_eq!(p.latency_samples(), 480);
            assert_no_dropout(&out[ms(20)..], "failed model");
        }

        /// RMS over consecutive 5 ms windows, in dB.
        fn window_db(x: &[f32]) -> Vec<f32> {
            x.chunks_exact(ms(5)).map(|w| lin_to_db(rms(w))).collect()
        }

        #[test]
        fn stalled_worker_falls_back_with_no_zeros_and_no_jumps() {
            for (block, stall_ms) in [(48, 30), (128, 25), (512, 60), (128, 90)] {
                let (mut p, fake) = ai_processor(block);
                p.set_ai(true);
                p.set_mode(Mode::Normal);
                let input = sine(ms(1_200));
                let stall = ms(500)..ms(500 + stall_ms);
                let out = run_ai(&mut p, &fake, &input, block, |_, f, at| {
                    f.stall(stall.contains(&at));
                });
                let what = format!("block {block} stall {stall_ms}");
                assert_eq!(p.ai_misses(), 1, "{what}");
                assert!(!p.ai_auto_disabled());
                assert!(p.ai_active(), "back on AI after the stall");
                let (si, so) = (max_step(&input), max_step(&out));
                assert!(so <= 1.5 * si, "{what}: step {so} vs {si}");
                // The fallback is on the AI timeline: through the stall and
                // after it the output is still the input, delayed.
                let lat = p.latency_samples();
                assert_delayed_copy(&out, &input, lat, ms(300)..ms(1_200) - lat, &what);
                assert_no_dropout(&out[ms(200)..], &what);
            }
        }

        #[test]
        fn three_misses_in_a_second_turn_ai_off_and_clear_brings_it_back() {
            let block = 128;
            let (mut p, fake) = ai_processor(block);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            let input = sine(ms(2_500));
            let stalls = [ms(400), ms(650), ms(900)];
            let out = run_ai(&mut p, &fake, &input, block, |p, f, at| {
                f.stall(stalls.iter().any(|&s| (s..s + ms(25)).contains(&at)));
                // The engine keeps asking; the latch wins.
                p.set_ai(true);
            });
            assert_eq!(p.ai_misses(), 3);
            assert!(p.ai_auto_disabled());
            assert!(!p.ai_active());
            assert_eq!(p.latency_samples(), 480, "classic Normal continues");
            let (si, so) = (max_step(&input), max_step(&out));
            assert!(so <= 1.5 * si, "step {so} vs {si}");
            assert_no_dropout(&out[ms(200)..], "three misses");
            assert_delayed_copy(&out, &input, 480, ms(1_500)..ms(2_400), "classic after");
            p.clear_ai_auto_disable();
            run_ai(&mut p, &fake, &input[..ms(200)], block, |_, _, _| {});
            assert!(p.ai_active());
        }

        #[test]
        fn misses_spread_over_seconds_do_not_turn_ai_off() {
            let block = 128;
            let (mut p, fake) = ai_processor(block);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            let input = sine(ms(3_000));
            let stalls = [ms(300), ms(1_000), ms(1_700), ms(2_400)];
            run_ai(&mut p, &fake, &input, block, |_, f, at| {
                f.stall(stalls.iter().any(|&s| (s..s + ms(25)).contains(&at)));
            });
            assert_eq!(p.ai_misses(), 4);
            assert!(!p.ai_auto_disabled() && p.ai_active());
        }

        #[test]
        fn a_stalled_worker_turns_ai_off() {
            let block = 128;
            let (mut p, fake) = ai_processor(block);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            let input = sine(ms(1_000));
            let out = run_ai(&mut p, &fake, &input, block, |_, f, at| {
                f.stall(at >= ms(400));
            });
            assert_eq!(p.ai_misses(), 1);
            assert!(p.ai_auto_disabled());
            assert!(LONG_MISS < ms(300));
            assert_no_dropout(&out[ms(200)..], "stalled");
            let (si, so) = (max_step(&input), max_step(&out));
            assert!(so <= 1.5 * si, "step {so} vs {si}");
        }

        #[test]
        fn non_finite_enhancer_output_falls_back_and_counts_as_a_miss() {
            for (bad, count) in [(f32::NAN, 1), (f32::INFINITY, 30), (f32::NEG_INFINITY, 200)] {
                let (mut p, fake) = ai_processor(128);
                p.set_ai(true);
                p.set_mode(Mode::Normal);
                let input = sine(ms(800));
                let out = run_ai(&mut p, &fake, &input, 128, |_, f, at| {
                    if at == ms(400) / 128 * 128 {
                        f.0.lock().unwrap().poison = (count, bad);
                    }
                });
                let what = format!("{bad} x{count}");
                assert!(
                    out.iter().all(|x| x.is_finite()),
                    "{what}: non-finite output"
                );
                assert_eq!(p.ai_misses(), 1, "{what}");
                assert!(p.ai_active(), "{what}");
                // The fallback is the same audio on the same timeline.
                let lat = p.latency_samples();
                assert_delayed_copy(&out, &input, lat, ms(300)..ms(800) - lat, &what);
            }
            // Denormals are flushed to zero, not counted.
            let (mut p, fake) = ai_processor(128);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            let out = run_ai(&mut p, &fake, &vec![0.0; ms(400)], 128, |_, f, at| {
                if at == ms(300) {
                    f.0.lock().unwrap().poison = (100, f32::MIN_POSITIVE / 4.0);
                }
            });
            assert!(out.iter().all(|x| *x == 0.0 || x.is_normal()));
            assert_eq!(p.ai_misses(), 0);
        }

        #[test]
        fn ai_is_not_reported_active_in_off() {
            let (mut p, fake) = ai_processor(128);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            run_ai(&mut p, &fake, &sine(ms(300)), 128, |_, _, _| {});
            assert!(p.ai_active());
            p.set_mode(Mode::Off);
            run_ai(&mut p, &fake, &sine(ms(100)), 128, |_, _, _| {});
            assert!(!p.ai_active());
            p.set_mode(Mode::Normal);
            run_ai(&mut p, &fake, &sine(ms(10)), 128, |_, _, _| {});
            assert!(!p.ai_active(), "still warming up");
            run_ai(&mut p, &fake, &sine(ms(300)), 128, |_, _, _| {});
            assert!(p.ai_active());
        }

        #[test]
        fn off_stays_bit_exact_with_ai_on() {
            let (mut p, fake) = ai_processor(333);
            p.set_ai(true);
            let mut input = noise(48_000, 0x9e37_79b9_7f4a_7c15);
            input[100] = -0.0;
            input[200] = f32::MIN_POSITIVE / 2.0;
            let out = run_ai(&mut p, &fake, &input, 333, |_, _, _| {});
            assert!(out
                .iter()
                .zip(&input)
                .all(|(a, b)| a.to_bits() == b.to_bits()));
            // After a Normal stretch with AI active, Off is bit-exact
            // again once its fade is over.
            p.set_mode(Mode::Normal);
            run_ai(&mut p, &fake, &sine(ms(300)), 333, |_, _, _| {});
            assert!(p.ai_active());
            p.set_mode(Mode::Off);
            let out = run_ai(&mut p, &fake, &input, 333, |_, _, _| {});
            assert!(out[ms(20)..]
                .iter()
                .zip(&input[ms(20)..])
                .all(|(a, b)| a.to_bits() == b.to_bits()));
        }

        #[test]
        fn off_and_back_resumes_ai_without_stale_audio() {
            let (mut p, fake) = ai_processor(128);
            p.set_ai(true);
            p.set_mode(Mode::Normal);
            run_ai(&mut p, &fake, &sine(ms(300)), 128, |_, _, _| {});
            p.set_mode(Mode::Off);
            run_ai(&mut p, &fake, &sine(ms(50)), 128, |_, _, _| {});
            // Fresh noise after the pause: once settled, the output is
            // exactly the new input, delayed.
            p.set_mode(Mode::Normal);
            let input: Vec<f32> = noise(ms(400), 21).iter().map(|x| x * 0.05).collect();
            let out = run_ai(&mut p, &fake, &input, 128, |_, _, _| {});
            assert!(p.ai_active());
            assert_eq!(p.ai_misses(), 0);
            let lat = p.latency_samples();
            for i in ms(200)..ms(400) - lat {
                assert_eq!(out[i + lat], input[i], "at {i}");
            }
        }
    }
}
