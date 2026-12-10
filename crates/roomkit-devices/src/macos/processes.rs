//! The processes Core Audio knows: every one that has opened an audio device.

use std::ffi::c_void;
use std::sync::OnceLock;

use objc2::rc::autoreleasepool;
use objc2_core_audio::{
    AudioObjectID, kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyScopeInput,
    kAudioProcessPropertyBundleID, kAudioProcessPropertyDevices,
    kAudioProcessPropertyIsRunningInput, kAudioProcessPropertyIsRunningOutput,
    kAudioProcessPropertyPID,
};
use objc2_foundation::{NSBundle, NSString};

use super::hal::{SYSTEM_OBJECT, get, get_list, get_string, global, lookup, scoped};
use crate::capture::ProcessRef;
use crate::{AudioApp, Result};

pub(crate) struct AudioProcess {
    pub process: ProcessRef,
    pub app_pid: i32,
    pub is_playing: bool,
    pub is_recording: bool,
}

pub(crate) fn audio_processes() -> Result<Vec<AudioProcess>> {
    let objects = process_objects()?;
    // A process may exit between the list and its properties: leave it out.
    Ok(autoreleasepool(|_| {
        objects
            .into_iter()
            .filter_map(|id| describe(id).ok())
            .collect()
    }))
}

fn describe(object_id: AudioObjectID) -> Result<AudioProcess> {
    // SAFETY: pid_t and UInt32 properties.
    let pid: i32 = unsafe { get(object_id, global(kAudioProcessPropertyPID), "process pid")? };
    let flag = |selector| -> bool {
        unsafe { get::<u32>(object_id, global(selector), "process state") }.is_ok_and(|v| v != 0)
    };
    let bundle_id = get_string(
        object_id,
        global(kAudioProcessPropertyBundleID),
        "bundle id",
    )
    .ok()
    .flatten()
    .filter(|b| !b.is_empty());
    let app_pid = responsible_pid(pid);
    let app_bundle_id = if app_pid == pid {
        None
    } else {
        bundle_id_of(app_pid)
    };
    Ok(AudioProcess {
        process: ProcessRef {
            object_id,
            pid,
            bundle_id,
            app_bundle_id,
        },
        app_pid,
        is_playing: flag(kAudioProcessPropertyIsRunningOutput),
        is_recording: flag(kAudioProcessPropertyIsRunningInput),
    })
}

pub(crate) fn list_audio_apps() -> Result<Vec<AudioApp>> {
    Ok(audio_processes()?.into_iter().map(AudioApp::from).collect())
}

fn process_objects() -> Result<Vec<AudioObjectID>> {
    // SAFETY: the property is an array of AudioObjectID.
    unsafe {
        get_list(
            SYSTEM_OBJECT,
            global(kAudioHardwarePropertyProcessObjectList),
            "process list",
        )
    }
}

/// The processes that have `device` open for input — the calls RoomKit Microphone speaks into,
/// for its device. This process is left out. Only those are described: cheap enough to poll.
pub(crate) fn recording_from(device: AudioObjectID) -> Result<Vec<AudioApp>> {
    let own_pid = std::process::id() as i32;
    let objects = process_objects()?;
    Ok(autoreleasepool(|_| {
        objects
            .into_iter()
            .filter(|&id| input_devices(id).contains(&device))
            .filter_map(|id| describe(id).ok())
            .filter(|p| p.process.pid != own_pid)
            .map(AudioApp::from)
            .collect()
    }))
}

/// The devices a process has open for input; none when it has exited since.
fn input_devices(process: AudioObjectID) -> Vec<AudioObjectID> {
    let address = scoped(kAudioProcessPropertyDevices, kAudioObjectPropertyScopeInput);
    // SAFETY: the property is an array of AudioObjectID.
    unsafe { get_list(process, address, "process input devices") }.unwrap_or_default()
}

impl From<AudioProcess> for AudioApp {
    fn from(p: AudioProcess) -> Self {
        AudioApp {
            name: process_name(p.process.pid),
            pid: p.process.pid,
            bundle_id: p.process.bundle_id,
            app_pid: p.app_pid,
            app_bundle_id: p.process.app_bundle_id,
            is_playing: p.is_playing,
            is_recording: p.is_recording,
        }
    }
}

/// The app a helper works for: WebKit's GPU process plays for Safari or a Tauri app, Chrome's
/// helpers for Chrome. macOS tracks it as the *responsible* process, through a private call
/// looked up at run time — without it, every process answers for itself.
fn responsible_pid(pid: i32) -> i32 {
    type Responsible = unsafe extern "C" fn(i32) -> i32;
    static RESPONSIBLE: OnceLock<Option<Responsible>> = OnceLock::new();
    let responsible = RESPONSIBLE.get_or_init(|| {
        let symbol = lookup(None, c"responsibility_get_pid_responsible_for_pid")?;
        // SAFETY: pid_t responsibility_get_pid_responsible_for_pid(pid_t).
        Some(unsafe { std::mem::transmute::<*mut c_void, Responsible>(symbol.as_ptr()) })
    });
    match responsible {
        // SAFETY: any pid is accepted; an unknown one answers -1.
        Some(f) => match unsafe { f(pid) } {
            app if app > 0 => app,
            _ => pid,
        },
        None => pid,
    }
}

/// The bundle ID of the app a process runs from: the outermost `.app` of its executable path.
fn bundle_id_of(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for its length.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let path = std::str::from_utf8(&buf[..len as usize]).ok()?;
    let app = &path[..path.find(".app/")? + ".app".len()];
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(app))?;
    bundle.bundleIdentifier().map(|id| id.to_string())
}

/// The executable's name (`zoom.us`, `Google Chrome Helper`); empty when the OS will not say
/// (a process of another user) or the process is gone.
fn process_name(pid: i32) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is writable for its length.
    let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..len as usize]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_this_process() {
        assert!(!process_name(std::process::id() as i32).is_empty());
    }

    #[test]
    fn a_process_without_a_host_answers_for_itself() {
        assert_eq!(responsible_pid(-1), -1);
    }

    #[test]
    fn a_process_outside_an_app_has_no_bundle() {
        assert_eq!(bundle_id_of(1), None); // launchd
    }

    #[test]
    fn nothing_records_from_an_unknown_device() {
        assert_eq!(recording_from(0).unwrap(), Vec::new());
    }

    #[test]
    fn lists_without_error() {
        // Core Audio may know no process at all on a CI runner; the call must still succeed.
        for app in list_audio_apps().unwrap() {
            assert!(app.pid > 0);
        }
    }
}
