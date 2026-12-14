//! Mix only the selected playback streams. Keep a continuous timeline through
//! quiet gaps, even when the OS sends no packets or an app has yet to start.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{RATE, REFRESH, Selection, Source, Worker, lock, resolve};
use crate::convert::{FrameConverter, output_time_ns, to_i16};
use crate::platform::{Recorder, Session, monotonic_ns};
use crate::queue::FrameQueue;
use crate::{AudioFrame, CaptureConfig, CaptureTarget, Result};

pub(crate) struct Capture {
    worker: Mutex<Option<Worker>>,
    shared: Arc<Shared>,
    channels: u16,
}

struct Shared {
    queue: FrameQueue,
    running: AtomicBool,
    matched: Mutex<Vec<i32>>,
    overruns: AtomicU64,
}

impl Capture {
    pub(crate) fn start(config: CaptureConfig) -> Result<Self> {
        let channels = config.channels;
        let shared = Arc::new(Shared {
            queue: FrameQueue::new(config.queue_capacity()),
            running: AtomicBool::new(true),
            matched: Mutex::default(),
            overruns: AtomicU64::new(0),
        });
        let mixer = shared.clone();
        let end = shared.clone();
        let (worker, ()) = Worker::start(
            "roomkit-capture",
            move || Ok((Mixer::open(config, mixer)?, ())),
            Mixer::poll,
            move |error| {
                end.running.store(false, Ordering::Release);
                end.queue.close(error);
            },
        )?;
        Ok(Self {
            worker: Mutex::new(Some(worker)),
            shared,
            channels,
        })
    }

    pub(crate) fn read(&self, timeout: Option<Duration>) -> Result<Option<AudioFrame>> {
        self.shared.queue.pop(timeout)
    }
    pub(crate) fn stop(&self) {
        drop(lock(&self.worker).take());
    }
    pub(crate) fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }
    pub(crate) fn source_format(&self) -> (u32, u16) {
        (RATE, self.channels)
    }
    pub(crate) fn matched_pids(&self) -> Vec<i32> {
        lock(&self.shared.matched).clone()
    }
    pub(crate) fn dropped_frames(&self) -> u64 {
        self.shared.queue.dropped()
    }
    pub(crate) fn overruns(&self) -> u64 {
        self.shared.overruns.load(Ordering::Relaxed)
    }
}

struct Track {
    recorder: Recorder,
    pending: VecDeque<f32>,
}

// Native streams must be dropped before the session they belong to.
struct Mixer {
    tracks: HashMap<Source, Track>,
    session: Session,
    shared: Arc<Shared>,
    config: CaptureConfig,
    converter: FrameConverter,
    refresh: Instant,
    start_ns: u64,
    fed: u64,
    mix: Vec<f32>,
}

impl Mixer {
    fn open(config: CaptureConfig, shared: Arc<Shared>) -> Result<Self> {
        let channels = usize::from(config.channels);
        let converter = FrameConverter::new(
            RATE,
            channels,
            config.sample_rate,
            channels,
            config.frame_ms,
        )?;
        let mut mixer = Self {
            tracks: HashMap::new(),
            session: Session::connect()?,
            shared,
            config,
            converter,
            refresh: Instant::now(),
            start_ns: 0,
            fed: 0,
            mix: Vec::new(),
        };
        mixer.refresh()?;
        mixer.start_ns = monotonic_ns()?;
        Ok(mixer)
    }

    fn refresh(&mut self) -> Result<()> {
        let selection = match &self.config.target {
            CaptureTarget::Microphone { device_uid } => {
                let input = resolve(&mut self.session, device_uid.as_deref())?;
                Selection {
                    sources: vec![Source::Input(input.uid)],
                    matched: Vec::new(),
                }
            }
            target => self.session.select(target)?,
        };
        self.tracks.retain(|key, _| selection.sources.contains(key));
        for key in selection.sources {
            if self.tracks.contains_key(&key) {
                continue;
            }
            let recorder = match self.session.record(&key, self.config.channels) {
                Ok(recorder) => recorder,
                // Playback can end between enumeration and opening the monitor.
                Err(_)
                    if matches!(key, Source::Output(_))
                        && !self
                            .session
                            .select(&self.config.target)?
                            .sources
                            .contains(&key) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            self.tracks.insert(
                key,
                Track {
                    recorder,
                    pending: VecDeque::new(),
                },
            );
        }
        *lock(&self.shared.matched) = selection.matched;
        self.refresh = Instant::now() + REFRESH;
        Ok(())
    }

    fn poll(&mut self) -> Result<()> {
        self.session.pump()?;
        if !matches!(self.config.target, CaptureTarget::Microphone { .. })
            && Instant::now() >= self.refresh
        {
            self.refresh()?;
        }
        let ch = usize::from(self.config.channels);
        let mut ended = false;
        self.tracks.retain(|key, track| {
            let gone = matches!(key, Source::Output(_)) && track.recorder.ended();
            ended |= gone;
            !gone
        });
        if ended {
            self.refresh = Instant::now();
        }
        for track in self.tracks.values_mut() {
            track.recorder.drain(&mut track.pending)?;
        }

        // Leave 20 ms for scheduling jitter. Cap catch-up after a suspended
        // machine so the worker cannot fill the queue with hours of silence.
        let elapsed = monotonic_ns()?.saturating_sub(self.start_ns);
        let due = elapsed.saturating_sub(20_000_000) / 1_000_000 * u64::from(RATE / 1000);
        let count = due.saturating_sub(self.fed);
        if count < u64::from(RATE / 200) {
            return Ok(());
        }
        const MAX: usize = RATE as usize / 5;
        let frames = count.min(MAX as u64) as usize;
        let skipped = count - frames as u64;
        if skipped != 0 {
            self.start_ns += skipped / u64::from(RATE / 1000) * 1_000_000;
            self.shared.overruns.fetch_add(skipped, Ordering::Relaxed);
        }
        self.mix.clear();
        self.mix.resize(frames * ch, 0.0);
        for track in self.tracks.values_mut() {
            let lost = mix_into(&mut track.pending, &mut self.mix, MAX * ch);
            self.shared
                .overruns
                .fetch_add((lost / ch) as u64, Ordering::Relaxed);
        }
        let delay = self.converter.delay_frames();
        let (src, dst) = (self.converter.src_rate(), self.converter.dst_rate());
        self.converter.push(&self.mix, |samples, index| {
            self.shared.queue.push(AudioFrame {
                audio_source: self.config.target.audio_source(),
                samples: to_i16(samples),
                sample_rate: dst,
                channels: self.config.channels,
                timestamp_ns: output_time_ns(index, delay, src, dst, 0, self.start_ns),
            });
        })?;
        self.fed += frames as u64;
        Ok(())
    }
}

fn mix_into(input: &mut VecDeque<f32>, out: &mut [f32], limit: usize) -> usize {
    let lost = input.len().saturating_sub(limit);
    input.drain(..lost);
    let take = input.len().min(out.len());
    for (dst, sample) in out.iter_mut().zip(input.drain(..take)) {
        *dst += sample;
    }
    lost
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_silence_and_slow_readers() {
        let mut samples = VecDeque::from([0.8, 0.3, 0.4, 0.2]);
        let mut out = [0.0; 2];
        assert_eq!(mix_into(&mut samples, &mut out, 3), 1);
        mix_into(&mut VecDeque::from([0.5]), &mut out, 3);
        assert_eq!(out, [0.8, 0.4]);
        assert_eq!(samples, [0.2]);
    }
}
