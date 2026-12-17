//! Processor: mode switching with crossfades, the `[NoiseSuppressor,
//! DistanceGate]` pipeline and the live meter.

use serde::{Deserialize, Serialize};

use crate::{
    estimate_distance_cm, open_threshold_db, BlockContext, Calibration, Detector, DistanceGate,
    GateParams, NoiseSuppressor, Stage,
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
pub struct Processor {
    denoise: NoiseSuppressor,
    gate: DistanceGate,
    ctx: BlockContext,
    gate_params: GateParams,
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
            cal: None,
            speech_detector: Detector::new(),
            floor: FloorTracker::new(),
            speech_hold: 0,
            sub_phase: 0,
            raw: vec![0.0; SUB_BLOCK],
            target: Mode::Off,
            warmup: 0,
            fade: 0,
        }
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
                self.warmup = self.denoise.latency_samples() + self.gate.latency_samples();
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

    pub fn set_noise_strength(&mut self, s: f32) {
        self.denoise.set_strength(s);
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
        let settled_normal = !off && self.warmup == 0 && self.fade == FADE;
        let raw = &mut self.raw[..block.len()];
        if !settled_normal {
            raw.copy_from_slice(block);
        }

        self.denoise.process(block, &mut self.ctx);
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

    /// Pipeline latency once `Normal` has settled; 0 otherwise.
    pub fn latency_samples(&self) -> usize {
        if self.target == Mode::Normal && self.warmup == 0 && self.fade == FADE {
            self.denoise.latency_samples() + self.gate.latency_samples()
        } else {
            0
        }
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
}
