//! Relay a real microphone into the virtual feed, compensating for clock drift.
use rtrb::Consumer;
#[cfg(test)]
use rtrb::{Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What the mix keeps queued: latency added to your voice, room for the microphone's bursts.
const TARGET_MS: u32 = 30;
/// How far the average may stray from the target before a frame is skipped or repeated.
const TOLERANCE_MS: u32 = 5;
/// Beyond the target by this much (a hiccup, a late start), the excess is dropped at once.
const EXCESS_MS: u32 = 60;
/// The feed's side of the relay: adds the microphone to what the feed plays. Real-time safe.
pub(crate) struct MicMix {
    ring: Consumer<f32>,
    channels: usize,
    /// In frames.
    target: usize,
    tolerance: usize,
    excess: usize,
    /// Waiting for `target` frames before playing: at the start, after running dry.
    primed: bool,
    /// Frames queued, smoothed over about half a second of callbacks.
    average: f32,
    muted: Arc<AtomicBool>,
    underflows: Arc<AtomicU64>,
}

impl MicMix {
    pub(crate) fn new(
        ring: Consumer<f32>,
        rate: u32,
        channels: usize,
        muted: Arc<AtomicBool>,
        underflows: Arc<AtomicU64>,
    ) -> Self {
        let frames = |ms: u32| (rate * ms / 1000) as usize;
        Self {
            ring,
            channels,
            target: frames(TARGET_MS),
            tolerance: frames(TOLERANCE_MS),
            excess: frames(EXCESS_MS),
            primed: false,
            average: 0.0,
            muted,
            underflows,
        }
    }

    /// Adds the microphone's next frames to `out` (interleaved, the feed's channels).
    pub(crate) fn mix_into(&mut self, out: &mut [f32]) {
        let ch = self.channels;
        let needed = out.len() / ch;
        let mut queued = self.ring.slots() / ch;
        if queued > self.target + self.excess || (!self.primed && queued > self.target) {
            // A late start or a hiccup: skip to the target at once rather than lag behind.
            self.skip(queued - self.target);
            queued = self.target;
            self.average = queued as f32;
        }
        if !self.primed {
            if queued < self.target {
                return;
            }
            self.primed = true;
            self.average = queued as f32;
        }
        if queued < needed {
            // Ran dry: what there is, then rebuild the cushion.
            self.add(out, queued, queued);
            self.primed = false;
            self.underflows.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.average += (queued as f32 - self.average) * 0.02;
        let mut take = needed;
        if needed > 1 {
            if self.average > (self.target + self.tolerance) as f32 && queued > needed {
                take += 1;
            } else if self.average < self.target.saturating_sub(self.tolerance) as f32 {
                take -= 1;
            }
        }
        self.add(out, take, needed);
    }

    /// Takes `take` frames from the ring and adds them over `frames` output frames: one skipped
    /// or repeated when the two differ.
    fn add(&mut self, out: &mut [f32], take: usize, frames: usize) {
        let ch = self.channels;
        let Ok(chunk) = self.ring.read_chunk(take * ch) else {
            return;
        };
        if take > 0 && !self.muted.load(Ordering::Relaxed) {
            let (head, tail) = chunk.as_slices();
            for i in 0..frames {
                let src = if take == frames { i } else { i * take / frames };
                for c in 0..ch {
                    let k = src * ch + c;
                    let sample = if k < head.len() {
                        head[k]
                    } else {
                        tail[k - head.len()]
                    };
                    let mixed = &mut out[i * ch + c];
                    *mixed = (*mixed + sample).clamp(-1.0, 1.0);
                }
            }
        }
        chunk.commit_all();
    }

    fn skip(&mut self, frames: usize) {
        if let Ok(chunk) = self.ring.read_chunk(frames * self.channels) {
            chunk.commit_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz, mono: target 30 frames, tolerance 5, excess 60.
    fn mix() -> (Producer<f32>, MicMix, Arc<AtomicBool>) {
        let (tx, rx) = RingBuffer::new(1_000);
        let muted = Arc::new(AtomicBool::new(false));
        let mix = MicMix::new(
            rx,
            1_000,
            1,
            Arc::clone(&muted),
            Arc::new(AtomicU64::new(0)),
        );
        (tx, mix, muted)
    }

    fn push(tx: &mut Producer<f32>, frames: usize, value: f32) {
        for _ in 0..frames {
            tx.push(value).unwrap();
        }
    }

    #[test]
    fn waits_for_the_cushion_then_adds_to_the_voice() {
        let (mut tx, mut mix, _) = mix();
        push(&mut tx, 20, 0.25);
        let mut out = [0.5; 10];
        mix.mix_into(&mut out);
        assert_eq!(out, [0.5; 10]); // 20 < 30 queued: not yet
        push(&mut tx, 10, 0.25);
        mix.mix_into(&mut out);
        assert_eq!(out, [0.75; 10]);
        assert_eq!(mix.ring.slots(), 20);
    }

    #[test]
    fn muted_still_takes_its_frames() {
        let (mut tx, mut mix, muted) = mix();
        muted.store(true, Ordering::Relaxed);
        push(&mut tx, 30, 0.25);
        let mut out = [0.0; 10];
        mix.mix_into(&mut out);
        assert_eq!(out, [0.0; 10]);
        assert_eq!(mix.ring.slots(), 20);
    }

    #[test]
    fn a_late_start_skips_to_the_target() {
        let (mut tx, mut mix, _) = mix();
        push(&mut tx, 200, 0.1);
        let mut out = [0.0; 10];
        mix.mix_into(&mut out);
        assert_eq!(mix.ring.slots(), 20); // 30 kept, 10 played
    }

    #[test]
    fn a_fast_microphone_loses_a_frame_now_and_then() {
        let (mut tx, mut mix, _) = mix();
        push(&mut tx, 30, 0.1);
        let mut out = [0.0; 10];
        // The microphone delivers one frame more every tenth callback: 200 extra in all,
        // which would pile up without correction.
        for i in 0..2_000 {
            push(&mut tx, 10 + usize::from(i % 10 == 0), 0.1);
            mix.mix_into(&mut out);
        }
        let queued = mix.ring.slots();
        assert!(queued < 30 + 5 + 10, "queued {queued}");
        assert_eq!(mix.underflows.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_slow_microphone_repeats_a_frame_now_and_then() {
        let (mut tx, mut mix, _) = mix();
        push(&mut tx, 40, 0.1);
        let mut out = [0.0; 10];
        for i in 0..2_000 {
            push(&mut tx, 10 - usize::from(i % 10 == 0), 0.1);
            mix.mix_into(&mut out);
        }
        let queued = mix.ring.slots();
        assert!(queued > 30 - 5 - 10, "queued {queued}");
        assert_eq!(mix.underflows.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn running_dry_plays_what_is_left_and_primes_again() {
        let (mut tx, mut mix, _) = mix();
        push(&mut tx, 30, 0.1);
        let mut out = [0.0; 10];
        mix.mix_into(&mut out);
        mix.mix_into(&mut out);
        // 10 left for 14 needed.
        let mut out = [0.0; 14];
        mix.mix_into(&mut out);
        assert_eq!(&out[..10], &[0.1; 10]);
        assert_eq!(&out[10..], &[0.0; 4]);
        assert_eq!(mix.underflows.load(Ordering::Relaxed), 1);
        assert!(!mix.primed);
    }
}
