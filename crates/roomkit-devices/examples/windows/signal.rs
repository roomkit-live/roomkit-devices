//! Analyze 20 ms windows. Phase is arbitrary because capture starts first.
use std::f32::consts::TAU;

pub const RATE: usize = 48_000;
const BLOCK: usize = RATE / 50;
pub const FREQUENCIES: [usize; 2] = [700, 1300];

pub fn tone(hz: usize) -> Vec<i16> {
    (0..RATE / 2)
        .map(|i| (6000.0 * (TAU * hz as f32 * i as f32 / RATE as f32).sin()) as i16)
        .collect()
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt()
}

fn at_frequency(samples: &[f32], hz: usize) -> f32 {
    let mut sine = 0.0;
    let mut cosine = 0.0;
    for (i, &sample) in samples.iter().enumerate() {
        let phase = TAU * hz as f32 * i as f32 / RATE as f32;
        let (sin, cos) = phase.sin_cos();
        sine += sample * sin;
        cosine += sample * cos;
    }
    std::f32::consts::SQRT_2 * sine.hypot(cosine) / samples.len() as f32
}

pub fn check(samples: &[f32], hz: usize) -> Result<usize, &'static str> {
    if samples.len() < RATE || samples.iter().any(|v| !v.is_finite()) {
        return Err("missing or corrupt capture samples");
    }
    if rms(&samples[..BLOCK * 5]) > 0.001 {
        return Err("unexpected audio before playback");
    }
    if rms(&samples[samples.len() - BLOCK * 10..]) > 0.001 {
        return Err("audio remained after closing the writer");
    }
    let hits = samples
        .as_chunks::<BLOCK>()
        .0
        .iter()
        .filter(|&block| {
            let level = rms(block);
            level > 0.005 && at_frequency(block, hz) > 0.85 * level
        })
        .count();
    // Expect 25 blocks. Allow the two partial edges and a few scheduling gaps.
    if !(19..=26).contains(&hits) {
        let peak = samples.iter().fold(0_f32, |p, x| p.max(x.abs()));
        let active = samples
            .as_chunks::<BLOCK>()
            .0
            .iter()
            .filter(|&b| rms(b) > 0.005)
            .count();
        eprintln!("{hz} Hz: {hits} matching blocks, {active} active blocks, peak {peak:.4}");
        return Err("wrong frequency, duration or too many dropouts");
    }
    Ok(hits * 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_frequency_and_silence_independent_of_initial_phase() {
        for hz in FREQUENCIES {
            let mut pcm = vec![0.0; RATE / 4 + 233];
            pcm.extend(tone(hz).iter().map(|&v| v as f32 / 32768.0));
            pcm.extend(vec![0.0; RATE / 2]);
            assert!(check(&pcm, hz).is_ok());
            assert!(check(&pcm, hz + 300).is_err());
            let end = pcm.len() - BLOCK;
            pcm[end..].fill(0.1);
            assert!(check(&pcm, hz).is_err());
            pcm[end..].fill(0.0);
            pcm[..BLOCK].fill(0.1);
            assert!(check(&pcm, hz).is_err());
        }
    }

    #[test]
    fn rejects_stalled_capture_dropouts_and_nonfinite_data() {
        assert!(check(&[], 700).is_err());
        let mut pcm = vec![0.0; RATE];
        assert!(check(&pcm, 700).is_err());
        pcm[BLOCK * 6..BLOCK * 7].fill(f32::NAN);
        assert!(check(&pcm, 700).is_err());
        pcm[BLOCK * 6..BLOCK * 16].copy_from_slice(
            &tone(700)[..BLOCK * 10]
                .iter()
                .map(|&v| v as f32 / 32768.0)
                .collect::<Vec<_>>(),
        );
        assert!(check(&pcm, 700).is_err());
    }
}
