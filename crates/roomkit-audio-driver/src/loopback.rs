//! The ring that carries the feed's audio to the microphone.
//!
//! Indexed by frame time on the clock both devices share: the feed writes frame `t` a little
//! before `t` (output runs ahead), the microphone reads it a little after (input runs behind).
//! A frame is read once, then cleared, and only frames of the feed's current run come out:
//! when nothing plays into the feed, the microphone is silent — never an echo of the past.

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

const NONE: i64 = i64::MIN;

pub(crate) struct Loopback {
    /// `f32` bits, interleaved: written and read on two IO threads, hence atomics.
    ring: Box<[AtomicU32]>,
    frames: i64,
    channels: usize,
    /// Exact time of each slot, or NONE while it is empty or being overwritten.
    times: Box<[AtomicI64]>,
    /// End of what the feed has written (exclusive), `NONE` before.
    to: AtomicI64,
}

impl Loopback {
    pub(crate) fn new(frames: u32, channels: u32) -> Self {
        let len = frames as usize * channels as usize;
        Self {
            ring: (0..len).map(|_| AtomicU32::new(0)).collect(),
            frames: i64::from(frames),
            channels: channels as usize,
            times: (0..frames).map(|_| AtomicI64::new(NONE)).collect(),
            to: AtomicI64::new(NONE),
        }
    }

    /// Forgets everything: a new timeline is starting.
    pub(crate) fn reset(&self) {
        for time in &self.times {
            time.store(NONE, Ordering::Release);
        }
        self.to.store(NONE, Ordering::Release);
    }

    /// The feed's audio for the frames from `time` (interleaved).
    pub(crate) fn write(&self, time: i64, samples: &[f32]) {
        let frames = (samples.len() / self.channels) as i64;
        if frames == 0 {
            return;
        }
        for (i, frame) in samples.chunks_exact(self.channels).enumerate() {
            let t = time + i as i64;
            let slot = t.rem_euclid(self.frames) as usize;
            let base = slot * self.channels;
            self.times[slot].store(NONE, Ordering::Relaxed);
            for (c, s) in frame.iter().enumerate() {
                self.ring[base + c].store(s.to_bits(), Ordering::Release);
            }
            self.times[slot].store(t, Ordering::Release);
        }
        let end = time + frames;
        if self.to.load(Ordering::Acquire) < end {
            self.to.store(end, Ordering::Release);
        }
    }

    /// The microphone's audio for the frames from `time` (interleaved): what the feed wrote for
    /// them, silence for frames it did not write in its current run.
    pub(crate) fn read(&self, time: i64, out: &mut [f32]) {
        let to = self.to.load(Ordering::Acquire);
        let first = to.saturating_sub(self.frames);
        for (i, frame) in out.chunks_exact_mut(self.channels).enumerate() {
            let t = time + i as i64;
            let slot = t.rem_euclid(self.frames) as usize;
            let stamp = &self.times[slot];
            if t < first || t >= to || stamp.load(Ordering::Acquire) != t {
                frame.fill(0.0);
                continue;
            }
            let base = slot * self.channels;
            for (c, s) in frame.iter_mut().enumerate() {
                *s = f32::from_bits(self.ring[base + c].load(Ordering::Acquire));
            }
            // A writer may have lapped us during the copy. Only consume this exact frame.
            if stamp
                .compare_exchange(t, NONE, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                frame.fill(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(loopback: &Loopback, time: i64, frames: usize) -> Vec<f32> {
        let mut out = vec![9.0; frames * loopback.channels];
        loopback.read(time, &mut out);
        out
    }

    #[test]
    fn the_microphone_hears_the_feed_once() {
        let loopback = Loopback::new(8, 1);
        loopback.write(100, &[0.1, 0.2, 0.3]);
        assert_eq!(read(&loopback, 100, 3), vec![0.1, 0.2, 0.3]);
        assert_eq!(read(&loopback, 100, 3), vec![0.0; 3]);
    }

    #[test]
    fn silence_where_the_feed_wrote_nothing() {
        let loopback = Loopback::new(8, 1);
        assert_eq!(read(&loopback, 0, 2), vec![0.0; 2]);
        loopback.write(10, &[0.5, 0.5]);
        // Before, inside and past what was written.
        assert_eq!(read(&loopback, 9, 4), vec![0.0, 0.5, 0.5, 0.0]);
    }

    #[test]
    fn frames_a_lap_old_are_gone() {
        let loopback = Loopback::new(4, 1);
        loopback.write(0, &[0.1, 0.2, 0.3, 0.4]);
        loopback.write(4, &[0.5, 0.6]);
        // Frames 0 and 1 were overwritten by 4 and 5; 2 and 3 are still there.
        assert_eq!(read(&loopback, 0, 6), vec![0.0, 0.0, 0.3, 0.4, 0.5, 0.6]);
    }

    #[test]
    fn a_new_feed_run_drops_what_the_last_left() {
        let loopback = Loopback::new(16, 1);
        loopback.write(0, &[0.1, 0.2]);
        loopback.reset();
        loopback.write(4, &[0.7]);
        assert_eq!(read(&loopback, 0, 5), vec![0.0, 0.0, 0.0, 0.0, 0.7]);
    }

    #[test]
    fn a_gap_after_wrap_is_silent() {
        let loopback = Loopback::new(4, 2);
        loopback.write(0, &[0.1; 8]);
        loopback.write(5, &[0.5, -0.5]);
        assert_eq!(read(&loopback, 3, 3), vec![0.1, 0.1, 0.0, 0.0, 0.5, -0.5]);
    }

    #[test]
    fn channels_stay_interleaved() {
        let loopback = Loopback::new(4, 2);
        loopback.write(3, &[0.1, -0.1, 0.2, -0.2]); // wraps around the ring
        assert_eq!(read(&loopback, 3, 2), vec![0.1, -0.1, 0.2, -0.2]);
    }

    #[test]
    fn reset_forgets_everything() {
        let loopback = Loopback::new(4, 1);
        loopback.write(0, &[0.1]);
        loopback.reset();
        assert_eq!(read(&loopback, 0, 1), vec![0.0]);
    }
}
