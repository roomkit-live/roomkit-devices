use std::time::Duration;

/// The capture path that supplied the samples, including during silence and overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    LocalMicrophone,
    ApplicationOutput,
    SystemOutput,
}

impl AudioSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalMicrophone => "local_microphone",
            Self::ApplicationOutput => "application_output",
            Self::SystemOutput => "system_output",
        }
    }
}

/// A block of interleaved signed 16-bit PCM, as RoomKit's `AudioFrame` carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub audio_source: AudioSource,
    /// Interleaved samples: `frames() * channels` of them.
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    /// When the first sample was heard, in nanoseconds of the host's monotonic clock — on macOS
    /// `mach_absolute_time`, the clock behind Python's `time.monotonic_ns()`. Frames from two
    /// devices of this library line up on it.
    pub timestamp_ns: u64,
}

impl AudioFrame {
    /// Samples per channel.
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames() as f64 / f64::from(self.sample_rate))
    }

    /// The samples as little-endian bytes (`s16le`).
    pub fn to_le_bytes(&self) -> Vec<u8> {
        self.samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_frames_per_channel() {
        let frame = AudioFrame {
            audio_source: AudioSource::LocalMicrophone,
            samples: vec![1, -1, 2, -2],
            sample_rate: 16_000,
            channels: 2,
            timestamp_ns: 0,
        };
        assert_eq!(frame.frames(), 2);
        assert_eq!(frame.to_le_bytes(), vec![1, 0, 255, 255, 2, 0, 254, 255]);
        assert_eq!(frame.duration(), Duration::from_micros(125));
    }
}
