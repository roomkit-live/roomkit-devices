//! Exercise the real RoomKit writer and an independent WASAPI capture client.
//! Only open the native pair. No default endpoint, cable or passthrough.
use std::env;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use super::signal::{self, RATE};
use roomkit_devices::{MicrophoneConfig, VirtualMicrophone};
use wasapi::{Device, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MIC: &str = "RoomKit Microphone";
const FEED: &str = "RoomKit Microphone Feed";

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balanced with initialize_mta after all clients have dropped.
        unsafe { wasapi::deinitialize() };
    }
}

fn endpoint(devices: &DeviceEnumerator, direction: Direction, expected: &str) -> Result<Device> {
    let collection = devices.get_device_collection(direction)?;
    let mut found = None;
    for entry in &collection {
        let device = entry?;
        let Ok(adapter) = device.get_interface_friendlyname() else {
            continue;
        };
        if adapter != "RoomKit Audio" && adapter != expected {
            continue;
        }
        let name = device.get_friendlyname()?;
        // Windows can localize a speaker pin (e.g. "Haut-parleurs").
        // Only accept it on the dedicated RoomKit render adapter.
        let speaker =
            expected == FEED && adapter == "RoomKit Audio" && name.ends_with(" (RoomKit Audio)");
        if !speaker && name != expected && name != format!("{expected} ({adapter})") {
            return Err(
                format!("unexpected RoomKit endpoint name {name:?}, expected {expected}").into(),
            );
        }
        if found.replace(device).is_some() {
            return Err(format!("multiple endpoints for {expected}").into());
        }
    }
    found.ok_or_else(|| format!("missing native {expected}. No audio opened.").into())
}

fn measure(input: &Device, hz: usize) -> Result<()> {
    let mut client = input.get_iaudioclient()?;
    let format = WaveFormat::new(32, 32, SampleType::Float, RATE, 1, None);
    let mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: 1_000_000,
    };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let capture = client.get_audiocaptureclient()?;
    let mut bytes = vec![0u8; client.get_buffer_size()? as usize * 4];
    let mut samples = Vec::with_capacity(RATE * 2);
    let writer = VirtualMicrophone::open(MicrophoneConfig::default())?;
    let tone = signal::tone(hz);
    client.start_stream()?;
    let start = Instant::now();
    let mut sent = false;
    let mut closed = false;
    while samples.len() < RATE * 3 / 2 && start.elapsed() < Duration::from_secs(4) {
        if capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let (frames, _) = capture.read_from_device(&mut bytes)?;
            samples.extend(
                bytes[..frames as usize * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes),
            );
        } else {
            thread::sleep(Duration::from_millis(3));
        }
        if !sent && samples.len() >= RATE / 5 {
            writer.write(&tone, RATE as u32, 1)?;
            writer.flush()?;
            sent = true;
        }
        if !closed && samples.len() >= RATE {
            println!(
                "At 1 second: {:?} queued, {} underruns",
                writer.queued(),
                writer.underruns()
            );
            writer.close();
            closed = true;
        }
    }
    client.stop_stream()?;
    if samples.len() < RATE * 3 / 2 {
        return Err("WASAPI stalled during the test".into());
    }
    let ms = signal::check(&samples, hz)?;
    println!("{hz} Hz detected for {ms} ms. Silence before and after verified.");
    Ok(())
}

pub(super) fn main() -> Result<()> {
    wasapi::initialize_mta().ok()?;
    let _apartment = Apartment;
    let devices = DeviceEnumerator::new()?;
    let input = endpoint(&devices, Direction::Capture, MIC)?;
    let feed = endpoint(&devices, Direction::Render, FEED)?;
    let mic_name = input.get_friendlyname()?;
    let feed_name = feed.get_friendlyname()?;
    if env::args().nth(1).as_deref() != Some("--measure") {
        // Supply exact names to the production writer in a child process,
        // leaving shell settings and existing VB-CABLE configurations alone.
        let status = Command::new(env::current_exe()?)
            .arg("--measure")
            .env("ROOMKIT_MICROPHONE_NAME", &mic_name)
            .env("ROOMKIT_FEED_NAME", &feed_name)
            .status()?;
        return if status.success() {
            Ok(())
        } else {
            Err("native loopback failed".into())
        };
    }
    if env::var("ROOMKIT_MICROPHONE_NAME")? != mic_name
        || env::var("ROOMKIT_FEED_NAME")? != feed_name
    {
        return Err("endpoint pair changed before the test".into());
    }
    println!("Testing {feed_name} -> {mic_name}");
    for hz in signal::FREQUENCIES {
        measure(&input, hz)?;
    }
    println!("PASS: native RoomKit microphone, including reopen.");
    Ok(())
}
