//! Detects DSP that repeatedly misses its time budget.

use std::time::{Duration, Instant};

/// Trips when `max_overruns` callbacks exceed their budget within `window`.
/// Holds a fixed ring of the most recent overrun times; no allocation after
/// `new`.
#[derive(Debug)]
pub struct OverrunWatch {
    ring: Vec<Instant>,
    /// Next slot to write; when the ring is full it is also the oldest entry.
    head: usize,
    len: usize,
    window: Duration,
}

impl OverrunWatch {
    /// `max_overruns` is treated as at least 1.
    pub fn new(max_overruns: u32, window: Duration) -> Self {
        let n = max_overruns.max(1) as usize;
        Self {
            ring: vec![Instant::now(); n],
            head: 0,
            len: 0,
            window,
        }
    }

    /// Records one processed block. Returns true when this overrun is the
    /// `max_overruns`-th within `window`; the history is then cleared so the
    /// next trip needs a fresh burst.
    pub fn record(&mut self, now: Instant, dsp_time: Duration, budget: Duration) -> bool {
        if dsp_time <= budget {
            return false;
        }
        let cap = self.ring.len();
        self.ring[self.head] = now;
        self.head = (self.head + 1) % cap;
        self.len = (self.len + 1).min(cap);
        if self.len == cap {
            let oldest = self.ring[self.head];
            if now.saturating_duration_since(oldest) <= self.window {
                self.len = 0;
                self.head = 0;
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUDGET: Duration = Duration::from_millis(10);
    const OVER: Duration = Duration::from_millis(15);
    const OK: Duration = Duration::from_millis(2);

    #[test]
    fn overrun_watch_trips_on_three_in_a_second() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(3, Duration::from_secs(1));
        assert!(!w.record(t0, OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(100), OVER, BUDGET));
        assert!(w.record(t0 + Duration::from_millis(200), OVER, BUDGET));
    }

    #[test]
    fn overruns_spread_over_three_seconds_do_not_trip() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(3, Duration::from_secs(1));
        assert!(!w.record(t0, OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(1500), OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(3000), OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(4500), OVER, BUDGET));
    }

    #[test]
    fn in_budget_blocks_are_ignored() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(3, Duration::from_secs(1));
        for i in 0..20 {
            assert!(!w.record(t0 + Duration::from_millis(i * 10), OK, BUDGET));
        }
        // Good blocks in between do not hide a burst of overruns.
        assert!(!w.record(t0 + Duration::from_millis(300), OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(310), OK, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(320), OVER, BUDGET));
        assert!(w.record(t0 + Duration::from_millis(330), OVER, BUDGET));
    }

    #[test]
    fn exactly_on_budget_is_not_an_overrun() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(1, Duration::from_secs(1));
        assert!(!w.record(t0, BUDGET, BUDGET));
    }

    #[test]
    fn trip_resets_so_it_needs_a_fresh_burst() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(3, Duration::from_secs(1));
        w.record(t0, OVER, BUDGET);
        w.record(t0 + Duration::from_millis(1), OVER, BUDGET);
        assert!(w.record(t0 + Duration::from_millis(2), OVER, BUDGET));
        assert!(!w.record(t0 + Duration::from_millis(3), OVER, BUDGET));
    }

    #[test]
    fn zero_max_overruns_is_treated_as_one() {
        let t0 = Instant::now();
        let mut w = OverrunWatch::new(0, Duration::from_secs(1));
        assert!(w.record(t0, OVER, BUDGET));
    }

    #[test]
    fn window_boundary_is_inclusive() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // First and third overrun exactly one window apart: trips.
        let mut w = OverrunWatch::new(3, ms(1000));
        assert!(!w.record(t0, OVER, BUDGET));
        assert!(!w.record(t0 + ms(500), OVER, BUDGET));
        assert!(w.record(t0 + ms(1000), OVER, BUDGET));
        // One millisecond more: does not.
        let mut w = OverrunWatch::new(3, ms(1000));
        assert!(!w.record(t0, OVER, BUDGET));
        assert!(!w.record(t0 + ms(500), OVER, BUDGET));
        assert!(!w.record(t0 + ms(1001), OVER, BUDGET));
    }
}
