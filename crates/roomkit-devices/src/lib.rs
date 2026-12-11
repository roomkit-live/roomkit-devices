//! Desktop devices for an AI assistant: hear an application, speak through a virtual
//! microphone, show through a virtual camera — one core for every OS, with a Python binding.
//!
//! macOS first. Today: hearing what applications play (Core Audio process taps, macOS 14.2+)
//! and speaking through RoomKit Microphone (the RoomKit audio driver).

mod capture;
mod convert;
mod error;
mod frame;
mod microphone;
mod queue;

#[cfg(target_os = "macos")]
mod macos;

pub use capture::{
    AudioApp, AudioCapture, AudioCapture as AppAudioCapture, CaptureConfig, CaptureTarget,
    Permission, audio_capture_permission, list_audio_apps,
};
pub use error::{Error, Result};
pub use frame::{AudioFrame, AudioSource};
pub use microphone::{
    InputDevice, MicrophoneConfig, Passthrough, VirtualMicrophone, list_input_devices,
    list_virtual_microphone_apps, virtual_microphone_installed, virtual_microphone_name,
};
