/// Everything that can go wrong opening or running a device.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This system has no backend for the feature (another OS, or an older macOS).
    #[error("{0} is not supported on this system")]
    Unsupported(&'static str),

    /// The feature needs a driver this computer does not have (RoomKit Microphone's).
    #[error("{0} is not installed")]
    NotInstalled(&'static str),

    /// The OS does not let this process do it (a privacy permission not granted).
    #[error("{0}")]
    NotPermitted(&'static str),

    /// An OS call returned an error status (Core Audio's `OSStatus` on macOS).
    #[error("{call} failed ({})", status_text(*.status))]
    Os { call: &'static str, status: i32 },

    /// The configuration asks for something the device cannot do.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// The device was stopped and every frame it captured has been read.
    #[error("the device is closed")]
    Closed,

    /// The device stopped on its own, for the reason given.
    #[error("{0}")]
    Stream(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Core Audio statuses are mostly four-character codes (`'!dev'`, `'who?'`): print them that
/// way when they are, as a number otherwise.
pub(crate) fn status_text(status: i32) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("'{}'", String::from_utf8_lossy(&bytes))
    } else {
        status.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_char_codes_read_as_text() {
        assert_eq!(status_text(i32::from_be_bytes(*b"!dev")), "'!dev'");
        assert_eq!(status_text(-50), "-50");
    }
}
