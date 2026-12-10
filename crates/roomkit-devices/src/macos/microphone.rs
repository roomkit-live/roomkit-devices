//! Speaking through "RoomKit Microphone": this library plays into the driver's hidden feed
//! device (`roomkit-audio-driver`), and the driver plays the feed back as the microphone.
//!
//! The caller's thread converts (any rate and channel count to the feed's format) and queues
//! into a lock-free ring; Core Audio's real-time thread takes from the ring and nothing else.
//! `write` waits while the ring is full, so a voice generated faster than it is spoken goes out
//! at the speed it is spoken. `clear` drops what is queued: the assistant stops mid-sentence
//! when interrupted.
//!
//! With a passthrough, a real microphone is relayed too (`passthrough.rs`): the feed's IOProc
//! adds it to the assistant's voice, so the call hears the person and their assistant.

use std::mem::size_of;
use std::ptr::NonNull;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use objc2_core_audio::{AudioObjectID, kAudioObjectPropertyName, kAudioObjectPropertyScopeOutput};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
};
use rtrb::{Consumer, Producer, RingBuffer};

use super::hal::{IoProc, device_by_uid, get_string, global, stream_format};
use super::passthrough::{MicMix, Relay, resolve};
use super::processes;
use crate::convert::FrameConverter;
use crate::microphone::{MicrophoneConfig, Passthrough};
use crate::{AudioApp, Error, Result};

/// RoomKit Microphone's UIDs, as `roomkit-audio-driver` publishes them (`model.rs`): keep
/// them in step. Calls record from the microphone; this side plays into the feed.
const MIC_UID: &str = "com.roomkit.devices.microphone";
const FEED_UID: &str = "com.roomkit.devices.microphone.feed";
const WHAT: &str = "RoomKit Microphone";
/// How long `write` sleeps while the ring is full.
const POLL: Duration = Duration::from_millis(5);
/// A ring that does not drain for this long has no device behind it any more.
const STALL: Duration = Duration::from_secs(1);
/// Converted in chunks this long: what the converter may hold back until `flush`.
const CHUNK_MS: u32 = 10;

pub(crate) fn installed() -> bool {
    matches!(device_by_uid(FEED_UID), Ok(Some(_)))
}

/// The microphone's name as the system shows it, `None` without the driver.
pub(crate) fn name() -> Result<Option<String>> {
    match device_by_uid(MIC_UID)? {
        Some(device) => get_string(device, global(kAudioObjectPropertyName), "device name"),
        None => Ok(None),
    }
}

pub(crate) fn apps() -> Result<Vec<AudioApp>> {
    let device = device_by_uid(MIC_UID)?.ok_or(Error::NotInstalled(WHAT))?;
    processes::recording_from(device)
}

pub(crate) struct FeedPlayer {
    /// Serialises writers: one utterance at a time, in order.
    writing: Mutex<()>,
    state: Mutex<Writer>,
    shared: Arc<Shared>,
    running: Mutex<Option<Devices>>,
    format: (u32, u16),
    /// The relayed microphone's name.
    passthrough: Option<String>,
    muted: Arc<AtomicBool>,
    underflows: Arc<AtomicU64>,
}

/// What runs while the microphone is open. The feed's IOProc goes first: it mixes the relay.
struct Devices {
    _feed: IoProc,
    _relay: Option<Relay>,
}

/// What writers, `clear` and `close` share. Locked briefly: never while waiting for room.
struct Writer {
    producer: Producer<f32>,
    converter: Option<Converter>,
    /// Moves on every `clear`: a write that started before gives up what it still holds.
    generation: u64,
    /// Samples ever pushed into the ring.
    written: u64,
    /// Converted samples a write still holds, waiting for room.
    held: usize,
    closed: bool,
}

struct Converter {
    rate: u32,
    channels: u16,
    inner: FrameConverter,
}

/// Between the writers and the real-time thread.
struct Shared {
    /// The real-time thread drops what was queued before this many samples were written.
    discard_until: AtomicU64,
    /// Samples the real-time thread has taken (played or dropped).
    consumed: AtomicU64,
    /// An utterance is under way: written, neither flushed nor cleared. Running dry now is an
    /// underrun; at its end it is not.
    speaking: AtomicBool,
    underruns: AtomicU64,
}

impl FeedPlayer {
    pub(crate) fn open(config: &MicrophoneConfig) -> Result<Self> {
        let device = device_by_uid(FEED_UID)?.ok_or(Error::NotInstalled(WHAT))?;
        let format = feed_format(device)?;
        let (rate, channels) = (format.mSampleRate.round() as u32, format.mChannelsPerFrame);
        let capacity =
            (rate as usize * config.buffer_ms as usize / 1000).max(1) * channels as usize;
        let (producer, consumer) = RingBuffer::<f32>::new(capacity);
        let shared = Arc::new(Shared {
            discard_until: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            speaking: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        });
        let muted = Arc::new(AtomicBool::new(false));
        let underflows = Arc::new(AtomicU64::new(0));
        let source = match &config.passthrough {
            Passthrough::Off => None,
            Passthrough::DefaultInput => Some(resolve(None)?),
            Passthrough::Device(uid) => Some(resolve(Some(uid))?),
        };
        let (relay, mix, passthrough) = match source {
            None => (None, None, None),
            Some((input, name)) => {
                let (relay, mix) = Relay::start(
                    input,
                    (rate, channels as u16),
                    Arc::clone(&muted),
                    Arc::clone(&underflows),
                )?;
                (Some(relay), Some(mix), Some(name))
            }
        };
        let rt = RtState {
            consumer,
            channels: channels as usize,
            consumed: 0,
            playing: false,
            shared: Arc::clone(&shared),
            mic: mix,
        };
        // SAFETY: `io_proc_fn` reads its client as an `RtState`.
        let feed = unsafe { IoProc::start(device, rt, Some(io_proc_fn))? };
        Ok(Self {
            writing: Mutex::new(()),
            state: Mutex::new(Writer {
                producer,
                converter: None,
                generation: 0,
                written: 0,
                held: 0,
                closed: false,
            }),
            shared,
            running: Mutex::new(Some(Devices {
                _feed: feed,
                _relay: relay,
            })),
            format: (rate, channels as u16),
            passthrough,
            muted,
            underflows,
        })
    }

    /// The relayed microphone's name, when there is one.
    pub(crate) fn passthrough(&self) -> Option<&str> {
        self.passthrough.as_deref()
    }

    /// Silences the relayed microphone, not the assistant.
    pub(crate) fn set_passthrough_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub(crate) fn passthrough_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// How often the relayed microphone ran dry (its audio came late).
    pub(crate) fn passthrough_underflows(&self) -> u64 {
        self.underflows.load(Ordering::Relaxed)
    }

    /// Queues interleaved `s16` samples at `rate`; returns once all of it is queued — or
    /// dropped by `clear`.
    pub(crate) fn write(&self, samples: &[i16], rate: u32, channels: u16) -> Result<()> {
        if channels == 0 || !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(Error::InvalidConfig(format!(
                "{} samples do not make whole frames of {channels} channels",
                samples.len()
            )));
        }
        let _writing = lock(&self.writing);
        self.shared.speaking.store(true, Ordering::Release);
        let input: Vec<f32> = samples.iter().map(|s| f32::from(*s) / 32_768.0).collect();
        self.convert_and_queue(|format, state| {
            let converter = state.converter_for(format, rate, channels)?;
            let mut out = Vec::new();
            converter.push(&input, |chunk, _| out.extend_from_slice(chunk))?;
            Ok(out)
        })
    }

    /// Lets out what the converter still holds of the last write: the end of an utterance.
    pub(crate) fn flush(&self) -> Result<()> {
        let _writing = lock(&self.writing);
        self.shared.speaking.store(false, Ordering::Release);
        self.convert_and_queue(|_, state| {
            let mut out = Vec::new();
            if let Some(converter) = &mut state.converter {
                converter
                    .inner
                    .flush(|chunk, _| out.extend_from_slice(chunk))?;
            }
            Ok(out)
        })
    }

    /// Drops everything queued and not yet played.
    pub(crate) fn clear(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.converter = None;
        self.shared.speaking.store(false, Ordering::Release);
        self.shared
            .discard_until
            .store(state.written, Ordering::Release);
    }

    /// Converts under the lock, then queues with the lock taken only to push.
    fn convert_and_queue(
        &self,
        convert: impl FnOnce((u32, u16), &mut Writer) -> Result<Vec<f32>>,
    ) -> Result<()> {
        let (samples, generation) = {
            let mut state = self.state();
            if state.closed {
                return Err(Error::Closed);
            }
            (convert(self.format, &mut state)?, state.generation)
        };
        let channels = usize::from(self.format.1);
        let mut offset = 0;
        let mut progress = (self.shared.consumed.load(Ordering::Acquire), Instant::now());
        loop {
            {
                let mut state = self.state();
                if state.closed {
                    state.held = 0;
                    return Err(Error::Closed);
                }
                if state.generation != generation {
                    state.held = 0;
                    return Ok(());
                }
                let room = state.producer.slots().min(samples.len() - offset);
                let room = room - room % channels;
                if room > 0
                    && let Ok(chunk) = state.producer.write_chunk_uninit(room)
                {
                    chunk.fill_from_iter(samples[offset..offset + room].iter().copied());
                    offset += room;
                    state.written += room as u64;
                }
                state.held = samples.len() - offset;
                if offset == samples.len() {
                    return Ok(());
                }
            }
            let consumed = self.shared.consumed.load(Ordering::Acquire);
            if consumed != progress.0 {
                progress = (consumed, Instant::now());
            } else if progress.1.elapsed() > STALL {
                self.state().held = 0;
                return Err(Error::Stream(format!("{WHAT} stopped taking audio")));
            }
            thread::sleep(POLL);
        }
    }

    /// Audio queued and not yet played.
    pub(crate) fn queued(&self) -> Duration {
        let state = self.state();
        let in_ring = state
            .written
            .saturating_sub(self.shared.consumed.load(Ordering::Acquire));
        let samples = in_ring + state.held as u64;
        let (rate, channels) = self.format;
        Duration::from_secs_f64(samples as f64 / f64::from(channels) / f64::from(rate))
    }

    pub(crate) fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    pub(crate) fn format(&self) -> (u32, u16) {
        self.format
    }

    pub(crate) fn is_open(&self) -> bool {
        lock(&self.running).is_some()
    }

    /// Stops playing into the feed; a write waiting for room returns `Closed`. Idempotent.
    pub(crate) fn close(&self) {
        self.state().closed = true;
        let running = lock(&self.running).take();
        drop(running);
    }

    fn state(&self) -> MutexGuard<'_, Writer> {
        lock(&self.state)
    }
}

impl Drop for FeedPlayer {
    fn drop(&mut self) {
        self.close();
    }
}

impl Writer {
    /// The converter for this input format, made anew when the format changes or after a clear.
    fn converter_for(
        &mut self,
        (device_rate, device_channels): (u32, u16),
        rate: u32,
        channels: u16,
    ) -> Result<&mut FrameConverter> {
        let current = self
            .converter
            .take()
            .filter(|c| c.rate == rate && c.channels == channels);
        let converter = match current {
            Some(converter) => converter,
            None => Converter {
                rate,
                channels,
                inner: FrameConverter::new(
                    rate,
                    usize::from(channels),
                    device_rate,
                    usize::from(device_channels),
                    CHUNK_MS,
                )?,
            },
        };
        Ok(&mut self.converter.insert(converter).inner)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The feed's stream format: packed, interleaved `f32` is what the IOProc writes.
fn feed_format(device: AudioObjectID) -> Result<AudioStreamBasicDescription> {
    let format = stream_format(device, kAudioObjectPropertyScopeOutput)?
        .ok_or_else(|| Error::Stream(format!("{WHAT}'s feed has no output stream")))?;
    if format.mFormatID != kAudioFormatLinearPCM
        || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
        || format.mBitsPerChannel != 32
        || !(1..=2).contains(&format.mChannelsPerFrame)
        || format.mSampleRate < 1.0
    {
        return Err(Error::Stream(format!(
            "{WHAT}'s feed has an unexpected format ({} Hz, {} channels, flags {:#x})",
            format.mSampleRate, format.mChannelsPerFrame, format.mFormatFlags
        )));
    }
    Ok(format)
}

/// What the real-time thread owns. It copies, it never allocates, locks or waits.
struct RtState {
    consumer: Consumer<f32>,
    channels: usize,
    /// Samples taken so far (played or dropped); published as `Shared::consumed`.
    consumed: u64,
    /// The last call was filled to the end.
    playing: bool,
    shared: Arc<Shared>,
    /// The relayed microphone, added to the voice.
    mic: Option<MicMix>,
}

impl RtState {
    fn render(&mut self, out: &mut [f32]) {
        let discard = self
            .shared
            .discard_until
            .load(Ordering::Acquire)
            .saturating_sub(self.consumed);
        if discard > 0 {
            let n = (discard as usize).min(self.consumer.slots());
            if let Ok(chunk) = self.consumer.read_chunk(n) {
                chunk.commit_all();
                self.consumed += n as u64;
            }
        }
        let available = self.consumer.slots().min(out.len());
        let n = available - available % self.channels;
        if let Ok(chunk) = self.consumer.read_chunk(n) {
            let (head, tail) = chunk.as_slices();
            out[..head.len()].copy_from_slice(head);
            out[head.len()..n].copy_from_slice(tail);
            chunk.commit_all();
        }
        out[n..].fill(0.0);
        let dry = n < out.len();
        if dry && self.playing && self.shared.speaking.load(Ordering::Acquire) {
            self.shared.underruns.fetch_add(1, Ordering::Relaxed);
        }
        self.playing = !dry;
        self.consumed += n as u64;
        self.shared.consumed.store(self.consumed, Ordering::Release);
        if let Some(mic) = &mut self.mic {
            mic.mix_into(out);
        }
    }
}

unsafe extern "C-unwind" fn io_proc_fn(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut std::ffi::c_void,
) -> i32 {
    // SAFETY: `client` is the RtState registered with this IOProc, alive until it is destroyed;
    // only this thread touches it.
    let rt = unsafe { &mut *client.cast::<RtState>() };
    let list = output.as_ptr();
    // SAFETY: Core Audio passes a valid list of `mNumberBuffers` buffers.
    let buffers = unsafe {
        let count = (*list).mNumberBuffers as usize;
        slice::from_raw_parts_mut((*list).mBuffers.as_mut_ptr(), count)
    };
    // The feed has one stream, so one interleaved buffer; any other is left silent.
    for (i, buffer) in buffers.iter_mut().enumerate() {
        if buffer.mData.is_null() {
            continue;
        }
        let len = buffer.mDataByteSize as usize / size_of::<f32>();
        // SAFETY: Core Audio's buffer holds `mDataByteSize` bytes of `f32`.
        let out = unsafe { slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), len) };
        if i == 0 {
            rt.render(out);
        } else {
            out.fill(0.0);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(capacity: usize) -> (Producer<f32>, RtState) {
        let (producer, consumer) = RingBuffer::new(capacity);
        let shared = Arc::new(Shared {
            discard_until: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            speaking: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        });
        (
            producer,
            RtState {
                consumer,
                channels: 1,
                consumed: 0,
                playing: false,
                shared,
                mic: None,
            },
        )
    }

    #[test]
    fn renders_what_is_queued_then_silence() {
        let (mut producer, mut rt) = rt(8);
        for s in [0.1, 0.2, 0.3] {
            producer.push(s).unwrap();
        }
        let mut out = [9.0; 4];
        rt.render(&mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.0]);
        rt.render(&mut out);
        assert_eq!(out, [0.0; 4]);
        assert_eq!(rt.shared.consumed.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn running_dry_mid_utterance_is_an_underrun_its_end_is_not() {
        let (mut producer, mut rt) = rt(16);
        let underruns = |rt: &RtState| rt.shared.underruns.load(Ordering::Relaxed);
        let mut out = [0.0; 2];
        rt.shared.speaking.store(true, Ordering::Release);
        for _ in 0..3 {
            producer.push(0.5).unwrap();
        }
        rt.render(&mut out); // full
        rt.render(&mut out); // dry while speaking
        assert_eq!(underruns(&rt), 1);
        rt.render(&mut out); // still dry: the same underrun
        assert_eq!(underruns(&rt), 1);
        for _ in 0..3 {
            producer.push(0.5).unwrap();
        }
        rt.render(&mut out); // full
        rt.shared.speaking.store(false, Ordering::Release); // flushed
        rt.render(&mut out); // the end
        assert_eq!(underruns(&rt), 1);
    }

    #[test]
    fn a_clear_drops_only_what_came_before_it() {
        let (mut producer, mut rt) = rt(8);
        for s in [0.1, 0.2, 0.3] {
            producer.push(s).unwrap();
        }
        // Cleared after 3 samples were written; a new utterance follows before the next call.
        rt.shared.discard_until.store(3, Ordering::Release);
        producer.push(0.9).unwrap();
        let mut out = [9.0; 2];
        rt.render(&mut out);
        assert_eq!(out, [0.9, 0.0]);
        assert_eq!(rt.shared.consumed.load(Ordering::Relaxed), 4);
    }
}
