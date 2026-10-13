//! Prints the level of what an application plays, once a second.
//!
//!     cargo run --example levels -- us.zoom.xos        # by bundle ID
//!     cargo run --example levels -- 4242              # by process ID
//!     cargo run --example levels                      # everything but this process

use std::time::{Duration, Instant};

use roomkit_devices::{AppAudioCapture, CaptureConfig, CaptureTarget};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: u64 = std::env::var("SECONDS_TO_RUN")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let target = if args.is_empty() {
        CaptureTarget::System {
            exclude_bundle_ids: vec![],
            exclude_pids: vec![],
        }
    } else {
        let (pids, bundle_ids): (Vec<_>, Vec<_>) =
            args.iter().partition(|a| a.parse::<i32>().is_ok());
        CaptureTarget::Apps {
            bundle_ids: bundle_ids.into_iter().cloned().collect(),
            pids: pids.iter().map(|p| p.parse().unwrap()).collect(),
        }
    };
    let capture = AppAudioCapture::start(CaptureConfig::new(target))?;
    println!(
        "source {:?}, matched {:?}",
        capture.source_format(),
        capture.matched_pids()
    );
    let start = Instant::now();
    let (mut sum, mut count, mut frames, mut last_ts) = (0f64, 0u64, 0u32, 0u64);
    while start.elapsed() < Duration::from_secs(seconds) {
        let Some(frame) = capture.read(Some(Duration::from_millis(200)))? else {
            continue;
        };
        for s in &frame.samples {
            sum += f64::from(*s) * f64::from(*s);
        }
        count += frame.samples.len() as u64;
        frames += 1;
        last_ts = frame.timestamp_ns;
        if frames % 50 == 0 {
            let rms = (sum / count.max(1) as f64).sqrt();
            println!(
                "{frames:5} frames  rms {rms:7.1}  matched {:?}  ts {last_ts}",
                capture.matched_pids()
            );
            (sum, count) = (0.0, 0);
        }
    }
    capture.stop();
    println!(
        "{frames} frames, dropped {}, overruns {}, last ts {last_ts}",
        capture.dropped_frames(),
        capture.overruns()
    );
    Ok(())
}
