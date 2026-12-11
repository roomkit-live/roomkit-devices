use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{AudioFrame, Error, Result};

/// Finished frames between the device's worker thread and its reader.
///
/// Bounded: a reader that falls behind loses the oldest frames, never the newest — for a live
/// conversation, late audio is worth less than current audio. The reader learns how many were
/// lost through `dropped()`.
pub(crate) struct FrameQueue {
    state: Mutex<State>,
    ready: Condvar,
    capacity: usize,
}

struct State {
    frames: VecDeque<AudioFrame>,
    dropped: u64,
    closed: bool,
    failure: Option<String>,
}

impl FrameQueue {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                frames: VecDeque::with_capacity(capacity),
                dropped: 0,
                closed: false,
                failure: None,
            }),
            ready: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn push(&self, frame: AudioFrame) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        if state.frames.len() == self.capacity {
            state.frames.pop_front();
            state.dropped += 1;
        }
        state.frames.push_back(frame);
        drop(state);
        self.ready.notify_one();
    }

    /// The next frame; `Ok(None)` when `timeout` passes first (`None` waits as long as it
    /// takes). Once closed, the frames still queued are returned before `Closed` — or the
    /// reason the device failed.
    pub(crate) fn pop(&self, timeout: Option<Duration>) -> Result<Option<AudioFrame>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut state = self.lock();
        loop {
            if let Some(frame) = state.frames.pop_front() {
                return Ok(Some(frame));
            }
            if state.closed {
                return Err(match &state.failure {
                    Some(reason) => Error::Stream(reason.clone()),
                    None => Error::Closed,
                });
            }
            state = match deadline {
                None => self.ready.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    self.ready
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }

    /// No more frames will come: wakes every reader. `failure` says why, when the device did not
    /// stop because it was asked to.
    pub(crate) fn close(&self, failure: Option<String>) {
        let mut state = self.lock();
        state.closed = true;
        if state.failure.is_none() {
            state.failure = failure;
        }
        drop(state);
        self.ready.notify_all();
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A reader that panicked holding the lock leaves consistent state: keep going.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn frame(n: i16) -> AudioFrame {
        AudioFrame {
            audio_source: crate::AudioSource::ApplicationOutput,
            samples: vec![n],
            sample_rate: 16_000,
            channels: 1,
            timestamp_ns: 0,
        }
    }

    #[test]
    fn full_queue_drops_the_oldest() {
        let queue = FrameQueue::new(2);
        for n in 0..4 {
            queue.push(frame(n));
        }
        assert_eq!(queue.dropped(), 2);
        assert_eq!(queue.pop(None).unwrap().unwrap().samples, vec![2]);
        assert_eq!(queue.pop(None).unwrap().unwrap().samples, vec![3]);
    }

    #[test]
    fn times_out_empty() {
        let queue = FrameQueue::new(2);
        assert!(queue.pop(Some(Duration::from_millis(5))).unwrap().is_none());
    }

    #[test]
    fn close_drains_then_reports() {
        let queue = FrameQueue::new(4);
        queue.push(frame(1));
        queue.close(None);
        queue.push(frame(2));
        assert_eq!(queue.pop(None).unwrap().unwrap().samples, vec![1]);
        assert!(matches!(queue.pop(None), Err(Error::Closed)));
    }

    #[test]
    fn failure_reaches_the_reader() {
        let queue = FrameQueue::new(4);
        queue.close(Some("device lost".into()));
        assert!(matches!(queue.pop(None), Err(Error::Stream(r)) if r == "device lost"));
    }

    #[test]
    fn close_wakes_a_blocked_reader() {
        let queue = Arc::new(FrameQueue::new(4));
        let reader = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.pop(None))
        };
        thread::sleep(Duration::from_millis(20));
        queue.close(None);
        assert!(matches!(reader.join().unwrap(), Err(Error::Closed)));
    }
}
