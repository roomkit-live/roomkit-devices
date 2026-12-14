//! Adjust individual playback sessions, preserving channel balance and manual
//! changes. Never change the endpoint's master volume or our own session.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::{REFRESH, Worker, listed, lock};
use crate::platform::{Level, Session};
use crate::{CaptureTarget, DuckingConfig, Result};

pub(crate) struct Ducker {
    config: DuckingConfig,
    worker: Mutex<Option<Worker>>,
    control: Arc<Mutex<Control>>,
}

#[derive(Default)]
struct Control {
    output: Option<String>,
    error: Option<String>,
    restore: Option<mpsc::Sender<()>>,
}

impl Ducker {
    pub(crate) fn new(config: DuckingConfig) -> Self {
        Self {
            config,
            worker: Mutex::default(),
            control: Arc::default(),
        }
    }

    pub(crate) fn duck(&self) -> Result<()> {
        let mut worker = lock(&self.worker);
        if self.is_ducked() {
            lock(&self.control).restore = None;
            return Ok(());
        }
        drop(worker.take());
        *lock(&self.control) = Control::default();
        let config = self.config.clone();
        let control = self.control.clone();
        let finish = control.clone();
        let (thread, ()) = Worker::start(
            "roomkit-duck",
            move || Ok((Fade::start(config, control)?, ())),
            Fade::poll,
            move |error| {
                let mut state = lock(&finish);
                state.output = None;
                state.restore = None;
                state.error = error;
            },
        )?;
        *worker = Some(thread);
        Ok(())
    }

    pub(crate) fn restore(&self) {
        let (tx, rx) = mpsc::channel();
        {
            let mut state = lock(&self.control);
            if state.output.is_none() || state.restore.is_some() {
                return;
            }
            state.restore = Some(tx);
        }
        if rx.recv().is_ok() {
            let mut worker = lock(&self.worker);
            if lock(&self.control).restore.is_some() {
                drop(worker.take());
            }
        }
    }

    pub(crate) fn close(&self) {
        drop(lock(&self.worker).take());
    }
    pub(crate) fn is_ducked(&self) -> bool {
        lock(&self.control).output.is_some()
    }
    pub(crate) fn output_device(&self) -> Option<String> {
        lock(&self.control).output.clone()
    }
    pub(crate) fn error(&self) -> Option<String> {
        lock(&self.control).error.clone()
    }
    pub(crate) fn underflows(&self) -> u64 {
        // No capture or replay on these platforms.
        0
    }
}

struct Saved {
    original: Level,
    last: Level,
    manual: bool,
}

struct Fade {
    session: Session,
    control: Arc<Mutex<Control>>,
    exclusions: CaptureTarget,
    saved: HashMap<String, Saved>,
    gain: f32,
    target: f32,
    duration: Duration,
    last: Instant,
    restoring: bool,
}

impl Fade {
    fn start(config: DuckingConfig, control: Arc<Mutex<Control>>) -> Result<Self> {
        let target = config.gain();
        let mut fade = Self {
            session: Session::connect()?,
            control,
            exclusions: CaptureTarget::System {
                exclude_bundle_ids: config.exclude_bundle_ids,
                exclude_pids: config.exclude_pids,
            },
            saved: HashMap::new(),
            gain: 1.0,
            target,
            duration: Duration::from_millis(config.fade_ms.into()),
            last: Instant::now(),
            restoring: false,
        };
        let output = fade.session.output_name()?;
        if fade.duration.is_zero() {
            fade.gain = target;
        }
        fade.apply(fade.gain)?;
        lock(&fade.control).output = Some(output);
        Ok(fade)
    }

    fn poll(&mut self) -> Result<()> {
        let restoring = lock(&self.control).restore.is_some();
        if restoring != self.restoring {
            self.restoring = restoring;
            self.last = Instant::now();
        }
        let goal = if restoring { 1.0 } else { self.target };
        let elapsed = self.last.elapsed();
        let interval = if self.gain == goal && !restoring {
            REFRESH
        } else {
            Duration::from_millis(10)
        };
        if elapsed < interval && !(self.duration.is_zero() && restoring) {
            return Ok(());
        }
        self.last = Instant::now();
        let step = if self.duration.is_zero() {
            1.0
        } else {
            (1.0 - self.target) * elapsed.as_secs_f32() / self.duration.as_secs_f32()
        };
        self.gain = goal.clamp(self.gain - step, self.gain + step);
        self.apply(self.gain)?;
        let output = self.session.output_name()?;
        let mut state = lock(&self.control);
        state.output = Some(output);
        if self.gain == 1.0
            && let Some(done) = &state.restore
        {
            let _ = done.send(());
        }
        Ok(())
    }

    fn apply(&mut self, gain: f32) -> Result<()> {
        let volumes = self.session.volumes()?;
        self.saved
            .retain(|id, _| volumes.iter().any(|v| &v.id == id));
        let mut failure = None;
        for volume in volumes {
            if listed(&self.exclusions, &volume.app)
                || (!volume.app.is_playing && !self.saved.contains_key(&volume.id))
            {
                continue;
            }
            let old = self
                .saved
                .entry(volume.id.clone())
                .or_insert_with(|| Saved {
                    original: volume.level,
                    last: volume.level,
                    manual: false,
                });
            if old.last != volume.level {
                old.manual = true;
            }
            if old.manual {
                continue;
            }
            // Try every session even if one disappears while restoring.
            match volume.apply(&mut self.session, old.original, gain) {
                Ok(level) => old.last = level,
                Err(error) => failure = Some(error),
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

impl Drop for Fade {
    fn drop(&mut self) {
        let _ = self.apply(1.0);
    }
}
