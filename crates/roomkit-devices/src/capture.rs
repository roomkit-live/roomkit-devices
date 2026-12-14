//! Hearing what applications play: a video call, without the music or the notifications.

use std::time::Duration;

use crate::{AudioFrame, AudioSource, Error, Result};

#[cfg(any(target_os = "linux", target_os = "windows"))]
use crate::desktop::capture::Capture as Platform;
#[cfg(target_os = "macos")]
use crate::macos::tap::TapCapture as Platform;

/// Whose audio to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// The selected input device, or the default input at start. RoomKit's own devices
    /// are excluded to avoid capturing the virtual microphone's outgoing mix.
    Microphone { device_uid: Option<String> },
    /// What these applications play. Use IDs from list_audio_apps(). Linux reports
    /// application IDs or binary names, Windows reports executable names.
    /// On macOS a bundle ID takes the processes working for the app
    /// along — its helpers (`com.google.Chrome.helper`), and the WebKit process that plays for
    /// Safari or a Tauri app — and processes that start playing after the capture began join it
    /// as they appear.
    Apps {
        bundle_ids: Vec<String>,
        pids: Vec<i32>,
    },
    /// Everything the computer plays except these applications — and always except this
    /// process, so an assistant never hears its own voice through the capture.
    System {
        exclude_bundle_ids: Vec<String>,
        exclude_pids: Vec<i32>,
    },
}

impl CaptureTarget {
    pub fn audio_source(&self) -> AudioSource {
        match self {
            Self::Microphone { .. } => AudioSource::LocalMicrophone,
            Self::Apps { .. } => AudioSource::ApplicationOutput,
            Self::System { .. } => AudioSource::SystemOutput,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    pub target: CaptureTarget,
    /// Rate of the frames read, whatever the device runs at.
    pub sample_rate: u32,
    /// 1 (mixed down) or 2.
    pub channels: u16,
    /// Duration of each frame read.
    pub frame_ms: u32,
    /// How much audio waits for a slow reader before the oldest frames are dropped.
    pub buffer_ms: u32,
}

impl CaptureConfig {
    /// 16 kHz mono in 20 ms frames — what speech recognition and RoomKit expect.
    pub fn new(target: CaptureTarget) -> Self {
        Self {
            target,
            sample_rate: 16_000,
            channels: 1,
            frame_ms: 20,
            buffer_ms: 2_000,
        }
    }

    /// Refuses what no device could do, before anything is opened.
    pub fn validate(&self) -> Result<()> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(Error::InvalidConfig(format!(
                "sample_rate {} is outside 8000–192000 Hz",
                self.sample_rate
            )));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(Error::InvalidConfig(format!(
                "channels must be 1 or 2, not {}",
                self.channels
            )));
        }
        if !(1..=1_000).contains(&self.frame_ms) {
            return Err(Error::InvalidConfig(format!(
                "frame_ms {} is outside 1–1000",
                self.frame_ms
            )));
        }
        if self.buffer_ms < self.frame_ms {
            return Err(Error::InvalidConfig(
                "buffer_ms is shorter than one frame".into(),
            ));
        }
        if let CaptureTarget::Apps { bundle_ids, pids } = &self.target
            && bundle_ids.is_empty()
            && pids.is_empty()
        {
            return Err(Error::InvalidConfig("no application to capture".into()));
        }
        Ok(())
    }

    pub(crate) fn queue_capacity(&self) -> usize {
        (self.buffer_ms / self.frame_ms).max(1) as usize
    }
}

/// A process that has opened an audio device, as the OS reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioApp {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub name: String,
    /// The app this process works for (Chrome for its helper, Safari or a Tauri app for
    /// `com.apple.WebKit.GPU`); its own pid when it works for itself.
    pub app_pid: i32,
    /// That app's bundle ID, when it is not this process.
    pub app_bundle_id: Option<String>,
    /// Playing sound right now.
    pub is_playing: bool,
    /// Recording (a microphone) right now.
    pub is_recording: bool,
}

/// Whether the OS lets this process hear other applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Granted,
    /// Refused in System Settings (Privacy & Security → Screen & System Audio Recording).
    Denied,
    /// Never asked. On macOS the first capture asks — when the app responsible for this
    /// process declares `NSAudioCaptureUsageDescription`; a terminal usually does not, and its
    /// captures stay silent until it is allowed by hand.
    NotDetermined,
    /// The OS gives no answer.
    Unknown,
}

/// Whether captures will hear anything. Without the permission, macOS delivers silence rather
/// than an error — check this to tell the user why.
pub fn audio_capture_permission() -> Permission {
    #[cfg(target_os = "macos")]
    {
        crate::macos::permission::audio_capture_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Permission::Unknown
    }
}

/// Every process that has opened an audio device, this one included.
pub fn list_audio_apps() -> Result<Vec<AudioApp>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        crate::platform::list_audio_apps()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(Error::Unsupported("application audio capture"))
    }
}

/// Live capture of a microphone, selected applications, or system output as fixed-size frames.
///
/// Audio arrives through a real-time callback on macOS and polling on Linux and Windows.
/// Mixing, resampling and framing happen on a worker thread, and
/// `read` waits on finished frames — so a caller in Python never holds up the audio.
pub struct AudioCapture {
    inner: Platform,
}

impl AudioCapture {
    pub fn start(config: CaptureConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            inner: Platform::start(config)?,
        })
    }

    /// The next frame; `Ok(None)` when `timeout` passes first (`None` waits). After `stop`,
    /// the frames already captured are returned, then `Error::Closed`.
    pub fn read(&self, timeout: Option<Duration>) -> Result<Option<AudioFrame>> {
        self.inner.read(timeout)
    }

    /// Stops capturing and releases the OS resources. Idempotent.
    pub fn stop(&self) {
        self.inner.stop()
    }

    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    /// The rate and channel count the OS delivers, before conversion.
    pub fn source_format(&self) -> (u32, u16) {
        self.inner.source_format()
    }

    /// The processes captured right now (for `Apps`), or left out (for `System`).
    pub fn matched_pids(&self) -> Vec<i32> {
        self.inner.matched_pids()
    }

    /// Frames dropped because the reader fell behind by more than `buffer_ms`.
    pub fn dropped_frames(&self) -> u64 {
        self.inner.dropped_frames()
    }

    /// Device frames lost before conversion, when the worker thread could not keep up.
    pub fn overruns(&self) -> u64 {
        self.inner.overruns()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct Platform;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl Platform {
    fn start(_: CaptureConfig) -> Result<Self> {
        Err(Error::Unsupported("audio capture"))
    }
    fn read(&self, _: Option<Duration>) -> Result<Option<AudioFrame>> {
        Err(Error::Closed)
    }
    fn stop(&self) {}
    fn is_running(&self) -> bool {
        false
    }
    fn source_format(&self) -> (u32, u16) {
        (0, 0)
    }
    fn matched_pids(&self) -> Vec<i32> {
        Vec::new()
    }
    fn dropped_frames(&self) -> u64 {
        0
    }
    fn overruns(&self) -> u64 {
        0
    }
}

#[cfg(any(target_os = "macos", test))]
/// An audio process, reduced to what selecting a capture needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessRef {
    pub object_id: u32,
    pub pid: i32,
    pub bundle_id: Option<String>,
    /// The bundle ID of the app this process works for, when it is another process.
    pub app_bundle_id: Option<String>,
}

#[cfg(any(target_os = "macos", test))]
/// `wanted` itself, or one of its helpers: `com.google.Chrome.helper` belongs to
/// `com.google.Chrome`, `com.google.Chromecast` does not.
pub(crate) fn bundle_matches(bundle_id: &str, wanted: &str) -> bool {
    bundle_id
        .strip_prefix(wanted)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

impl CaptureTarget {
    /// True for the included applications in Apps mode and the excluded
    /// applications in System mode. The platform supplies its ID comparison.
    pub(crate) fn lists(
        &self,
        pid: i32,
        own_pid: i32,
        ids: [Option<&str>; 2],
        matches: impl Fn(&str, &str) -> bool,
    ) -> bool {
        let by = |bundle_ids: &[String], pids: &[i32]| {
            pids.contains(&pid)
                || ids
                    .into_iter()
                    .flatten()
                    .any(|id| bundle_ids.iter().any(|wanted| matches(id, wanted)))
        };
        match self {
            Self::Microphone { .. } => false,
            Self::Apps { bundle_ids, pids } => pid != own_pid && by(bundle_ids, pids),
            Self::System {
                exclude_bundle_ids,
                exclude_pids,
            } => pid == own_pid || by(exclude_bundle_ids, exclude_pids),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
/// The processes a tap description lists: the ones captured for `Apps`, the ones left out for
/// `System`. This process is never captured. Sorted by object ID, so two selections compare.
pub(crate) fn select<'a>(
    target: &CaptureTarget,
    processes: &'a [ProcessRef],
    own_pid: i32,
) -> Vec<&'a ProcessRef> {
    let mut selected: Vec<_> = processes
        .iter()
        .filter(|p| {
            target.lists(
                p.pid,
                own_pid,
                [p.bundle_id.as_deref(), p.app_bundle_id.as_deref()],
                bundle_matches,
            )
        })
        .collect();
    selected.sort_by_key(|p| p.object_id);
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(object_id: u32, pid: i32, bundle_id: Option<&str>) -> ProcessRef {
        ProcessRef {
            object_id,
            pid,
            bundle_id: bundle_id.map(str::to_owned),
            app_bundle_id: None,
        }
    }

    #[test]
    fn helpers_belong_to_their_app() {
        assert!(bundle_matches("com.google.Chrome", "com.google.Chrome"));
        assert!(bundle_matches(
            "com.google.Chrome.helper",
            "com.google.Chrome"
        ));
        assert!(!bundle_matches(
            "com.google.Chromecast",
            "com.google.Chrome"
        ));
        assert!(!bundle_matches("com.google", "com.google.Chrome"));
    }

    #[test]
    fn apps_select_by_bundle_and_pid_never_self() {
        let procs = [
            p(30, 300, Some("us.zoom.xos")),
            p(10, 100, Some("com.google.Chrome.helper")),
            p(20, 200, None),
            p(40, 400, Some("com.google.Chrome")),
        ];
        let target = CaptureTarget::Apps {
            bundle_ids: vec!["com.google.Chrome".into()],
            pids: vec![200, 400],
        };
        let ids: Vec<u32> = select(&target, &procs, 400)
            .iter()
            .map(|p| p.object_id)
            .collect();
        assert_eq!(ids, vec![10, 20]);
    }

    #[test]
    fn a_process_belongs_to_the_app_it_works_for() {
        let mut gpu = p(50, 500, Some("com.apple.WebKit.GPU"));
        gpu.app_bundle_id = Some("com.apple.Safari".into());
        let procs = [gpu, p(60, 600, Some("com.apple.WebKit.GPU"))];
        let target = CaptureTarget::Apps {
            bundle_ids: vec!["com.apple.Safari".into()],
            pids: vec![],
        };
        let ids: Vec<u32> = select(&target, &procs, 1)
            .iter()
            .map(|p| p.object_id)
            .collect();
        assert_eq!(ids, vec![50]);
    }

    #[test]
    fn system_excludes_self_and_the_listed() {
        let procs = [
            p(1, 100, Some("com.apple.Music")),
            p(2, 200, None),
            p(3, 300, None),
        ];
        let target = CaptureTarget::System {
            exclude_bundle_ids: vec!["com.apple.Music".into()],
            exclude_pids: vec![],
        };
        let ids: Vec<u32> = select(&target, &procs, 300)
            .iter()
            .map(|p| p.object_id)
            .collect();
        assert_eq!(ids, vec![1, 3]);
    }

    #[test]
    fn validates_the_config() {
        let apps = CaptureTarget::Apps {
            bundle_ids: vec!["us.zoom.xos".into()],
            pids: vec![],
        };
        assert!(CaptureConfig::new(apps.clone()).validate().is_ok());
        let none = CaptureTarget::Apps {
            bundle_ids: vec![],
            pids: vec![],
        };
        assert!(CaptureConfig::new(none).validate().is_err());
        let mut config = CaptureConfig::new(apps);
        config.channels = 3;
        assert!(config.validate().is_err());
        config.channels = 1;
        config.buffer_ms = 10;
        assert!(config.validate().is_err());
    }
}
