//! Capture application, system and microphone audio, speak through a virtual microphone,
//! publish video through a virtual camera and lower other apps while an assistant talks.
//!
//! Core Audio on macOS, PulseAudio (including PipeWire-Pulse) on Linux, WASAPI on Windows.

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod desktop;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows/mod.rs"]
mod platform;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod feed;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod mix;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod camera;
mod capture;
mod convert;
mod ducking;
mod error;
mod frame;
mod microphone;
mod queue;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub use camera::{PixelFormat, VirtualCamera};
pub use capture::{
    AudioApp, AudioCapture, AudioCapture as AppAudioCapture, CaptureConfig, CaptureTarget,
    Permission, audio_capture_permission, list_audio_apps,
};
pub use ducking::{DuckingConfig, OutputDucker};
pub use error::{Error, Result};
pub use frame::{AudioFrame, AudioSource};
pub use microphone::{
    InputDevice, MicrophoneConfig, Passthrough, VirtualMicrophone, list_input_devices,
    list_virtual_microphone_apps, virtual_microphone_installed, virtual_microphone_name,
};
