//! Checks RoomKit Microphone end to end: plays a tone into it, listens to it as a video call
//! would, checks that `clear` silences it at once — then relays the default microphone and
//! compares what RoomKit Microphone hears with what the real one does.
//!
//!     cargo run --example mic_loopback
//!     cargo run --example mic_loopback -- --virtual-only
//!
//! Needs the driver (`scripts/driver.sh install`) and the microphone permission for the app
//! running this (the terminal).

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use objc2_foundation::NSString;
use roomkit_devices::{MicrophoneConfig, Passthrough, VirtualMicrophone, list_input_devices};

const MIC_UID: &str = "com.roomkit.devices.microphone";
const RATE: u32 = 24_000; // what a TTS typically produces
const AMPLITUDE: f32 = 0.3;

/// The loudest input buffer since the last read, as RMS (`f32` bits): of RoomKit Microphone,
/// of the real microphone.
static LEVEL: AtomicU32 = AtomicU32::new(0);
static REAL: AtomicU32 = AtomicU32::new(0);

pub(super) fn main() -> Result<(), Box<dyn std::error::Error>> {
    let virtual_only = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--virtual-only" => true,
        _ => return Err("usage: mic_loopback [--virtual-only]".into()),
    };
    if !roomkit_devices::list_virtual_microphone_apps()?.is_empty() {
        return Err("RoomKit Microphone is in use. Close its readers before testing.".into());
    }
    let mic = VirtualMicrophone::open(MicrophoneConfig {
        buffer_ms: 500,
        ..Default::default()
    })?;
    println!("RoomKit Microphone runs at {:?}", mic.device_format());
    let input = find_device(MIC_UID).ok_or("RoomKit Microphone is not installed")?;
    let _listening = Listen::start(input, &LEVEL)?;

    // Silence first: nothing plays into the feed.
    thread::sleep(Duration::from_millis(300));
    let idle = take_level();
    println!("idle:     rms {idle:.4}");

    // A 440 Hz tone, written in 20 ms chunks as a voice would be.
    let expected = AMPLITUDE / 2f32.sqrt();
    let tone = sine(2.0);
    let started = Instant::now();
    for chunk in tone.chunks(RATE as usize / 50) {
        mic.write(chunk, RATE, 1)?;
    }
    mic.flush()?;
    println!(
        "queued 2 s of tone in {:?} (paced by the 500 ms buffer)",
        started.elapsed()
    );
    thread::sleep(Duration::from_millis(200));
    let playing = take_level();
    println!("playing:  rms {playing:.4} (expected ~{expected:.4})");
    thread::sleep(mic.queued() + Duration::from_millis(200));
    take_level();
    thread::sleep(Duration::from_millis(200));
    let after = take_level();
    println!("after:    rms {after:.4}");

    // Interrupted: clear drops the queued audio.
    for chunk in sine(0.4).chunks(RATE as usize / 50) {
        mic.write(chunk, RATE, 1)?;
    }
    thread::sleep(Duration::from_millis(100));
    mic.clear();
    thread::sleep(Duration::from_millis(100));
    take_level();
    thread::sleep(Duration::from_millis(200));
    let cleared = take_level();
    println!("cleared:  rms {cleared:.4}, underruns {}", mic.underruns());

    mic.close();
    let levels_ok = idle < 0.001
        && (playing - expected).abs() < expected * 0.1
        && after < 0.001
        && cleared < 0.001;
    if !levels_ok {
        return Err("unexpected virtual microphone level".into());
    }
    if virtual_only {
        println!("Virtual microphone tone, silence and clear passed.");
        return Ok(());
    }

    // Passthrough: the real microphone relayed; both should hear the same room.
    let real = list_input_devices()?
        .into_iter()
        .find(|d| d.is_default)
        .ok_or("no default input")?;
    let relay = VirtualMicrophone::open(MicrophoneConfig {
        buffer_ms: 500,
        passthrough: Passthrough::DefaultInput,
    })?;
    let real_device = find_device(&real.uid).ok_or("the default input vanished")?;
    let _real_listening = Listen::start(real_device, &REAL)?;
    thread::sleep(Duration::from_millis(300));
    take_level();
    REAL.swap(0, Ordering::AcqRel);
    thread::sleep(Duration::from_secs(1));
    let relayed = take_level();
    let direct = f32::from_bits(REAL.swap(0, Ordering::AcqRel));
    println!(
        "relay:    rms {relayed:.5} in RoomKit Microphone, {direct:.5} at {} ({} late buffers)",
        real.name,
        relay.passthrough_underflows()
    );
    relay.set_passthrough_muted(true);
    thread::sleep(Duration::from_millis(200));
    take_level();
    thread::sleep(Duration::from_millis(300));
    let muted = take_level();
    println!("muted:    rms {muted:.5}");
    relay.close();

    let relay_ok = direct > 0.0 && (0.5..2.0).contains(&(relayed / direct)) && muted == 0.0;
    if direct == 0.0 {
        println!("(the real microphone is silent: is the terminal allowed to use it?)");
    }
    println!("{}", if relay_ok { "OK" } else { "FAILED" });
    if relay_ok {
        Ok(())
    } else {
        Err("the loopback is off".into())
    }
}

fn sine(seconds: f32) -> Vec<i16> {
    let n = (RATE as f32 * seconds) as usize;
    (0..n)
        .map(|i| {
            let s = AMPLITUDE * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / RATE as f32).sin();
            (s * 32_767.0) as i16
        })
        .collect()
}

fn take_level() -> f32 {
    f32::from_bits(LEVEL.swap(0, Ordering::AcqRel))
}

fn find_device(uid: &str) -> Option<AudioObjectID> {
    let uid = NSString::from_str(uid);
    let qualifier: *const NSString = &*uid;
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut device: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&address),
            size_of::<*const NSString>() as u32,
            ptr::from_ref(&qualifier).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == 0 && device != 0).then_some(device)
}

/// An IOProc on an input device, recording its level into `level`.
struct Listen {
    device: AudioObjectID,
    io_proc: AudioDeviceIOProcID,
}

impl Listen {
    fn start(device: AudioObjectID, level: &'static AtomicU32) -> Result<Self, String> {
        let mut io_proc: AudioDeviceIOProcID = None;
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                device,
                Some(on_input),
                ptr::from_ref(level).cast_mut().cast(),
                NonNull::from(&mut io_proc),
            )
        };
        if status != 0 {
            return Err(format!("AudioDeviceCreateIOProcID: {status}"));
        }
        let status = unsafe { AudioDeviceStart(device, io_proc) };
        if status != 0 {
            unsafe { AudioDeviceDestroyIOProcID(device, io_proc) };
            return Err(format!("AudioDeviceStart: {status}"));
        }
        Ok(Self { device, io_proc })
    }
}

impl Drop for Listen {
    fn drop(&mut self) {
        unsafe {
            AudioDeviceStop(self.device, self.io_proc);
            AudioDeviceDestroyIOProcID(self.device, self.io_proc);
        }
    }
}

unsafe extern "C-unwind" fn on_input(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    let level = unsafe { &*client.cast::<AtomicU32>() };
    let list = input.as_ptr();
    let buffers = unsafe {
        slice::from_raw_parts((*list).mBuffers.as_ptr(), (*list).mNumberBuffers as usize)
    };
    for buffer in buffers.iter().filter(|b| !b.mData.is_null()) {
        let samples = unsafe {
            slice::from_raw_parts(
                buffer.mData.cast::<f32>(),
                buffer.mDataByteSize as usize / size_of::<f32>(),
            )
        };
        if samples.is_empty() {
            continue;
        }
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        let _ = level.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            (rms > f32::from_bits(old)).then_some(rms.to_bits())
        });
    }
    0
}
