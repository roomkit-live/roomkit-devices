//! Whether macOS lets this process hear other applications. A tap created without it delivers
//! silence, not an error.
//!
//! Privacy & Security → Screen & System Audio Recording holds two lists, and either one lets a
//! tap hear: "System Audio Recording Only" (`kTCCServiceAudioCapture`) and the list above it,
//! "Screen & System Audio Recording" (`kTCCServiceScreenCapture`). Seen on macOS 26: a terminal
//! in the upper list only captures sound while the audio service still reads "not determined".
//!
//! The answers come from TCC's `TCCAccessPreflight`, looked up at run time: it is not public
//! API, so its absence or a code it never returned reads as `Unknown`, never as a failure.

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

use objc2_foundation::NSString;

use super::hal::lookup;
use crate::Permission;

type Preflight = unsafe extern "C" fn(service: *const c_void, options: *const c_void) -> c_int;

fn preflight() -> Option<Preflight> {
    static PREFLIGHT: OnceLock<Option<Preflight>> = OnceLock::new();
    *PREFLIGHT.get_or_init(|| {
        let tcc = c"/System/Library/PrivateFrameworks/TCC.framework/TCC";
        let symbol = lookup(Some(tcc), c"TCCAccessPreflight")?;
        // SAFETY: TCCAccessPreflight(CFStringRef, CFDictionaryRef) -> int.
        Some(unsafe { std::mem::transmute::<*mut c_void, Preflight>(symbol.as_ptr()) })
    })
}

pub(crate) fn audio_capture_permission() -> Permission {
    let Some(preflight) = preflight() else {
        return Permission::Unknown;
    };
    let status = |service: &str| {
        let service = NSString::from_str(service);
        // SAFETY: NSString is toll-free bridged to CFString; no options.
        unsafe { preflight((&*service as *const NSString).cast(), std::ptr::null()) }
    };
    combine(
        status("kTCCServiceAudioCapture"),
        status("kTCCServiceScreenCapture"),
    )
}

/// TCC answers 0 (granted), 1 (denied) or 2 (never asked). A capture asks for the audio
/// service, so beyond a grant of either one, the audio service's answer decides.
fn combine(audio: c_int, screen: c_int) -> Permission {
    match (audio, screen) {
        (0, _) | (_, 0) => Permission::Granted,
        (1, _) => Permission::Denied,
        (2, _) => Permission::NotDetermined,
        _ => Permission::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_list_grants() {
        assert_eq!(combine(0, 2), Permission::Granted);
        assert_eq!(combine(2, 0), Permission::Granted);
        assert_eq!(combine(1, 0), Permission::Granted);
    }

    #[test]
    fn otherwise_the_audio_service_decides() {
        assert_eq!(combine(1, 2), Permission::Denied);
        assert_eq!(combine(2, 1), Permission::NotDetermined);
        assert_eq!(combine(-1, 1), Permission::Unknown);
    }
}
