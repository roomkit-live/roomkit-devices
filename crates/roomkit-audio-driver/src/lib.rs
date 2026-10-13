//! The RoomKit audio driver: a Core Audio server plug-in (AudioServerPlugIn) that macOS loads
//! into its audio server, from `/Library/Audio/Plug-Ins/HAL/RoomKit Audio.driver`.
//!
//! It publishes two devices on one clock:
//! - **RoomKit Microphone**, an input any application can choose — a video call, for one;
//! - **RoomKit Microphone Feed**, a hidden output: what is played into it comes out of the
//!   microphone.
//!
//! roomkit-devices plays an assistant's voice into the feed like into any output device, so no
//! channel between the library and the audio server is needed: Core Audio carries the audio.
//! A hidden device stays out of every device list, so nobody picks the feed as their speakers.
#![cfg(target_os = "macos")]
// Core Audio's constants keep their C names, and the property tables match on them.
#![allow(non_upper_case_globals)]

mod clock;
mod driver;
mod loopback;
mod model;

pub use driver::RoomKitAudioDriver_Create;
