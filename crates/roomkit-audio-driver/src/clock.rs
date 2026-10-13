//! The devices' clock: the host clock, counted in frames from when IO started.
//!
//! Both devices answer `GetZeroTimeStamp` from this one clock, so a frame time means the same
//! moment on the microphone and on its feed — the loopback ring relies on it.

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct Clock {
    /// Host time of frame 0 of the current run.
    anchor: AtomicU64,
    /// Changes whenever the timeline restarts, as the HAL wants to know.
    seed: AtomicU64,
    ticks_per_frame: f64,
    period: u32,
}

impl Clock {
    /// `period`: frames between two zero timestamps.
    pub(crate) fn new(host_ticks_per_second: f64, sample_rate: f64, period: u32) -> Self {
        Self {
            anchor: AtomicU64::new(0),
            seed: AtomicU64::new(1),
            ticks_per_frame: host_ticks_per_second / sample_rate,
            period,
        }
    }

    /// A new timeline, starting at frame 0 now.
    pub(crate) fn restart(&self, now: u64) {
        self.anchor.store(now, Ordering::Release);
        self.seed.fetch_add(1, Ordering::AcqRel);
    }

    /// The last period boundary before `now`: (frame time, host time, seed). No lock, no
    /// allocation: called on the IO thread.
    pub(crate) fn zero_time_stamp(&self, now: u64) -> (f64, u64, u64) {
        let anchor = self.anchor.load(Ordering::Acquire);
        let period_ticks = self.ticks_per_frame * f64::from(self.period);
        let periods = (now.saturating_sub(anchor) as f64 / period_ticks).floor();
        (
            periods * f64::from(self.period),
            anchor + (periods * period_ticks) as u64,
            self.seed.load(Ordering::Acquire),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_fall_on_period_boundaries() {
        // 1 tick = 1 µs: at 48 kHz a period of 480 frames lasts 10 000 ticks.
        let clock = Clock::new(1e6, 48_000.0, 480);
        clock.restart(5_000);
        assert_eq!(clock.zero_time_stamp(5_000).0, 0.0);
        assert_eq!(clock.zero_time_stamp(14_999), (0.0, 5_000, 2));
        assert_eq!(clock.zero_time_stamp(15_000), (480.0, 15_000, 2));
        assert_eq!(clock.zero_time_stamp(40_000), (1440.0, 35_000, 2));
    }

    #[test]
    fn a_restart_is_a_new_timeline() {
        let clock = Clock::new(1e6, 48_000.0, 480);
        clock.restart(0);
        let (_, _, seed) = clock.zero_time_stamp(100_000);
        clock.restart(100_000);
        let (frame, host, new_seed) = clock.zero_time_stamp(100_000);
        assert_eq!((frame, host), (0.0, 100_000));
        assert_ne!(seed, new_seed);
    }
}
