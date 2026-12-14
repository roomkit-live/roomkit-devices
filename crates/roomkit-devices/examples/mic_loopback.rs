//! End-to-end check for the native virtual microphone.
#[cfg(target_os = "macos")]
#[path = "macos/mic_loopback.rs"]
mod macos;

#[cfg(any(windows, test))]
#[path = "windows/signal.rs"]
mod signal;

#[cfg(windows)]
#[path = "windows/mic_loopback.rs"]
mod win;

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    macos::main()
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    win::main()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() {
    eprintln!("Use examples/speak.py on Linux.");
}
