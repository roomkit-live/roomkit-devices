//! Speaking into video calls: "RoomKit Microphone", a virtual input any application can pick.
//!
//! On macOS it comes from the RoomKit audio driver (`crates/roomkit-audio-driver`), installed
//! once with admin rights. What this library plays into the driver's hidden feed comes out of
//! the microphone. Linux uses a dedicated sink and remapped source. Windows uses
//! the RoomKit Audio driver or an installed virtual cable. With nothing playing,
//! the microphone is silent.
//!
//! A computer is one participant in a call: with a passthrough, the person's real microphone
//! is relayed into RoomKit Microphone too, so the call hears them and their assistant.

use std::time::Duration;

use crate::{AudioApp, Error, Result};

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use crate::feed::FeedPlayer as Platform;

/// Whose voice RoomKit Microphone carries besides what is written to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Passthrough {
    /// Only the assistant.
    #[default]
    Off,
    /// The default input device as the microphone opens (never RoomKit Microphone itself).
    DefaultInput,
    /// The input device with this UID (`InputDevice::uid`).
    Device(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrophoneConfig {
    /// How much audio `write` may queue ahead of the microphone — what `clear` drops when the
    /// assistant is interrupted.
    pub buffer_ms: u32,
    pub passthrough: Passthrough,
}

impl Default for MicrophoneConfig {
    fn default() -> Self {
        Self {
            buffer_ms: 1_000,
            passthrough: Passthrough::Off,
        }
    }
}

impl MicrophoneConfig {
    pub fn validate(&self) -> Result<()> {
        if !(10..=10_000).contains(&self.buffer_ms) {
            return Err(Error::InvalidConfig(format!(
                "buffer_ms {} is outside 10–10000",
                self.buffer_ms
            )));
        }
        Ok(())
    }
}

/// An input device a passthrough can relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub uid: String,
    pub name: String,
    pub channels: u16,
    pub sample_rate: u32,
    /// The system's default input right now.
    pub is_default: bool,
}

/// The input devices a passthrough can relay: every one but RoomKit's own.
pub fn list_input_devices() -> Result<Vec<InputDevice>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        crate::platform::list_input_devices()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(Error::Unsupported("a virtual microphone"))
    }
}

/// Whether the virtual microphone and its feed are available.
pub fn virtual_microphone_installed() -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        crate::platform::microphone::installed()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

/// RoomKit Microphone's name as the system shows it (in a call's device list, in PortAudio's),
/// read from the device itself; `None` without the driver. Match devices by it, never by a
/// copy of the name.
pub fn virtual_microphone_name() -> Result<Option<String>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        crate::platform::microphone::name()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(None)
    }
}

/// The processes recording from RoomKit Microphone right now: the calls it speaks into (a
/// browser's audio helper for a web call). Empty when no app has chosen it as its microphone.
pub fn list_virtual_microphone_apps() -> Result<Vec<AudioApp>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        crate::platform::microphone::apps()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(Error::Unsupported("a virtual microphone"))
    }
}

/// Plays audio into RoomKit Microphone.
///
/// `write` takes 16-bit PCM at any rate and converts it; it waits while `buffer_ms` of audio
/// is already queued, so audio generated faster than real time goes out at the speed it is
/// spoken. The real-time side never waits on a caller: it plays silence when nothing is queued.
pub struct VirtualMicrophone {
    inner: Platform,
}

impl VirtualMicrophone {
    /// Starts playing into the microphone, and relaying the passthrough's microphone.
    pub fn open(config: MicrophoneConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            inner: Platform::open(&config)?,
        })
    }

    /// Queues interleaved samples at `sample_rate`, then returns. Returns early, without error,
    /// when `clear` drops them.
    pub fn write(&self, samples: &[i16], sample_rate: u32, channels: u16) -> Result<()> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(Error::InvalidConfig(format!(
                "sample_rate {sample_rate} is outside 8000–192000 Hz"
            )));
        }
        self.inner.write(samples, sample_rate, channels)
    }

    /// Queues what the converter still holds of the last writes — up to 10 ms and the
    /// resampler's delay. Call it at the end of an utterance.
    pub fn flush(&self) -> Result<()> {
        self.inner.flush()
    }

    /// Drops everything queued and not yet played: the microphone falls silent at once.
    pub fn clear(&self) {
        self.inner.clear()
    }

    /// Audio queued and not yet played.
    pub fn queued(&self) -> Duration {
        self.inner.queued()
    }

    /// How often the microphone ran out in the middle of queued audio: writes came too late.
    pub fn underruns(&self) -> u64 {
        self.inner.underruns()
    }

    /// The relayed microphone's name, with a passthrough.
    pub fn passthrough_device(&self) -> Option<&str> {
        self.inner.passthrough()
    }

    /// Silences the relayed microphone — the person, not the assistant. A call's own mute
    /// button would silence both.
    pub fn set_passthrough_muted(&self, muted: bool) {
        self.inner.set_passthrough_muted(muted)
    }

    pub fn passthrough_muted(&self) -> bool {
        self.inner.passthrough_muted()
    }

    /// How often the relayed microphone's audio came late and the relay ran dry.
    pub fn passthrough_underflows(&self) -> u64 {
        self.inner.passthrough_underflows()
    }

    /// The rate and channel count the microphone runs at; writes are converted to it.
    pub fn device_format(&self) -> (u32, u16) {
        self.inner.format()
    }

    /// Stops playing into the microphone. A `write` waiting for room returns `Closed`.
    /// Idempotent.
    pub fn close(&self) {
        self.inner.close()
    }

    pub fn is_open(&self) -> bool {
        self.inner.is_open()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct Platform;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl Platform {
    fn open(_: &MicrophoneConfig) -> Result<Self> {
        Err(Error::Unsupported("a virtual microphone"))
    }
    fn passthrough(&self) -> Option<&str> {
        None
    }
    fn set_passthrough_muted(&self, _: bool) {}
    fn passthrough_muted(&self) -> bool {
        false
    }
    fn passthrough_underflows(&self) -> u64 {
        0
    }
    fn write(&self, _: &[i16], _: u32, _: u16) -> Result<()> {
        Err(Error::Closed)
    }
    fn flush(&self) -> Result<()> {
        Err(Error::Closed)
    }
    fn clear(&self) {}
    fn queued(&self) -> Duration {
        Duration::ZERO
    }
    fn underruns(&self) -> u64 {
        0
    }
    fn format(&self) -> (u32, u16) {
        (0, 0)
    }
    fn close(&self) {}
    fn is_open(&self) -> bool {
        false
    }
}
