//! macOS: Core Audio's HAL, through the `objc2` framework bindings.

pub(crate) mod ducking;
mod hal;
pub(crate) mod microphone;
pub(crate) mod passthrough;
pub(crate) mod permission;
pub(crate) mod processes;
pub(crate) mod tap;
