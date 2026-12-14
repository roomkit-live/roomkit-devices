//! Lowering what other applications play while an assistant talks with you: what iOS calls
//! "duck others" and Android a transient audio focus, for a desktop that offers neither.

use crate::{Error, Result};

#[cfg(any(target_os = "linux", target_os = "windows"))]
use crate::desktop::ducking::Ducker as Platform;
#[cfg(target_os = "macos")]
use crate::macos::ducking::Ducker as Platform;

/// How far and how fast other applications go down, and which ones stay as they are.
#[derive(Debug, Clone, PartialEq)]
pub struct DuckingConfig {
    /// Their level while lowered, in dB below what they play (0 leaves them as they are).
    pub level_db: f32,
    /// How long the level takes to go down, and to come back.
    pub fade_ms: u32,
    /// Applications left at their level, beside this process (never lowered: it is the one
    /// talking). A bundle ID takes the app's helpers along, as for a capture.
    pub exclude_bundle_ids: Vec<String>,
    pub exclude_pids: Vec<i32>,
}

impl Default for DuckingConfig {
    /// −15 dB over 300 ms: music still there, well under a voice.
    fn default() -> Self {
        Self {
            level_db: -15.0,
            fade_ms: 300,
            exclude_bundle_ids: Vec::new(),
            exclude_pids: Vec::new(),
        }
    }
}

impl DuckingConfig {
    pub fn validate(&self) -> Result<()> {
        if !self.level_db.is_finite() || !(-60.0..=0.0).contains(&self.level_db) {
            return Err(Error::InvalidConfig(format!(
                "level_db {} is outside −60–0 dB",
                self.level_db
            )));
        }
        if self.fade_ms > 5_000 {
            return Err(Error::InvalidConfig(format!(
                "fade_ms {} is longer than 5 s",
                self.fade_ms
            )));
        }
        Ok(())
    }

    /// The level as a gain on the samples.
    pub fn gain(&self) -> f32 {
        10f32.powf(self.level_db / 20.0)
    }
}

/// Lowers every other application's sound on demand, and brings it back.
///
/// On macOS the system releases the tap when the process ends. Linux and Windows
/// adjust per-application volumes. Always restore or close before exiting.
pub struct OutputDucker {
    inner: Platform,
}

impl OutputDucker {
    /// Opens nothing yet: [`duck`](Self::duck) does.
    pub fn new(config: DuckingConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            inner: Platform::new(config),
        })
    }

    /// Lowers the other applications, fading down. Idempotent; a fade back up still under way
    /// turns around. Fails before lowering anything when the OS would not let it hear them
    /// (`Error::NotPermitted`): lowering their sound means playing it again, quieter.
    pub fn duck(&self) -> Result<()> {
        self.inner.duck()
    }

    /// Fades the other applications back up, then lets them play directly again. Returns once
    /// done (the fade's length). Idempotent.
    pub fn restore(&self) {
        self.inner.restore()
    }

    /// Lets the other applications play directly again at once, without a fade. Idempotent.
    pub fn close(&self) {
        self.inner.close()
    }

    /// Lowering them right now (from `duck` until `restore` or `close`, or until it failed).
    pub fn is_ducked(&self) -> bool {
        self.inner.is_ducked()
    }

    /// The current default output. On Linux and Windows applications keep their own routing.
    pub fn output_device(&self) -> Option<String> {
        self.inner.output_device()
    }

    /// Why lowering stopped by itself (the output gone and no other to play on), if it did.
    pub fn error(&self) -> Option<String> {
        self.inner.error()
    }

    /// How often their sound came late to the output (a click each time).
    pub fn underflows(&self) -> u64 {
        self.inner.underflows()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct Platform;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl Platform {
    fn new(_: DuckingConfig) -> Self {
        Self
    }
    fn duck(&self) -> Result<()> {
        Err(Error::Unsupported("lowering other applications"))
    }
    fn restore(&self) {}
    fn close(&self) {}
    fn is_ducked(&self) -> bool {
        false
    }
    fn output_device(&self) -> Option<String> {
        None
    }
    fn error(&self) -> Option<String> {
        None
    }
    fn underflows(&self) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_the_config() {
        assert!(DuckingConfig::default().validate().is_ok());
        for level_db in [1.0, -61.0, f32::NAN] {
            let config = DuckingConfig {
                level_db,
                ..DuckingConfig::default()
            };
            assert!(config.validate().is_err(), "{level_db}");
        }
        let config = DuckingConfig {
            fade_ms: 5_001,
            ..DuckingConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn the_level_is_a_gain() {
        let config = |level_db| DuckingConfig {
            level_db,
            ..DuckingConfig::default()
        };
        assert_eq!(config(0.0).gain(), 1.0);
        assert!((config(-20.0).gain() - 0.1).abs() < 1e-6);
        assert!((config(-15.0).gain() - 0.177_8).abs() < 1e-3);
    }
}
