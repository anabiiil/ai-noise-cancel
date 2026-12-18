//! Lock-free state shared between the control thread and the audio threads.

use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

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

/// A consistent copy of the multi-field parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamsSnapshot {
    pub max_distance_cm: f32,
    pub noise_strength: f32,
    /// Gate attenuation in dB; `None` means full mute.
    pub range_db: Option<f32>,
    pub calibration: Option<Calibration>,
    /// Even sequence number of the write this snapshot reflects. Re-apply
    /// only when it differs from the last one applied.
    pub generation: u64,
}

/// Engine settings written by the control thread, read by the audio thread.
///
/// `max_distance_cm`, `noise_strength`, the range (+ mute flag) and the
/// calibration fields form one seqlock-protected group, so a reader never
/// sees a half-written set (for example `has_calibration` with stale zero
/// fields). Setters serialize on a mutex (they must only run on non-realtime
/// threads) and bracket their writes with two `generation` increments: odd
/// while writing, even when done. The audio thread calls [`snapshot`]
/// (lock-free, allocation-free). On `None` (a write in progress, or one
/// finished mid-read) it keeps its previous params and retries on the next
/// callback; it re-applies only when `generation` differs from the last one
/// applied.
///
/// `mode` is a standalone atomic outside the seqlock, so the audio thread's
/// watchdog can write `Mode::Off` without locking. `ai_cleanup` is one too:
/// a lone flag that needs no consistency with the group.
///
/// [`snapshot`]: Self::snapshot
#[derive(Debug)]
pub struct SharedParams {
    mode: AtomicU8,
    ai_cleanup: AtomicBool,
    writer: Mutex<()>,
    generation: AtomicU64,
    max_distance_cm: AtomicF32,
    noise_strength: AtomicF32,
    range_db: AtomicF32,
    /// True when the gate fully mutes (`range_db == None`).
    mute: AtomicBool,
    cal_level_db: AtomicF32,
    cal_distance_cm: AtomicF32,
    cal_noise_floor_db: AtomicF32,
    has_calibration: AtomicBool,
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
            ai_cleanup: AtomicBool::new(false),
            writer: Mutex::new(()),
            generation: AtomicU64::new(0),
            max_distance_cm: AtomicF32::new(30.0),
            noise_strength: AtomicF32::new(0.4),
            range_db: AtomicF32::new(-60.0),
            mute: AtomicBool::new(true),
            cal_level_db: AtomicF32::new(0.0),
            cal_distance_cm: AtomicF32::new(0.0),
            cal_noise_floor_db: AtomicF32::new(0.0),
            has_calibration: AtomicBool::new(false),
        }
    }

    /// Runs `write` as one seqlock write section.
    fn write(&self, write: impl FnOnce(&Self)) {
        let _guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.generation.fetch_add(1, R); // odd: write in progress
        fence(Ordering::Release);
        write(self);
        self.generation.fetch_add(1, Ordering::Release); // even: done
    }

    /// Generation of the last completed write (odd while one is running).
    /// Cheap pre-check before calling [`snapshot`](Self::snapshot).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// A consistent copy of the multi-field params, or `None` when a write
    /// overlapped the read (retry next callback). Lock-free, no allocation.
    pub fn snapshot(&self) -> Option<ParamsSnapshot> {
        let g1 = self.generation.load(Ordering::Acquire);
        if g1 & 1 == 1 {
            return None;
        }
        let max_distance_cm = self.max_distance_cm.load();
        let noise_strength = self.noise_strength.load();
        let range_db = (!self.mute.load(R)).then(|| self.range_db.load());
        let calibration = self.has_calibration.load(R).then(|| Calibration {
            level_db: self.cal_level_db.load(),
            distance_cm: self.cal_distance_cm.load(),
            noise_floor_db: self.cal_noise_floor_db.load(),
        });
        fence(Ordering::Acquire);
        if self.generation.load(R) != g1 {
            return None;
        }
        Some(ParamsSnapshot {
            max_distance_cm,
            noise_strength,
            range_db,
            calibration,
            generation: g1,
        })
    }

    pub fn mode(&self) -> Mode {
        match self.mode.load(Ordering::Acquire) {
            1 => Mode::Normal,
            _ => Mode::Off,
        }
    }
    /// Lock-free; callable from the audio thread.
    pub fn set_mode(&self, mode: Mode) {
        self.mode
            .store(if mode == Mode::Normal { 1 } else { 0 }, Ordering::Release);
    }

    /// The AI cleanup setting (applies in Normal once the model is ready).
    pub fn ai_cleanup(&self) -> bool {
        self.ai_cleanup.load(Ordering::Acquire)
    }
    /// Lock-free.
    pub fn set_ai_cleanup(&self, on: bool) {
        self.ai_cleanup.store(on, Ordering::Release);
    }

    pub fn set_max_distance_cm(&self, v: f32) {
        self.write(|p| p.max_distance_cm.store(v));
    }

    pub fn set_noise_strength(&self, v: f32) {
        self.write(|p| p.noise_strength.store(v));
    }

    /// Gate attenuation in dB; `None` means full mute.
    pub fn set_range_db(&self, v: Option<f32>) {
        self.write(|p| p.store_range(v));
    }

    pub fn set_calibration(&self, cal: Option<Calibration>) {
        self.write(|p| p.store_calibration(cal));
    }

    /// Replaces the whole group in one write, so a snapshot never shows part
    /// of the new set with part of the old.
    pub fn set_all(
        &self,
        max_distance_cm: f32,
        noise_strength: f32,
        range_db: Option<f32>,
        calibration: Option<Calibration>,
    ) {
        self.write(|p| {
            p.max_distance_cm.store(max_distance_cm);
            p.noise_strength.store(noise_strength);
            p.store_range(range_db);
            p.store_calibration(calibration);
        });
    }

    fn store_range(&self, v: Option<f32>) {
        match v {
            Some(db) => {
                self.range_db.store(db);
                self.mute.store(false, R);
            }
            None => self.mute.store(true, R),
        }
    }

    fn store_calibration(&self, cal: Option<Calibration>) {
        match cal {
            Some(c) => {
                self.cal_level_db.store(c.level_db);
                self.cal_distance_cm.store(c.distance_cm);
                self.cal_noise_floor_db.store(c.noise_floor_db);
                self.has_calibration.store(true, R);
            }
            None => self.has_calibration.store(false, R),
        }
    }
}

/// Live meter values written by the audio thread, read by the UI thread,
/// plus xrun counters (counted, never logged, in callbacks).
#[derive(Debug)]
pub struct SharedMeter {
    level_db: AtomicF32,
    threshold_db: AtomicF32,
    gate_open: AtomicBool,
    distance_cm: AtomicF32,
    has_distance: AtomicBool,
    underruns: AtomicU64,
    overruns: AtomicU64,
}

impl Default for SharedMeter {
    fn default() -> Self {
        Self {
            level_db: AtomicF32::new(-120.0),
            threshold_db: AtomicF32::new(-120.0),
            gate_open: AtomicBool::new(false),
            distance_cm: AtomicF32::new(0.0),
            has_distance: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            overruns: AtomicU64::new(0),
        }
    }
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
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn params_round_trip() {
        let p = SharedParams::new();
        assert_eq!(p.mode(), Mode::Off);
        let s = p.snapshot().unwrap();
        assert_eq!(s.max_distance_cm, 30.0);
        assert_eq!(s.noise_strength, 0.4);
        assert_eq!(s.range_db, None);
        assert_eq!(s.calibration, None);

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
        let s = p.snapshot().unwrap();
        assert_eq!(p.mode(), Mode::Normal);
        assert_eq!(s.max_distance_cm, 55.5);
        assert_eq!(s.noise_strength, 0.75);
        assert_eq!(s.range_db, Some(-35.0));
        assert_eq!(s.calibration, Some(cal));

        p.set_range_db(None);
        p.set_calibration(None);
        p.set_mode(Mode::Off);
        let s = p.snapshot().unwrap();
        assert_eq!(s.range_db, None);
        assert_eq!(s.calibration, None);
        assert_eq!(p.mode(), Mode::Off);
    }

    #[test]
    fn generation_is_even_after_each_setter_and_advances() {
        let p = SharedParams::new();
        let mut last = p.generation();
        assert_eq!(last, 0);
        let mut check = |p: &SharedParams| {
            let g = p.generation();
            assert!(g > last && g.is_multiple_of(2));
            assert_eq!(p.snapshot().unwrap().generation, g);
            last = g;
        };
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
    fn mode_does_not_touch_generation() {
        let p = SharedParams::new();
        p.set_mode(Mode::Normal);
        assert_eq!(p.generation(), 0);
    }

    #[test]
    fn ai_cleanup_defaults_off_and_stays_outside_the_seqlock() {
        let p = SharedParams::new();
        assert!(!p.ai_cleanup());
        p.set_ai_cleanup(true);
        assert!(p.ai_cleanup());
        assert_eq!(p.generation(), 0);
    }

    /// Writes two internally consistent configurations alternately (each in
    /// one `set_all`) while a reader spins; every successful snapshot must be
    /// exactly one of them, never a mix.
    #[test]
    fn snapshot_never_mixes_configurations() {
        fn config(base: f32) -> (f32, f32, Option<f32>, Option<Calibration>) {
            (
                base * 10.0,
                base * 0.1,
                if base == 1.0 {
                    None
                } else {
                    Some(-base * 20.0)
                },
                Some(Calibration {
                    level_db: -base,
                    distance_cm: base * 15.0,
                    noise_floor_db: -base * 50.0,
                }),
            )
        }
        let apply = |p: &SharedParams, base: f32| {
            let (d, n, r, c) = config(base);
            p.set_all(d, n, r, c);
        };
        let (a, b) = (config(1.0), config(2.0));

        let p = Arc::new(SharedParams::new());
        apply(&p, 1.0);
        let done = Arc::new(AtomicBool::new(false));

        let reader = {
            let (p, done) = (p.clone(), done.clone());
            std::thread::spawn(move || {
                let mut ok = 0u64;
                while !done.load(Ordering::Acquire) {
                    if let Some(s) = p.snapshot() {
                        let got = (
                            s.max_distance_cm,
                            s.noise_strength,
                            s.range_db,
                            s.calibration,
                        );
                        assert!(got == a || got == b, "mixed snapshot {got:?}");
                        assert!(s.calibration.unwrap().distance_cm > 0.0);
                        assert_eq!(s.generation % 2, 0);
                        ok += 1;
                    }
                }
                ok
            })
        };
        for i in 0..200_000 {
            apply(&p, if i % 2 == 0 { 2.0 } else { 1.0 });
        }
        done.store(true, Ordering::Release);
        assert!(reader.join().unwrap() > 0, "reader never got a snapshot");
    }

    /// The scenario from review: has_calibration must never be visible with
    /// zeroed fields. Alternates None and Some while a reader spins.
    #[test]
    fn calibration_never_seen_half_written() {
        let p = Arc::new(SharedParams::new());
        let done = Arc::new(AtomicBool::new(false));
        let reader = {
            let (p, done) = (p.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if let Some(s) = p.snapshot() {
                        if let Some(c) = s.calibration {
                            assert!(c.distance_cm > 0.0, "zeroed calibration seen: {c:?}");
                        }
                    }
                }
            })
        };
        let cal = Calibration {
            level_db: -20.0,
            distance_cm: 15.0,
            noise_floor_db: -60.0,
        };
        for i in 0..200_000 {
            p.set_calibration(if i % 2 == 0 { Some(cal) } else { None });
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
    }

    #[test]
    fn meter_round_trip_and_counters() {
        let m = SharedMeter::new();
        let s = m.snapshot();
        assert_eq!((s.level_db, s.threshold_db), (-120.0, -120.0));
        assert!(!s.gate_open);
        assert_eq!(s.distance_cm, None);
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
