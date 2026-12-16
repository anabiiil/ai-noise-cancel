//! Distance gate: opens when the speech-band level reaches the threshold,
//! holds, then ramps down to the range gain.
//!
//! The gate owns a [`Detector`] and runs it on the block it receives.
//! Decisions update once per emitted detector level (every 1 ms); a decision
//! is applied from the start of the 1 ms sub-block it was computed from, then
//! the gain is ramped linearly per sample. There is no look-ahead buffer, so
//! the stage has zero latency.

use crate::{db_to_lin, BlockContext, Detector, Stage};

/// Samples per detector sub-block (1 ms at 48 kHz).
const SUB_BLOCK: usize = 48;
const SAMPLES_PER_MS: f32 = 48.0;

#[derive(Debug, Clone, Copy)]
pub struct GateParams {
    pub open_threshold_db: f32,
    pub hysteresis_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
    /// Closed-gate attenuation in dB (negative). `None` is a full mute.
    pub range_db: Option<f32>,
}

pub struct DistanceGate {
    p: GateParams,
    detector: Detector,
    open: bool,
    /// Samples of hold left once the level has fallen below the hysteresis band.
    hold_left: f32,
    gain: f32,
    /// Samples fed to the detector since its last emitted level.
    phase: usize,
    last_level_db: f32,
}

impl DistanceGate {
    pub fn new(p: GateParams) -> Self {
        Self {
            p,
            detector: Detector::new(),
            open: false,
            hold_left: 0.0,
            gain: range_gain(&p),
            phase: 0,
            last_level_db: -120.0,
        }
    }

    pub fn set_params(&mut self, p: GateParams) {
        self.p = p;
    }

    fn decide(&mut self, level_db: f32) {
        let open_at = self.p.open_threshold_db;
        let hold_samples = self.p.hold_ms.max(0.0) * SAMPLES_PER_MS;
        if level_db >= open_at {
            self.open = true;
            self.hold_left = hold_samples;
        } else if self.open {
            if level_db >= open_at - self.p.hysteresis_db {
                self.hold_left = hold_samples;
            } else {
                self.hold_left -= SUB_BLOCK as f32;
                if self.hold_left <= 0.0 {
                    self.open = false;
                }
            }
        }
    }
}

fn range_gain(p: &GateParams) -> f32 {
    p.range_db.map_or(0.0, |db| db_to_lin(db).min(1.0))
}

impl Stage for DistanceGate {
    fn process(&mut self, block: &mut [f32], ctx: &mut BlockContext) {
        let floor = range_gain(&self.p);
        let span = 1.0 - floor;
        let up_step = span / (self.p.attack_ms * SAMPLES_PER_MS).max(1.0);
        let down_step = span / (self.p.release_ms * SAMPLES_PER_MS).max(1.0);

        let mut pos = 0;
        while pos < block.len() {
            let n = (block.len() - pos).min(SUB_BLOCK - self.phase);
            let chunk = &mut block[pos..pos + n];

            let mut level = None;
            self.detector.push(chunk, &mut |l| level = Some(l));
            self.phase += n;
            if self.phase == SUB_BLOCK {
                self.phase = 0;
            }
            if let Some(l) = level {
                self.last_level_db = l;
                self.decide(l);
            }

            let target = if self.open { 1.0 } else { floor };
            for s in chunk.iter_mut() {
                if self.gain < target {
                    self.gain = (self.gain + up_step).min(target);
                } else if self.gain > target {
                    self.gain = (self.gain - down_step).max(target);
                }
                *s *= self.gain;
            }
            pos += n;
        }

        ctx.gate_open = self.open;
        ctx.level_db = self.last_level_db;
    }

    fn latency_samples(&self) -> usize {
        0
    }

    fn reset(&mut self) {
        self.detector.reset();
        self.open = false;
        self.hold_left = 0.0;
        self.gain = range_gain(&self.p);
        self.phase = 0;
        self.last_level_db = -120.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db_to_lin, lin_to_db, rms};

    const THR: f32 = -30.0;

    fn params() -> GateParams {
        GateParams {
            open_threshold_db: THR,
            hysteresis_db: 4.0,
            attack_ms: 5.0,
            hold_ms: 200.0,
            release_ms: 150.0,
            range_db: None,
        }
    }

    /// 1 kHz sine whose RMS is `db` dBFS.
    fn tone(db: f32, start: usize, n: usize) -> Vec<f32> {
        let amp = db_to_lin(db) * std::f32::consts::SQRT_2;
        (start..start + n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin())
            .collect()
    }

    fn ms(m: f32) -> usize {
        (m * 48.0) as usize
    }

    /// Runs the gate over `input` in 128-sample blocks.
    fn run(gate: &mut DistanceGate, input: &[f32]) -> Vec<f32> {
        let mut out = input.to_vec();
        let mut ctx = BlockContext::default();
        for chunk in out.chunks_mut(128) {
            gate.process(chunk, &mut ctx);
        }
        out
    }

    /// Mean output/input ratio over samples in `[a, b)` where the input is
    /// large enough for the ratio to be meaningful.
    fn gain_at(input: &[f32], output: &[f32], a: usize, b: usize) -> f32 {
        let (mut sum, mut n) = (0.0, 0);
        for i in a..b {
            if input[i].abs() > 0.5 * input[a..b].iter().fold(0.0_f32, |m, x| m.max(x.abs())) {
                sum += output[i] / input[i];
                n += 1;
            }
        }
        sum / n as f32
    }

    #[test]
    fn gate_opens_above_threshold() {
        let mut input = vec![0.0; ms(100.0)];
        let onset = input.len();
        input.extend(tone(THR + 6.0, 0, ms(200.0)));
        let mut p = params();
        p.attack_ms = 2.0;
        let mut gate = DistanceGate::new(p);
        let out = run(&mut gate, &input);
        let g = gain_at(&input, &out, onset + ms(5.0), onset + ms(10.0));
        assert!(g >= 0.99, "gain {g}");
    }

    #[test]
    fn gate_mutes_below_threshold() {
        let input = tone(THR - 10.0, 0, 48_000);
        let mut gate = DistanceGate::new(params());
        let out = run(&mut gate, &input);
        assert!(rms(&out) < 1e-6, "rms {}", rms(&out));
    }

    #[test]
    fn gate_hysteresis_keeps_open() {
        let mut input = tone(THR + 3.0, 0, ms(100.0));
        input.extend(tone(THR - 2.0, ms(100.0), 48_000));
        let mut gate = DistanceGate::new(params());
        let out = run(&mut gate, &input);
        // Stays open for the whole second after the drop.
        let a = ms(100.0) + ms(20.0);
        for start in (a..input.len() - ms(5.0)).step_by(ms(50.0)) {
            let g = gain_at(&input, &out, start, start + ms(5.0));
            assert!(g >= 0.99, "gain {g} at {start}");
        }
    }

    #[test]
    fn gate_holds_then_releases() {
        let mut input = tone(THR + 6.0, 0, ms(100.0));
        let drop = input.len();
        input.extend(tone(THR - 20.0, drop, ms(600.0)));
        let mut gate = DistanceGate::new(params());
        let out = run(&mut gate, &input);
        let g190 = gain_at(&input, &out, drop + ms(189.0), drop + ms(190.0));
        assert!((g190 - 1.0).abs() < 1e-3, "gain at 190 ms {g190}");
        let end = drop + ms(205.0 + 150.0);
        let g_end = gain_at(&input, &out, end, end + ms(5.0));
        assert!(g_end.abs() < 1e-3, "gain after release {g_end}");
    }

    #[test]
    fn gate_range_attenuates_not_mutes() {
        let input = tone(THR - 10.0, 0, 48_000);
        let mut p = params();
        p.range_db = Some(-20.0);
        let mut gate = DistanceGate::new(p);
        let out = run(&mut gate, &input);
        let db = lin_to_db(rms(&out)) - lin_to_db(rms(&input));
        assert!((db + 20.0).abs() < 0.5, "closed gain {db} dB");
    }
}
