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
use crate::mix::MicMix;
use crate::{Error, Result};

/// RoomKit's own devices (`roomkit-audio-driver`'s `model.rs`): never a passthrough source.
const OWN_UIDS: [&str; 2] = [
    "com.roomkit.devices.microphone",
    "com.roomkit.devices.microphone.feed",
];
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
            "choose a local input device other than RoomKit Microphone".into(),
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
