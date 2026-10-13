use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

use crate::{Error, Result};

/// Turns what a device delivers — interleaved `f32` at its own rate and channel count — into
/// frames of a fixed duration at the rate and channel count the caller asked for.
///
/// Channels are mixed first (cheaper at any rate), then resampled. Runs on a worker or caller
/// thread, never on the real-time audio thread.
pub(crate) struct FrameConverter {
    src_rate: u32,
    src_channels: usize,
    dst_rate: u32,
    dst_channels: usize,
    frame_len: usize,
    /// Mixed to `dst_channels`, still at `src_rate`, waiting for enough to fill a frame.
    pending: Vec<f32>,
    resampler: Option<Fft<f32>>,
    out: Vec<f32>,
    /// Output frames (per channel) emitted so far.
    emitted: u64,
    /// Source frames fed so far, silence from `flush` included.
    fed: u64,
    /// `fed` when the last flush ended: nothing new to flush while it has not moved.
    flushed: u64,
}

impl FrameConverter {
    pub(crate) fn new(
        src_rate: u32,
        src_channels: usize,
        dst_rate: u32,
        dst_channels: usize,
        frame_ms: u32,
    ) -> Result<Self> {
        if src_rate == 0 || src_channels == 0 {
            return Err(Error::InvalidConfig(format!(
                "the device reports {src_rate} Hz with {src_channels} channels"
            )));
        }
        if !(1..=2).contains(&dst_channels) {
            return Err(Error::InvalidConfig(format!(
                "channels must be 1 or 2, not {dst_channels}"
            )));
        }
        let frame_len = (u64::from(dst_rate) * u64::from(frame_ms) / 1000) as usize;
        if frame_len == 0 {
            return Err(Error::InvalidConfig(format!(
                "{frame_ms} ms at {dst_rate} Hz is not a single sample"
            )));
        }
        let resampler = if src_rate == dst_rate {
            None
        } else {
            let resampler = Fft::<f32>::new(
                src_rate as usize,
                dst_rate as usize,
                frame_len,
                dst_channels,
                FixedSync::Output,
            )
            .map_err(|e| Error::InvalidConfig(format!("{src_rate} Hz → {dst_rate} Hz: {e}")))?;
            Some(resampler)
        };
        Ok(Self {
            src_rate,
            src_channels,
            dst_rate,
            dst_channels,
            frame_len,
            pending: Vec::with_capacity(4 * frame_len * dst_channels),
            resampler,
            out: vec![0.0; frame_len * dst_channels],
            emitted: 0,
            fed: 0,
            flushed: 0,
        })
    }

    /// How late the output runs behind the input, in output frames (the resampler's filter).
    pub(crate) fn delay_frames(&self) -> usize {
        self.resampler.as_ref().map_or(0, |r| r.output_delay())
    }

    pub(crate) fn src_rate(&self) -> u32 {
        self.src_rate
    }

    pub(crate) fn dst_rate(&self) -> u32 {
        self.dst_rate
    }

    /// Feeds interleaved source samples. `emit` receives each finished frame (interleaved,
    /// `frame_len * dst_channels` samples in [-1, 1]) and the index of its first output frame.
    pub(crate) fn push(&mut self, input: &[f32], mut emit: impl FnMut(&[f32], u64)) -> Result<()> {
        self.mix_into_pending(input);
        let ch = self.dst_channels;
        loop {
            let need = match &self.resampler {
                Some(r) => r.input_frames_next(),
                None => self.frame_len,
            };
            if self.pending.len() < need * ch {
                return Ok(());
            }
            let Self {
                pending,
                resampler,
                out,
                frame_len,
                ..
            } = self;
            match resampler {
                None => out.copy_from_slice(&pending[..need * ch]),
                Some(r) => {
                    let input = InterleavedSlice::new(&pending[..need * ch], ch, need)
                        .map_err(|e| Error::Stream(e.to_string()))?;
                    let mut output = InterleavedSlice::new_mut(out, ch, *frame_len)
                        .map_err(|e| Error::Stream(e.to_string()))?;
                    r.process_into_buffer(&input, &mut output, None)
                        .map_err(|e| Error::Stream(e.to_string()))?;
                }
            }
            pending.drain(..need * ch);
            emit(&self.out, self.emitted);
            self.emitted += self.frame_len as u64;
        }
    }

    /// Pushes silence until everything fed so far has come out, the resampler's delay
    /// included: the end of an utterance would otherwise wait in here for the next one.
    pub(crate) fn flush(&mut self, mut emit: impl FnMut(&[f32], u64)) -> Result<()> {
        if self.fed == self.flushed {
            return Ok(());
        }
        let fed_out = (u128::from(self.fed) * u128::from(self.dst_rate))
            .div_ceil(u128::from(self.src_rate)) as u64;
        let target = fed_out + self.delay_frames() as u64;
        while self.emitted < target {
            let need = match &self.resampler {
                Some(r) => r.input_frames_next(),
                None => self.frame_len,
            };
            let silence = vec![0.0; need * self.src_channels];
            self.push(&silence, &mut emit)?;
        }
        self.flushed = self.fed;
        Ok(())
    }

    fn mix_into_pending(&mut self, input: &[f32]) {
        let (src, dst) = (self.src_channels, self.dst_channels);
        self.fed += (input.len() / src) as u64;
        if src == dst {
            self.pending.extend_from_slice(input);
            return;
        }
        for frame in input.chunks_exact(src) {
            if dst == 1 {
                self.pending.push(frame.iter().sum::<f32>() / src as f32);
            } else {
                // Mono to stereo duplicates; more channels keep the first two.
                for c in 0..dst {
                    self.pending.push(frame[c.min(src - 1)]);
                }
            }
        }
    }
}

/// Host time of output frame `n`, given that source frame `anchor_src` was heard at
/// `anchor_ns`. Uses the nominal rates: the anchor moves with every device callback, so the
/// clocks never get the time to drift apart.
pub(crate) fn output_time_ns(
    n: u64,
    delay: usize,
    src_rate: u32,
    dst_rate: u32,
    anchor_src: u64,
    anchor_ns: u64,
) -> u64 {
    let src_pos = (n as f64 - delay as f64) * f64::from(src_rate) / f64::from(dst_rate);
    let offset_ns = (src_pos - anchor_src as f64) / f64::from(src_rate) * 1e9;
    (i128::from(anchor_ns) + offset_ns.round() as i128).max(0) as u64
}

/// `f32` in [-1, 1] to `i16`, clipped.
pub(crate) fn to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(conv: &mut FrameConverter, input: &[f32]) -> Vec<(Vec<f32>, u64)> {
        let mut frames = Vec::new();
        conv.push(input, |f, n| frames.push((f.to_vec(), n)))
            .unwrap();
        frames
    }

    fn sine(rate: u32, hz: f32, secs: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn same_rate_only_cuts_frames() {
        let mut conv = FrameConverter::new(16_000, 1, 16_000, 1, 20).unwrap();
        let frames = collect(&mut conv, &vec![0.25; 1000]);
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|(f, _)| f.len() == 320));
        assert_eq!(
            frames.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
            vec![0, 320, 640]
        );
        // The remaining 40 samples finish the next frame.
        assert_eq!(collect(&mut conv, &[0.25; 280]).len(), 1);
    }

    #[test]
    fn stereo_mixes_to_mono() {
        let mut conv = FrameConverter::new(16_000, 2, 16_000, 1, 1).unwrap();
        let input: Vec<f32> = (0..16).flat_map(|_| [1.0, 0.0]).collect();
        let frames = collect(&mut conv, &input);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].0.iter().all(|s| (*s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn mono_duplicates_to_stereo() {
        let mut conv = FrameConverter::new(16_000, 1, 16_000, 2, 1).unwrap();
        let frames = collect(&mut conv, &[0.5; 16]);
        assert_eq!(frames[0].0.len(), 32);
    }

    #[test]
    fn resamples_48k_to_16k_keeping_the_level() {
        let mut conv = FrameConverter::new(48_000, 1, 16_000, 1, 20).unwrap();
        let mut frames = Vec::new();
        // Fed in device-sized pieces, as Core Audio delivers them.
        for chunk in sine(48_000, 440.0, 1.0).chunks(512) {
            frames.extend(collect(&mut conv, chunk));
        }
        assert!((48..=50).contains(&frames.len()), "{} frames", frames.len());
        assert!(frames.iter().all(|(f, _)| f.len() == 320));
        let steady: Vec<f32> = frames[5..].iter().flat_map(|(f, _)| f.clone()).collect();
        let level = rms(&steady);
        assert!((level - 0.5 / 2f32.sqrt()).abs() < 0.01, "rms {level}");
    }

    #[test]
    fn resamples_44k1() {
        let mut conv = FrameConverter::new(44_100, 2, 16_000, 1, 20).unwrap();
        let stereo: Vec<f32> = sine(44_100, 300.0, 0.5)
            .iter()
            .flat_map(|s| [*s, *s])
            .collect();
        let frames = collect(&mut conv, &stereo);
        assert!(frames.len() >= 23, "{} frames", frames.len());
    }

    #[test]
    fn flush_lets_the_tail_out() {
        // 24 kHz speech into 48 kHz 10 ms frames: the last samples wait for a full frame.
        let mut conv = FrameConverter::new(24_000, 1, 48_000, 1, 10).unwrap();
        let speech = sine(24_000, 300.0, 0.105);
        let mut frames = collect(&mut conv, &speech);
        let before = frames.len();
        conv.flush(|f, n| frames.push((f.to_vec(), n))).unwrap();
        assert!(frames.len() > before);
        // Everything fed (and the filter delay) is out: 105 ms + delay, in whole 10 ms frames.
        let out_frames = frames.len() * 480;
        assert!(out_frames >= 5_040 + conv.delay_frames(), "{out_frames}");
        // A second flush has nothing left to push.
        let mut more = 0;
        conv.flush(|_, _| more += 1).unwrap();
        assert_eq!(more, 0);
    }

    #[test]
    fn rejects_impossible_configs() {
        assert!(FrameConverter::new(48_000, 1, 16_000, 3, 20).is_err());
        assert!(FrameConverter::new(48_000, 1, 16_000, 1, 0).is_err());
        assert!(FrameConverter::new(0, 1, 16_000, 1, 20).is_err());
    }

    #[test]
    fn times_frames_from_the_anchor() {
        // Source frame 48 000 heard at t = 10 s; 16 kHz output, no delay.
        let ten_s = 10_000_000_000;
        assert_eq!(
            output_time_ns(16_000, 0, 48_000, 16_000, 48_000, ten_s),
            ten_s
        );
        assert_eq!(
            output_time_ns(16_320, 0, 48_000, 16_000, 48_000, ten_s),
            ten_s + 20_000_000
        );
        // A filter delay of 16 output frames moves every frame 1 ms earlier.
        assert_eq!(
            output_time_ns(16_000, 16, 48_000, 16_000, 48_000, ten_s),
            ten_s - 1_000_000
        );
    }

    #[test]
    fn clips_to_i16() {
        assert_eq!(
            to_i16(&[0.0, 1.0, -1.0, 2.0, -2.0]),
            vec![0, 32767, -32767, 32767, -32767]
        );
    }
}
