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
    /// First frame time of the feed's current run, `NONE` until it writes.
    from: AtomicI64,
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
            from: AtomicI64::new(NONE),
            to: AtomicI64::new(NONE),
        }
    }

    /// Forgets everything: a new timeline is starting.
    pub(crate) fn reset(&self) {
        for sample in &self.ring {
            sample.store(0, Ordering::Relaxed);
        }
        self.feed_started();
    }

    /// The feed starts a new run: what an earlier run left unread must not come out.
    pub(crate) fn feed_started(&self) {
        self.from.store(NONE, Ordering::Release);
        self.to.store(NONE, Ordering::Release);
    }

    /// The feed's audio for the frames from `time` (interleaved).
    pub(crate) fn write(&self, time: i64, samples: &[f32]) {
        let frames = (samples.len() / self.channels) as i64;
        if frames == 0 {
            return;
        }
        if self.from.load(Ordering::Acquire) == NONE {
            self.from.store(time, Ordering::Release);
        }
        for (i, frame) in samples.chunks_exact(self.channels).enumerate() {
            let base = self.slot(time + i as i64);
            for (c, s) in frame.iter().enumerate() {
                self.ring[base + c].store(s.to_bits(), Ordering::Relaxed);
            }
        }
        let end = time + frames;
        if self.to.load(Ordering::Acquire) < end {
            self.to.store(end, Ordering::Release);
        }
    }

    /// The microphone's audio for the frames from `time` (interleaved): what the feed wrote for
    /// them, silence for frames it did not write in its current run.
    pub(crate) fn read(&self, time: i64, out: &mut [f32]) {
        let (from, to) = (
            self.from.load(Ordering::Acquire),
            self.to.load(Ordering::Acquire),
        );
        let first = from.max(to.saturating_sub(self.frames));
        for (i, frame) in out.chunks_exact_mut(self.channels).enumerate() {
            let t = time + i as i64;
            if from == NONE || t < first || t >= to {
                frame.fill(0.0);
                continue;
            }
            let base = self.slot(t);
            for (c, s) in frame.iter_mut().enumerate() {
                *s = f32::from_bits(self.ring[base + c].swap(0, Ordering::Relaxed));
            }
        }
    }

    fn slot(&self, time: i64) -> usize {
        time.rem_euclid(self.frames) as usize * self.channels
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
        loopback.feed_started();
        loopback.write(4, &[0.7]);
        assert_eq!(read(&loopback, 0, 5), vec![0.0, 0.0, 0.0, 0.0, 0.7]);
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
