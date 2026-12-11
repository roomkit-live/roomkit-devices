//! Typed access to Core Audio object properties.

use std::ffi::{CStr, c_void};
use std::mem::{MaybeUninit, size_of};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProc, AudioDeviceIOProcID,
    AudioDeviceStart, AudioDeviceStop, AudioHardwareIOProcStreamUsage, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertyScope, AudioObjectPropertySelector, AudioObjectSetPropertyData,
    kAudioDevicePropertyIOProcStreamUsage, kAudioDevicePropertyStreams,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
    kAudioObjectUnknown, kAudioStreamPropertyVirtualFormat,
};
use objc2_core_audio_types::AudioStreamBasicDescription;
use objc2_foundation::NSString;

use crate::{Error, Result};

pub(super) const SYSTEM_OBJECT: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

pub(super) fn check(call: &'static str, status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Os { call, status })
    }
}

pub(super) fn global(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    scoped(selector, kAudioObjectPropertyScopeGlobal)
}

pub(super) fn scoped(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// A fixed-size property.
///
/// # Safety
/// `T` must be the property's C type (any bit pattern of its size valid).
pub(super) unsafe fn get<T: Copy>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    call: &'static str,
) -> Result<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` holds `size` writable bytes; the caller vouches for `T`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(value.as_mut_ptr().cast::<c_void>()),
        )
    };
    check(call, status)?;
    // SAFETY: zero-initialised, then written by Core Audio.
    Ok(unsafe { value.assume_init() })
}

/// An array property.
///
/// # Safety
/// As for [`get`], per element.
pub(super) unsafe fn get_list<T: Copy + Default>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    call: &'static str,
) -> Result<Vec<T>> {
    let mut size = 0u32;
    // SAFETY: plain out-parameter.
    check(call, unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    })?;
    let mut values = vec![T::default(); size as usize / size_of::<T>()];
    if values.is_empty() {
        return Ok(values);
    }
    // SAFETY: `values` holds `size` writable bytes.
    check(call, unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(values.as_mut_ptr().cast::<c_void>()),
        )
    })?;
    // The list may have shrunk between the two calls.
    values.truncate(size as usize / size_of::<T>());
    Ok(values)
}

/// A `CFString` property. Core Audio hands over a +1 reference, released here.
pub(super) fn get_string(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    call: &'static str,
) -> Result<Option<String>> {
    // SAFETY: the property is a CFStringRef, toll-free bridged to NSString, owned by us.
    let raw: *mut NSString = unsafe { get(object, address, call)? };
    Ok(unsafe { Retained::from_raw(raw) }.map(|s| s.to_string()))
}

/// The device with this UID — hidden ones included, which no device list shows.
pub(super) fn device_by_uid(uid: &str) -> Result<Option<AudioObjectID>> {
    let uid = NSString::from_str(uid);
    let qualifier: *const NSString = &*uid;
    let mut device: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    // SAFETY: the qualifier is a CFStringRef (toll-free bridged), the result an AudioObjectID.
    check("translate device UID", unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJECT,
            NonNull::from(&global(kAudioHardwarePropertyTranslateUIDToDevice)),
            size_of::<*const NSString>() as u32,
            ptr::from_ref(&qualifier).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    })?;
    Ok((device != kAudioObjectUnknown).then_some(device))
}

/// The virtual format of the device's first stream in `scope`; `None` without one.
pub(super) fn stream_format(
    device: AudioObjectID,
    scope: AudioObjectPropertyScope,
) -> Result<Option<AudioStreamBasicDescription>> {
    let address = scoped(kAudioDevicePropertyStreams, scope);
    // SAFETY: the property is a list of AudioObjectIDs.
    let streams: Vec<AudioObjectID> = unsafe { get_list(device, address, "device streams")? };
    let Some(stream) = streams.first() else {
        return Ok(None);
    };
    // SAFETY: the property is an AudioStreamBasicDescription.
    let format = unsafe {
        get(
            *stream,
            global(kAudioStreamPropertyVirtualFormat),
            "stream format",
        )?
    };
    Ok(Some(format))
}

/// An IOProc running on a device, with the state it is handed. Dropping it stops and destroys
/// the IOProc — which waits for a call in progress — and only then frees the state.
pub(super) struct IoProc {
    device: AudioObjectID,
    id: AudioDeviceIOProcID,
    started: bool,
    state: *mut c_void,
    free: unsafe fn(*mut c_void),
}

// SAFETY: `state` is an owned allocation of a `Send` type, touched here only once the IOProc
// is gone.
unsafe impl Send for IoProc {}

impl IoProc {
    /// # Safety
    /// `callback` must read its client pointer as a `*mut T`, from its thread alone.
    pub(super) unsafe fn start<T: Send>(
        device: AudioObjectID,
        state: T,
        callback: AudioDeviceIOProc,
    ) -> Result<Self> {
        // SAFETY: passed on.
        unsafe { Self::open(device, state, callback, false) }
    }

    /// Like [`start`](Self::start), with the device's input streams turned off for this
    /// IOProc: playing to a headset never opens its microphone, so a Bluetooth one keeps its
    /// music profile instead of dropping to its call profile.
    ///
    /// # Safety
    /// As for [`start`](Self::start).
    pub(super) unsafe fn start_output<T: Send>(
        device: AudioObjectID,
        state: T,
        callback: AudioDeviceIOProc,
    ) -> Result<Self> {
        // SAFETY: passed on.
        unsafe { Self::open(device, state, callback, true) }
    }

    unsafe fn open<T: Send>(
        device: AudioObjectID,
        state: T,
        callback: AudioDeviceIOProc,
        output_only: bool,
    ) -> Result<Self> {
        unsafe fn free<T>(state: *mut c_void) {
            // SAFETY: allocated as a Box<T> in `start`.
            drop(unsafe { Box::from_raw(state.cast::<T>()) });
        }
        // Whatever fails below is undone by `drop`.
        let mut io = Self {
            device,
            id: None,
            started: false,
            state: Box::into_raw(Box::new(state)).cast(),
            free: free::<T>,
        };
        let mut id: AudioDeviceIOProcID = None;
        // SAFETY: `state` lives until the IOProc is destroyed (`drop`).
        check("AudioDeviceCreateIOProcID", unsafe {
            AudioDeviceCreateIOProcID(device, callback, io.state, NonNull::from(&mut id))
        })?;
        io.id = id;
        if output_only {
            disable_inputs(device, id)?;
        }
        // SAFETY: a created IOProc on this device.
        check("AudioDeviceStart", unsafe { AudioDeviceStart(device, id) })?;
        io.started = true;
        Ok(io)
    }
}

impl Drop for IoProc {
    fn drop(&mut self) {
        // SAFETY: created on this device; failures leave nothing to undo. The state is freed
        // once no call can be running.
        unsafe {
            if self.id.is_some() {
                if self.started {
                    AudioDeviceStop(self.device, self.id);
                }
                AudioDeviceDestroyIOProcID(self.device, self.id);
            }
            (self.free)(self.state);
        }
    }
}

/// Turns every input stream of `device` off for the IOProc `id`, before it starts.
fn disable_inputs(device: AudioObjectID, id: AudioDeviceIOProcID) -> Result<()> {
    let address = scoped(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput);
    // SAFETY: the property is a list of AudioObjectIDs.
    let streams: Vec<AudioObjectID> = unsafe { get_list(device, address, "input streams")? };
    if streams.is_empty() {
        return Ok(());
    }
    let proc_ptr = id.map_or(ptr::null_mut(), |f| f as *mut c_void);
    let (mut usage, size) = stream_usage(proc_ptr, streams.len());
    // SAFETY: `usage` holds an AudioHardwareIOProcStreamUsage of `size` bytes.
    check("IOProc stream usage", unsafe {
        AudioObjectSetPropertyData(
            device,
            NonNull::from(&scoped(
                kAudioDevicePropertyIOProcStreamUsage,
                kAudioObjectPropertyScopeInput,
            )),
            0,
            ptr::null(),
            size,
            NonNull::new_unchecked(usage.as_mut_ptr().cast::<c_void>()),
        )
    })
}

/// An `AudioHardwareIOProcStreamUsage` for `streams` streams, every one off: the IOProc, the
/// count, then one flag per stream (a variable-length C struct). Its bytes, 8-aligned, and its
/// size.
fn stream_usage(io_proc: *mut c_void, streams: usize) -> (Vec<u64>, u32) {
    let flags = std::mem::offset_of!(AudioHardwareIOProcStreamUsage, mStreamIsOn);
    let count = std::mem::offset_of!(AudioHardwareIOProcStreamUsage, mNumberStreams);
    let size = flags + streams * size_of::<u32>();
    let mut words = vec![0u64; size.div_ceil(size_of::<u64>())];
    let base = words.as_mut_ptr().cast::<u8>();
    // SAFETY: both fields lie inside `words` (`size` bytes), at their C offsets.
    unsafe {
        base.cast::<*mut c_void>().write(io_proc);
        base.add(count).cast::<u32>().write(streams as u32);
    }
    (words, size as u32)
}

/// A symbol looked up at run time, in `library` or in what is loaded already. For the private
/// APIs this crate uses: their absence degrades a feature instead of failing to load.
pub(super) fn lookup(library: Option<&CStr>, name: &CStr) -> Option<NonNull<c_void>> {
    let handle = match library {
        // SAFETY: a system path; the handle is kept for the life of the process.
        Some(path) => unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) },
        None => libc::RTLD_DEFAULT,
    };
    if handle.is_null() {
        return None;
    }
    // SAFETY: a symbol name; null when absent.
    NonNull::new(unsafe { libc::dlsym(handle, name.as_ptr()) })
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

// Declared here: libc deprecates its own copies in favour of the `mach2` crate.
unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    fn mach_absolute_time() -> u64;
}

/// The host clock now, in ticks. No system call: real-time safe.
pub(super) fn host_time_now() -> u64 {
    // SAFETY: no arguments, no side effects.
    unsafe { mach_absolute_time() }
}

/// Host time (`mach_absolute_time` ticks) to nanoseconds.
pub(super) fn host_time_to_ns(ticks: u64) -> u64 {
    let (numer, denom) = timebase();
    (u128::from(ticks) * u128::from(numer) / u128::from(denom)) as u64
}

/// Read once before audio starts, so the conversion never makes a system call.
pub(super) fn timebase() -> (u32, u32) {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: plain out-parameter.
        unsafe { mach_timebase_info(&mut info) };
        if info.denom == 0 {
            (1, 1)
        } else {
            (info.numer, info.denom)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_time_is_the_monotonic_clock() {
        let ns = host_time_to_ns(host_time_now());
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
        let uptime = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
        assert!(uptime.abs_diff(ns) < 5_000_000, "{uptime} vs {ns}");
    }

    #[test]
    fn stream_usage_lays_out_the_c_struct() {
        let marker = 0x1234_5678_9abc_def0_usize as *mut c_void;
        let (words, size) = stream_usage(marker, 3);
        // 8-byte pointer, 4-byte count, three 4-byte flags.
        assert_eq!(size, 8 + 4 + 3 * 4);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
        assert_eq!(bytes[..8], (marker as usize).to_ne_bytes());
        assert_eq!(bytes[8..12], 3u32.to_ne_bytes());
        assert!(
            bytes[12..size as usize].iter().all(|b| *b == 0),
            "every stream off"
        );
    }
}
