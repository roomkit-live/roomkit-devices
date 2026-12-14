//! Shared worker lifecycle and device selection for PulseAudio and WASAPI.
//! The session and all its native objects live and die on one thread.
pub(crate) mod capture;
pub(crate) mod ducking;
pub(crate) mod microphone;

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::platform::{Output, Session};
use crate::{AudioApp, CaptureTarget, Error, InputDevice, Result};

pub(crate) const RATE: u32 = 48_000;
const POLL: Duration = Duration::from_millis(3);
const REFRESH: Duration = Duration::from_millis(150);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    // Only the result of opening the devices crosses threads. In particular, S
    // can own COM interfaces and a PulseAudio mainloop without being Send.
    fn start<S, T: Send + 'static>(
        name: &str,
        open: impl FnOnce() -> Result<(S, T)> + Send + 'static,
        mut poll: impl FnMut(&mut S) -> Result<()> + Send + 'static,
        finish: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Result<(Self, T)> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let (mut state, value) = match open() {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        return;
                    }
                };
                if tx.send(Ok(value)).is_err() {
                    return;
                }
                // A backend panic must wake a blocked read or restore as well.
                // Never reuse the native session after an unwind.
                let result = catch_unwind(AssertUnwindSafe(move || -> Result<()> {
                    while !stopping.load(Ordering::Acquire) {
                        poll(&mut state)?;
                        thread::park_timeout(POLL);
                    }
                    Ok(())
                }));
                finish(match result {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("audio worker panicked".into()),
                });
            })
            .map_err(|e| Error::Stream(e.to_string()))?;
        let worker = Self {
            stop,
            handle: Some(handle),
        };
        let result = rx
            .recv()
            .map_err(|_| Error::Stream(format!("{name} failed to start")))??;
        Ok((worker, result))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Take ownership of the handle to join it before returning to the caller.
        // The worker never holds a reference to this owner.
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

pub(crate) fn list_input_devices() -> Result<Vec<InputDevice>> {
    Session::connect()?.inputs()
}

fn resolve(session: &mut Session, uid: Option<&str>) -> Result<InputDevice> {
    session
        .inputs()?
        .into_iter()
        .find(|input| uid.map_or(input.is_default, |uid| input.uid == uid))
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "no input device matches {}",
                uid.unwrap_or("the default input")
            ))
        })
}

pub(crate) fn list_audio_apps() -> Result<Vec<AudioApp>> {
    Session::connect()?.apps(false)
}

// Combine multiple playback and recording streams into one public entry per PID.
pub(crate) fn merge_apps(streams: impl IntoIterator<Item = AudioApp>) -> Vec<AudioApp> {
    let mut apps = BTreeMap::<i32, AudioApp>::new();
    for app in streams {
        apps.entry(app.pid)
            .and_modify(|old| {
                old.is_playing |= app.is_playing;
                old.is_recording |= app.is_recording;
            })
            .or_insert(app);
    }
    apps.into_values().collect()
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(crate) enum Source {
    Input(String),
    Output(Output),
}

pub(crate) struct Selection {
    pub(crate) sources: Vec<Source>,
    pub(crate) matched: Vec<i32>,
}

/// PulseAudio application IDs and executable names are exact. Windows
/// executable names are case-insensitive.
fn listed(target: &CaptureTarget, app: &AudioApp) -> bool {
    target.lists(
        app.pid,
        std::process::id() as i32,
        [app.bundle_id.as_deref(), app.app_bundle_id.as_deref()],
        |id, wanted| {
            if cfg!(target_os = "windows") {
                id.eq_ignore_ascii_case(wanted)
            } else {
                id == wanted
            }
        },
    )
}

pub(crate) fn select_outputs(
    target: &CaptureTarget,
    streams: Vec<(Output, AudioApp)>,
) -> Selection {
    let system = matches!(target, CaptureTarget::System { .. });
    let mut matched = Vec::new();
    let mut sources = Vec::new();
    for (output, app) in streams {
        let selected = listed(target, &app);
        if selected {
            matched.push(app.pid);
        }
        if selected != system {
            sources.push(Source::Output(output));
        }
    }
    matched.sort_unstable();
    matched.dedup();
    Selection { sources, matched }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(pid: i32, playing: bool) -> AudioApp {
        AudioApp {
            pid,
            app_pid: pid,
            name: "browser".into(),
            bundle_id: Some("browser".into()),
            app_bundle_id: None,
            is_playing: playing,
            is_recording: !playing,
        }
    }

    #[test]
    fn merges_streams_without_losing_their_directions() {
        let apps = merge_apps([app(42, true), app(42, false), app(55, true)]);
        assert_eq!(apps.len(), 2);
        assert!(apps[0].is_playing && apps[0].is_recording);
        assert!(!apps[1].is_recording);
    }

    #[test]
    fn include_and_exclude_always_leave_our_own_stream_out() {
        let own = std::process::id() as i32;
        let other = own.wrapping_add(1);
        let apps = CaptureTarget::Apps {
            bundle_ids: vec!["browser".into()],
            pids: vec![own],
        };
        let system = CaptureTarget::System {
            exclude_bundle_ids: vec![],
            exclude_pids: vec![other],
        };
        assert!(!listed(&apps, &app(own, true)));
        assert!(listed(&apps, &app(other, true)));
        assert!(listed(&system, &app(own, true)));
        assert!(listed(&system, &app(other, true)));
        assert!(!listed(&system, &app(other.wrapping_add(1), true)));
    }

    #[test]
    fn worker_reports_startup_and_runtime_errors_separately() {
        let failed = Worker::start(
            "test-open",
            || Err::<((), ()), _>(Error::Closed),
            |_| Ok(()),
            |_| panic!(),
        );
        assert!(matches!(failed, Err(Error::Closed)));
        let (tx, rx) = mpsc::channel();
        let (_worker, value) = Worker::start(
            "test-poll",
            || Ok(((), 10)),
            |_| Err(Error::Stream("disconnected".into())),
            move |failure| tx.send(failure).unwrap(),
        )
        .unwrap();
        assert_eq!(value, 10);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap().as_deref(),
            Some("disconnected")
        );
    }
}
