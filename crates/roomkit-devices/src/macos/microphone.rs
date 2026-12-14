//! Speaking through "RoomKit Microphone": this library plays into the driver's hidden feed
//! device (`roomkit-audio-driver`), and the driver plays the feed back as the microphone.

use super::hal::{IoProc, device_by_uid, get_string, global, stream_format};
use super::passthrough::{Relay, resolve};
use super::processes;
use crate::feed::{FeedPlayer, RtState};
use crate::microphone::{MicrophoneConfig, Passthrough};
use crate::{AudioApp, Error, Result};
use objc2_core_audio::{AudioObjectID, kAudioObjectPropertyName, kAudioObjectPropertyScopeOutput};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
};
use std::mem::size_of;
use std::ptr::NonNull;
use std::slice;

/// RoomKit Microphone's UIDs, as `roomkit-audio-driver` publishes them (`model.rs`): keep
/// them in step. Calls record from the microphone; this side plays into the feed.
const MIC_UID: &str = "com.roomkit.devices.microphone";
const FEED_UID: &str = "com.roomkit.devices.microphone.feed";
const WHAT: &str = "RoomKit Microphone";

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

/// What runs while the microphone is open. The feed's IOProc goes first: it mixes the relay.
pub(crate) struct Devices {
    _feed: IoProc,
    _relay: Option<Relay>,
}

impl FeedPlayer {
    pub(crate) fn open(config: &MicrophoneConfig) -> Result<Self> {
        let device = device_by_uid(FEED_UID)?.ok_or(Error::NotInstalled(WHAT))?;
        let format = feed_format(device)?;
        let rate = format.mSampleRate.round() as u32;
        let channels = format.mChannelsPerFrame as u16;
        Self::start(config, (rate, channels), |mut rt, muted, underflows| {
            let source = match &config.passthrough {
                Passthrough::Off => None,
                Passthrough::DefaultInput => Some(resolve(None)?),
                Passthrough::Device(uid) => Some(resolve(Some(uid))?),
            };
            let (relay, mix, passthrough) = match source {
                None => (None, None, None),
                Some((input, name)) => {
                    let (relay, mix) = Relay::start(input, (rate, channels), muted, underflows)?;
                    (Some(relay), Some(mix), Some(name))
                }
            };
            rt.mic = mix;
            // SAFETY: `io_proc_fn` reads its client as an `RtState`.
            let feed = unsafe { IoProc::start(device, rt, Some(io_proc_fn))? };
            Ok((
                Devices {
                    _feed: feed,
                    _relay: relay,
                },
                passthrough,
            ))
        })
    }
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
