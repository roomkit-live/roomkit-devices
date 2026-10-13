//! Your own voice in RoomKit Microphone: a real microphone relayed into the feed beside the
//! assistant's voice. One computer is one participant in a call, so the call hears both.
//!
//! The microphone's IOProc copies into a ring; a worker converts to the feed's format; the
//! feed's IOProc mixes (`MicMix`). The two devices run on different clocks — the microphone's
//! crystal, the driver's host clock — so the mix keeps about `TARGET_MS` queued, and when the
//! average strays from it takes one frame more or one less in a callback. Two clocks differ by
//! ~100 ppm; a single frame now and then corrects that and is not heard in speech.

use std::mem::size_of;
use std::ptr::NonNull;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use objc2_core_audio::{
    AudioObjectID, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeInput,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioTimeStamp, kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};
use rtrb::{Consumer, Producer, RingBuffer};

use super::hal::{IoProc, SYSTEM_OBJECT, get, get_list, get_string, global, stream_format};
use crate::convert::FrameConverter;
use crate::microphone::InputDevice;
use crate::{Error, Result};

/// RoomKit's own devices (`roomkit-audio-driver`'s `model.rs`): never a passthrough source.
const OWN_UIDS: [&str; 2] = [
    "com.roomkit.devices.microphone",
    "com.roomkit.devices.microphone.feed",
];
/// What the mix keeps queued: latency added to your voice, room for the microphone's bursts.
const TARGET_MS: u32 = 30;
/// How far the average may stray from the target before a frame is skipped or repeated.
const TOLERANCE_MS: u32 = 5;
/// Beyond the target by this much (a hiccup, a late start), the excess is dropped at once.
const EXCESS_MS: u32 = 60;
const RING_MS: u32 = 500;
const POLL: Duration = Duration::from_millis(2);
const CHUNK_MS: u32 = 5;

/// Every input device but RoomKit's own.
pub(crate) fn list_input_devices() -> Result<Vec<InputDevice>> {
    // SAFETY: the property is a list of AudioObjectIDs.
    let devices: Vec<AudioObjectID> = unsafe {
        get_list(
            SYSTEM_OBJECT,
            global(kAudioHardwarePropertyDevices),
            "devices",
        )?
    };
    let default = default_input().ok().flatten();
    let mut inputs = Vec::new();
    for device in devices {
        let Ok(Some(format)) = stream_format(device, kAudioObjectPropertyScopeInput) else {
            continue;
        };
        let Ok(Some(uid)) = get_string(device, global(kAudioDevicePropertyDeviceUID), "uid") else {
            continue;
        };
        if OWN_UIDS.contains(&uid.as_str()) {
            continue;
        }
        let name = get_string(device, global(kAudioObjectPropertyName), "name")
            .ok()
            .flatten()
            .unwrap_or_default();
        // SAFETY: the property is a Float64.
        let rate: f64 = unsafe {
            get(
                device,
                global(kAudioDevicePropertyNominalSampleRate),
                "sample rate",
            )
        }
        .unwrap_or(format.mSampleRate);
        inputs.push(InputDevice {
            uid,
            name,
            channels: format.mChannelsPerFrame as u16,
            sample_rate: rate.round() as u32,
            is_default: default == Some(device),
        });
    }
    Ok(inputs)
}

fn default_input() -> Result<Option<AudioObjectID>> {
    // SAFETY: the property is an AudioObjectID.
    let device: AudioObjectID = unsafe {
        get(
            SYSTEM_OBJECT,
            global(kAudioHardwarePropertyDefaultInputDevice),
            "default input",
        )?
    };
    Ok((device != 0).then_some(device))
}

/// The device to relay: `uid`, or the default input. Never RoomKit Microphone itself, which
/// would play itself back.
pub(crate) fn resolve(uid: Option<&str>) -> Result<(AudioObjectID, String)> {
    let device = match uid {
        Some(uid) => super::hal::device_by_uid(uid)?
            .ok_or_else(|| Error::InvalidConfig(format!("no input device has the UID {uid}")))?,
        None => default_input()?
            .ok_or_else(|| Error::InvalidConfig("this computer has no input device".into()))?,
    };
    let uid = get_string(device, global(kAudioDevicePropertyDeviceUID), "uid")?.unwrap_or_default();
    if OWN_UIDS.contains(&uid.as_str()) {
        return Err(Error::InvalidConfig(
            "RoomKit Microphone cannot relay itself: choose your real microphone \
             (it is the default input now)"
                .into(),
        ));
    }
    let name = get_string(device, global(kAudioObjectPropertyName), "name")?.unwrap_or(uid);
    Ok((device, name))
}

/// A running relay: the microphone's IOProc and the worker converting its audio.
pub(crate) struct Relay {
    input: Option<IoProc>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Relay {
    /// Starts relaying `device`, converted to the feed's format. The returned mix goes to the
    /// feed's IOProc; `muted` silences the relay without stopping it.
    pub(crate) fn start(
        device: AudioObjectID,
        (feed_rate, feed_channels): (u32, u16),
        muted: Arc<AtomicBool>,
        underflows: Arc<AtomicU64>,
    ) -> Result<(Self, MicMix)> {
        let format = stream_format(device, kAudioObjectPropertyScopeInput)?
            .ok_or_else(|| Error::InvalidConfig("this device has no input".into()))?;
        if format.mFormatID != kAudioFormatLinearPCM
            || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || format.mBitsPerChannel != 32
            || format.mChannelsPerFrame == 0
        {
            return Err(Error::Stream(format!(
                "the microphone delivers an unexpected format (flags {:#x}, {} bits)",
                format.mFormatFlags, format.mBitsPerChannel
            )));
        }
        let (rate, channels) = (
            format.mSampleRate.round() as u32,
            format.mChannelsPerFrame as usize,
        );
        let feed_channels = usize::from(feed_channels);
        let converter = FrameConverter::new(rate, channels, feed_rate, feed_channels, CHUNK_MS)?;
        let (raw_tx, raw_rx) = RingBuffer::<f32>::new(ring_len(rate, channels));
        let (mix_tx, mix_rx) = RingBuffer::<f32>::new(ring_len(feed_rate, feed_channels));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            raw: raw_rx,
            mix: mix_tx,
            converter,
            stop: Arc::clone(&stop),
        };
        let mut relay = Self {
            input: None,
            stop,
            worker: Some(
                thread::Builder::new()
                    .name("roomkit-devices-passthrough".into())
                    .spawn(move || worker.run())
                    .map_err(|e| {
                        Error::Stream(format!("cannot start the passthrough thread: {e}"))
                    })?,
            ),
        };
        // On failure, dropping `relay` stops the worker.
        // SAFETY: `on_input` reads its client as an `InputRt`.
        relay.input = Some(unsafe {
            IoProc::start(
                device,
                InputRt {
                    raw: raw_tx,
                    channels,
                },
                Some(on_input),
            )?
        });
        let mix = MicMix::new(mix_rx, feed_rate, feed_channels, muted, underflows);
        Ok((relay, mix))
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        // The microphone's IOProc first, then the worker it feeds.
        drop(self.input.take());
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn ring_len(rate: u32, channels: usize) -> usize {
    (rate * RING_MS / 1000) as usize * channels
}

/// What the microphone's real-time thread owns: it copies, nothing else.
struct InputRt {
    raw: Producer<f32>,
    channels: usize,
}

unsafe extern "C-unwind" fn on_input(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut std::ffi::c_void,
) -> i32 {
    // SAFETY: `client` is the InputRt registered with this IOProc, alive until it is
    // destroyed; only this thread touches it.
    let rt = unsafe { &mut *client.cast::<InputRt>() };
    let list = input.as_ptr();
    // SAFETY: Core Audio passes a valid list; the first stream's buffer is interleaved.
    let Some(buffer) = (unsafe {
        slice::from_raw_parts((*list).mBuffers.as_ptr(), (*list).mNumberBuffers as usize)
    })
    .first() else {
        return 0;
    };
    if buffer.mData.is_null() || buffer.mNumberChannels as usize != rt.channels {
        return 0;
    }
    let len = buffer.mDataByteSize as usize / size_of::<f32>();
    // SAFETY: the buffer holds `mDataByteSize` bytes of `f32`.
    let samples = unsafe { slice::from_raw_parts(buffer.mData.cast::<f32>(), len) };
    // A worker that fell behind loses this buffer; the mix rides it out.
    if rt.raw.slots() >= len
        && let Ok(chunk) = rt.raw.write_chunk_uninit(len)
    {
        chunk.fill_from_iter(samples.iter().copied());
    }
    0
}

/// The worker: the microphone's format to the feed's.
struct Worker {
    raw: Consumer<f32>,
    mix: Producer<f32>,
    converter: FrameConverter,
    stop: Arc<AtomicBool>,
}

impl Worker {
    fn run(mut self) {
        let mut buf = Vec::new();
        while !self.stop.load(Ordering::Acquire) {
            let available = self.raw.slots();
            if let Ok(chunk) = self.raw.read_chunk(available) {
                let (head, tail) = chunk.as_slices();
                buf.clear();
                buf.extend_from_slice(head);
                buf.extend_from_slice(tail);
                chunk.commit_all();
                let mix = &mut self.mix;
                let converted = self.converter.push(&buf, |samples, _| {
                    // The feed not taking (stopped, stalled): drop rather than queue stale audio.
                    if mix.slots() >= samples.len()
                        && let Ok(out) = mix.write_chunk_uninit(samples.len())
                    {
                        out.fill_from_iter(samples.iter().copied());
                    }
                });
                if converted.is_err() {
                    return;
                }
            }
            thread::park_timeout(POLL);
        }
    }
}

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
    fn new(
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
