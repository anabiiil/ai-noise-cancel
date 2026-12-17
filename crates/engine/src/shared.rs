//! Lock-free state shared between the control thread and the audio threads.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use anc_dsp::{Calibration, MeterSnapshot, Mode};
use serde::Serialize;

const R: Ordering = Ordering::Relaxed;

#[derive(Debug, Default)]
struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    fn load(&self) -> f32 {
        f32::from_bits(self.0.load(R))
    }
    fn store(&self, v: f32) {
        self.0.store(v.to_bits(), R);
    }
}

/// Engine settings written by the control thread, read by the audio thread.
///
/// Every setter bumps `generation` (Release) after writing its field; the
/// audio thread loads it (Acquire) and re-reads the fields only when it
/// changed. A read that overlaps a multi-field update may see a mix, but the
/// last setter's bump forces one more re-read, so it always settles. No
/// allocation or locking anywhere.
#[derive(Debug)]
pub struct SharedParams {
    mode: AtomicU8,
    max_distance_cm: AtomicF32,
    noise_strength: AtomicF32,
    range_db: AtomicF32,
    /// True when the gate fully mutes (`range_db() == None`).
    mute: AtomicBool,
    cal_level_db: AtomicF32,
    cal_distance_cm: AtomicF32,
    cal_noise_floor_db: AtomicF32,
    has_calibration: AtomicBool,
    generation: AtomicU64,
}

impl Default for SharedParams {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedParams {
    /// Defaults: mode Off, max distance 30 cm, noise strength 0.4, full mute,
    /// no calibration.
    pub fn new() -> Self {
        Self {
            mode: AtomicU8::new(0),
            max_distance_cm: AtomicF32::new(30.0),
            noise_strength: AtomicF32::new(0.4),
            range_db: AtomicF32::new(-60.0),
            mute: AtomicBool::new(true),
            cal_level_db: AtomicF32::new(0.0),
            cal_distance_cm: AtomicF32::new(0.0),
            cal_noise_floor_db: AtomicF32::new(0.0),
            has_calibration: AtomicBool::new(false),
            generation: AtomicU64::new(0),
        }
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Changes whenever any setter ran; compare with the last value seen.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn mode(&self) -> Mode {
        match self.mode.load(R) {
            1 => Mode::Normal,
            _ => Mode::Off,
        }
    }
    pub fn set_mode(&self, mode: Mode) {
        self.mode.store(if mode == Mode::Normal { 1 } else { 0 }, R);
        self.bump();
    }

    pub fn max_distance_cm(&self) -> f32 {
        self.max_distance_cm.load()
    }
    pub fn set_max_distance_cm(&self, v: f32) {
        self.max_distance_cm.store(v);
        self.bump();
    }

    pub fn noise_strength(&self) -> f32 {
        self.noise_strength.load()
    }
    pub fn set_noise_strength(&self, v: f32) {
        self.noise_strength.store(v);
        self.bump();
    }

    /// Gate attenuation in dB; `None` means full mute.
    pub fn range_db(&self) -> Option<f32> {
        if self.mute.load(R) {
            None
        } else {
            Some(self.range_db.load())
        }
    }
    pub fn set_range_db(&self, v: Option<f32>) {
        match v {
            Some(db) => {
                self.range_db.store(db);
                self.mute.store(false, R);
            }
            None => self.mute.store(true, R),
        }
        self.bump();
    }

    pub fn calibration(&self) -> Option<Calibration> {
        if !self.has_calibration.load(R) {
            return None;
        }
        Some(Calibration {
            level_db: self.cal_level_db.load(),
            distance_cm: self.cal_distance_cm.load(),
            noise_floor_db: self.cal_noise_floor_db.load(),
        })
    }
    pub fn set_calibration(&self, cal: Option<Calibration>) {
        match cal {
            Some(c) => {
                self.cal_level_db.store(c.level_db);
                self.cal_distance_cm.store(c.distance_cm);
                self.cal_noise_floor_db.store(c.noise_floor_db);
                self.has_calibration.store(true, R);
            }
            None => self.has_calibration.store(false, R),
        }
        self.bump();
    }
}

/// Live meter values written by the audio thread, read by the UI thread,
/// plus xrun counters (counted, never logged, in callbacks).
#[derive(Debug, Default)]
pub struct SharedMeter {
    level_db: AtomicF32,
    threshold_db: AtomicF32,
    gate_open: AtomicBool,
    distance_cm: AtomicF32,
    has_distance: AtomicBool,
    underruns: AtomicU64,
    overruns: AtomicU64,
}

impl SharedMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store(&self, s: &MeterSnapshot) {
        self.level_db.store(s.level_db);
        self.threshold_db.store(s.threshold_db);
        self.gate_open.store(s.gate_open, R);
        self.distance_cm.store(s.distance_cm.unwrap_or(0.0));
        self.has_distance.store(s.distance_cm.is_some(), R);
    }

    pub fn snapshot(&self) -> MeterSnapshot {
        MeterSnapshot {
            level_db: self.level_db.load(),
            threshold_db: self.threshold_db.load(),
            gate_open: self.gate_open.load(R),
            distance_cm: self.has_distance.load(R).then(|| self.distance_cm.load()),
        }
    }

    pub fn add_underrun(&self) {
        self.underruns.fetch_add(1, R);
    }
    pub fn add_overrun(&self) {
        self.overruns.fetch_add(1, R);
    }
    pub fn underruns(&self) -> u64 {
        self.underruns.load(R)
    }
    pub fn overruns(&self) -> u64 {
        self.overruns.load(R)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum EngineStatus {
    Stopped,
    Running,
    DeviceLost { input: bool, output: bool },
    AutoBypassed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_round_trip() {
        let p = SharedParams::new();
        assert_eq!(p.mode(), Mode::Off);
        assert_eq!(p.max_distance_cm(), 30.0);
        assert_eq!(p.noise_strength(), 0.4);
        assert_eq!(p.range_db(), None);
        assert_eq!(p.calibration(), None);

        p.set_mode(Mode::Normal);
        p.set_max_distance_cm(55.5);
        p.set_noise_strength(0.75);
        p.set_range_db(Some(-35.0));
        let cal = Calibration {
            level_db: -22.5,
            distance_cm: 15.0,
            noise_floor_db: -61.25,
        };
        p.set_calibration(Some(cal));
        assert_eq!(p.mode(), Mode::Normal);
        assert_eq!(p.max_distance_cm(), 55.5);
        assert_eq!(p.noise_strength(), 0.75);
        assert_eq!(p.range_db(), Some(-35.0));
        assert_eq!(p.calibration(), Some(cal));

        p.set_range_db(None);
        p.set_calibration(None);
        p.set_mode(Mode::Off);
        assert_eq!(p.range_db(), None);
        assert_eq!(p.calibration(), None);
        assert_eq!(p.mode(), Mode::Off);
    }

    #[test]
    fn every_setter_bumps_generation() {
        let p = SharedParams::new();
        let mut last = p.generation();
        let mut check = |p: &SharedParams| {
            let g = p.generation();
            assert!(g > last);
            last = g;
        };
        p.set_mode(Mode::Normal);
        check(&p);
        p.set_max_distance_cm(40.0);
        check(&p);
        p.set_noise_strength(0.1);
        check(&p);
        p.set_range_db(Some(-20.0));
        check(&p);
        p.set_calibration(None);
        check(&p);
    }

    #[test]
    fn params_visible_across_threads() {
        use std::sync::Arc;
        let p = Arc::new(SharedParams::new());
        let q = p.clone();
        let t = std::thread::spawn(move || {
            q.set_max_distance_cm(77.0);
            q.set_mode(Mode::Normal);
        });
        t.join().unwrap();
        assert!(p.generation() > 0);
        assert_eq!(p.max_distance_cm(), 77.0);
        assert_eq!(p.mode(), Mode::Normal);
    }

    #[test]
    fn meter_round_trip_and_counters() {
        let m = SharedMeter::new();
        assert_eq!(m.snapshot().distance_cm, None);
        m.store(&MeterSnapshot {
            level_db: -30.5,
            threshold_db: -40.0,
            gate_open: true,
            distance_cm: Some(12.5),
        });
        let s = m.snapshot();
        assert_eq!(s.level_db, -30.5);
        assert_eq!(s.threshold_db, -40.0);
        assert!(s.gate_open);
        assert_eq!(s.distance_cm, Some(12.5));
        m.store(&MeterSnapshot {
            distance_cm: None,
            ..s
        });
        assert_eq!(m.snapshot().distance_cm, None);

        assert_eq!((m.underruns(), m.overruns()), (0, 0));
        m.add_underrun();
        m.add_underrun();
        m.add_overrun();
        assert_eq!((m.underruns(), m.overruns()), (2, 1));
    }

    #[test]
    fn status_serializes() {
        let json = serde_json::to_string(&EngineStatus::DeviceLost {
            input: true,
            output: false,
        });
        assert!(json.is_ok());
    }
}
