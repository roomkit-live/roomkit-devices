//! End-to-end check for the macOS AudioServerPlugIn.
#[cfg(target_os = "macos")]
#[path = "macos/mic_loopback.rs"]
mod macos;

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    macos::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This example checks the macOS driver. Use examples/speak.py on Linux and Windows.");
}
