//! PulseAudio and PipeWire-Pulse. Keep the asynchronous API on the worker
//! so a silent or suspended device can never block stop() in a read.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet, State};
use pulse::def::BufferAttr;
use pulse::error::PAErr;
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation::{Operation, State as OpState};
use pulse::proplist::Proplist;
use pulse::sample::{Format, Spec};
use pulse::stream::{FlagSet as Flags, PeekResult, SeekMode, State as StreamState, Stream};
use pulse::volume::{ChannelVolumes, VolumeLinear};

use crate::desktop::{RATE, Selection, Source, merge_apps, select_outputs};
pub(crate) use crate::desktop::{list_audio_apps, list_input_devices, microphone};
use crate::feed::RtState;
use crate::{AudioApp, CaptureTarget, Error, InputDevice, Result};

// Also used in scripts/microphone-linux.sh.
const MIC: &str = "roomkit_microphone";
const FEED: &str = "roomkit_feed";
const TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn monotonic_ns() -> Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is writable for the duration of clock_gettime.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return Err(Error::Stream(std::io::Error::last_os_error().to_string()));
    }
    Ok(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
}

impl From<PAErr> for Error {
    fn from(error: PAErr) -> Self {
        Self::Stream(format!("PulseAudio: {error}"))
    }
}

pub(crate) struct Session {
    context: Context,
    mainloop: Mainloop,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub(crate) struct Output {
    index: u32,
    pid: i32,
    monitor: String,
}

pub(crate) struct Cable {
    pub(crate) feed: String,
    pub(crate) name: String,
    index: u32,
}

struct Sink {
    index: u32,
    name: String,
    monitor: String,
    description: String,
}

struct Playback {
    index: u32,
    sink: u32,
    app: AudioApp,
    level: Option<Level>,
}

// The callback only borrows the server's info for one invocation. Project
// each item to owned data before pumping the next mainloop iteration.
macro_rules! list {
    ($session:expr, $method:ident, |$info:ident| $item:expr) => {{
        let items = Rc::new(RefCell::new(Vec::new()));
        let out = items.clone();
        let complete = Rc::new(Cell::new(false));
        let done = complete.clone();
        let op = $session
            .context
            .introspect()
            .$method(move |result| match result {
                ListResult::Item($info) => out.borrow_mut().push($item),
                ListResult::End => done.set(true),
                ListResult::Error => (),
            });
        $session.wait(op)?;
        if !complete.get() {
            return Err($session.context.errno().into());
        }
        items.take()
    }};
}

impl Session {
    pub(crate) fn connect() -> Result<Self> {
        let mainloop =
            Mainloop::new().ok_or_else(|| Error::Stream("PulseAudio mainloop".into()))?;
        let mut context = Context::new(&mainloop, "RoomKit Devices")
            .ok_or_else(|| Error::Stream("PulseAudio context".into()))?;
        context.connect(None, FlagSet::NOFLAGS, None)?;
        let mut session = Self { context, mainloop };
        let start = Instant::now();
        while session.context.get_state() != State::Ready {
            session.step(start)?;
        }
        Ok(session)
    }

    pub(crate) fn pump(&mut self) -> Result<()> {
        // One iteration can dispatch only part of a packet. Drain a bounded
        // batch before sleeping or we fall behind small PipeWire quanta.
        for _ in 0..64 {
            let IterateResult::Success(events) = self.mainloop.iterate(false) else {
                return Err(self.context.errno().into());
            };
            if matches!(self.context.get_state(), State::Failed | State::Terminated) {
                return Err(self.context.errno().into());
            }
            if events == 0 {
                break;
            }
        }
        Ok(())
    }

    fn step(&mut self, start: Instant) -> Result<()> {
        if start.elapsed() >= TIMEOUT {
            return Err(Error::Stream("PulseAudio server timed out".into()));
        }
        self.pump()?;
        std::thread::sleep(Duration::from_micros(100));
        Ok(())
    }

    fn wait<T: ?Sized>(&mut self, op: Operation<T>) -> Result<()> {
        let start = Instant::now();
        while op.get_state() == OpState::Running {
            self.step(start)?;
        }
        if op.get_state() != OpState::Done {
            return Err(self.context.errno().into());
        }
        Ok(())
    }

    fn defaults(&mut self) -> Result<(Option<String>, Option<String>)> {
        let results = Rc::new(RefCell::new((None, None)));
        let out = results.clone();
        let op = self.context.introspect().get_server_info(move |info| {
            out.replace((
                info.default_source_name.as_deref().map(str::to_owned),
                info.default_sink_name.as_deref().map(str::to_owned),
            ));
        });
        self.wait(op)?;
        Ok(results.take())
    }

    fn sinks(&mut self) -> Result<Vec<Sink>> {
        Ok(list!(self, get_sink_info_list, |s| Sink {
            index: s.index,
            name: s.name.as_deref().unwrap_or_default().to_owned(),
            monitor: s
                .monitor_source_name
                .as_deref()
                .unwrap_or_default()
                .to_owned(),
            description: s.description.as_deref().unwrap_or_default().to_owned(),
        }))
    }

    fn sources(&mut self) -> Result<Vec<(u32, InputDevice)>> {
        let default = self.defaults()?.0;
        let sources = list!(self, get_source_info_list, |s| {
            let uid = s.name.as_deref().unwrap_or_default();
            (s.monitor_of_sink.is_none() && !uid.is_empty()).then(|| {
                (
                    s.index,
                    InputDevice {
                        uid: uid.to_owned(),
                        name: s.description.as_deref().unwrap_or(uid).to_owned(),
                        channels: s.sample_spec.channels.into(),
                        sample_rate: s.sample_spec.rate,
                        is_default: default.as_deref() == Some(uid),
                    },
                )
            })
        });
        Ok(sources.into_iter().flatten().collect())
    }

    pub(crate) fn inputs(&mut self) -> Result<Vec<InputDevice>> {
        Ok(self
            .sources()?
            .into_iter()
            .map(|(_, device)| device)
            .filter(|d| d.uid != MIC && d.uid != FEED)
            .collect())
    }

    pub(crate) fn cable(&mut self) -> Result<Option<Cable>> {
        if !self.sinks()?.iter().any(|s| s.name == FEED) {
            return Ok(None);
        }
        Ok(self
            .sources()?
            .into_iter()
            .find(|(_, d)| d.uid == MIC)
            .map(|(index, d)| Cable {
                index,
                feed: FEED.into(),
                name: d.name,
            }))
    }

    fn playback(&mut self) -> Result<Vec<Playback>> {
        let streams = list!(self, get_sink_input_info_list, |s| {
            app(&s.proplist, !s.corked, false).map(|app| Playback {
                app,
                index: s.index,
                sink: s.sink,
                level: (s.has_volume && s.volume_writable).then_some(s.volume),
            })
        });
        Ok(streams.into_iter().flatten().collect())
    }

    pub(crate) fn apps(&mut self, virtual_only: bool) -> Result<Vec<AudioApp>> {
        let index = if virtual_only {
            Some(self.cable()?.ok_or(microphone::MISSING)?.index)
        } else {
            None
        };
        let inputs = self.sources()?;
        let recording = list!(self, get_source_output_info_list, |s| {
            if inputs.iter().any(|(id, _)| *id == s.source) && index.is_none_or(|id| id == s.source)
            {
                app(&s.proplist, false, !s.corked)
            } else {
                None
            }
        });
        let mut streams: Vec<_> = recording.into_iter().flatten().collect();
        if virtual_only {
            streams.retain(|a| a.is_recording && a.pid != std::process::id() as i32);
        } else {
            streams.extend(self.playback()?.into_iter().map(|p| p.app));
        }
        Ok(merge_apps(streams))
    }

    pub(crate) fn select(&mut self, target: &CaptureTarget) -> Result<Selection> {
        let monitors: HashMap<_, _> = self
            .sinks()?
            .into_iter()
            .filter(|s| s.name != FEED && !s.monitor.is_empty())
            .map(|s| (s.index, s.monitor))
            .collect();
        let streams = self
            .playback()?
            .into_iter()
            .filter_map(|p| {
                let monitor = monitors.get(&p.sink)?.clone();
                Some((
                    Output {
                        index: p.index,
                        monitor,
                        pid: p.app.pid,
                    },
                    p.app,
                ))
            })
            .collect();
        Ok(select_outputs(target, streams))
    }

    fn stream(&mut self, channels: u16) -> Result<Stream> {
        let spec = Spec {
            format: Format::FLOAT32NE,
            channels: channels as u8,
            rate: RATE,
        };
        Stream::new(&mut self.context, "RoomKit", &spec, None)
            .ok_or_else(|| self.context.errno().into())
    }

    fn ready(&mut self, stream: &Stream) -> Result<()> {
        let start = Instant::now();
        loop {
            match stream.get_state() {
                StreamState::Ready => return Ok(()),
                StreamState::Failed | StreamState::Terminated => {
                    return Err(self.context.errno().into());
                }
                _ => self.step(start)?,
            }
        }
    }

    pub(crate) fn record(&mut self, source: &Source, channels: u16) -> Result<Recorder> {
        let mut stream = self.stream(channels)?;
        let device = match source {
            Source::Input(uid) => uid,
            Source::Output(output) => {
                // A plain sink monitor would also pick up our voice and excluded apps.
                stream.set_monitor_stream(output.index)?;
                &output.monitor
            }
        };
        let attr = BufferAttr {
            fragsize: RATE / 100 * 4 * u32::from(channels),
            maxlength: u32::MAX,
            ..Default::default()
        };
        stream.connect_record(
            Some(device),
            Some(&attr),
            Flags::ADJUST_LATENCY | Flags::DONT_MOVE,
        )?;
        self.ready(&stream)?;
        Ok(Recorder(stream))
    }

    pub(crate) fn player(&mut self, feed: &str) -> Result<Player> {
        let mut stream = self.stream(1)?;
        let attr = BufferAttr {
            tlength: RATE / 25 * 4,
            minreq: RATE / 100 * 4,
            maxlength: u32::MAX,
            prebuf: u32::MAX,
            fragsize: u32::MAX,
        };
        stream.connect_playback(
            Some(feed),
            Some(&attr),
            Flags::ADJUST_LATENCY | Flags::DONT_MOVE,
            None,
            None,
        )?;
        self.ready(&stream)?;
        Ok(Player {
            stream,
            bytes: Vec::new(),
        })
    }

    pub(crate) fn output_name(&mut self) -> Result<String> {
        let default = self.defaults()?.1;
        self.sinks()?
            .into_iter()
            .find(|s| Some(&s.name) == default.as_ref())
            .map(|s| s.description)
            .ok_or_else(|| Error::Stream("no default output".into()))
    }

    pub(crate) fn volumes(&mut self) -> Result<Vec<Volume>> {
        self.pump()?;
        let feed = self
            .sinks()?
            .into_iter()
            .find(|s| s.name == FEED)
            .map(|s| s.index);
        Ok(self
            .playback()?
            .into_iter()
            .filter(|p| Some(p.sink) != feed)
            .filter_map(|p| {
                Some(Volume {
                    id: format!("{}:{}", p.index, p.app.pid),
                    index: p.index,
                    app: p.app,
                    level: p.level?,
                })
            })
            .collect())
    }
}

fn app(properties: &Proplist, is_playing: bool, is_recording: bool) -> Option<AudioApp> {
    // Anonymous module streams have no reliable owner. Never guess a PID or
    // monitor the entire sink in their place.
    let pid = properties
        .get_str("application.process.id")
        .or_else(|| properties.get_str("pipewire.sec.pid"))?
        .parse::<i32>()
        .ok()?;
    if pid <= 0 {
        return None;
    }
    let binary = properties
        .get_str("application.process.binary")
        .filter(|s| !s.is_empty());
    let name = properties
        .get_str("application.name")
        .or_else(|| binary.clone())
        .unwrap_or_else(|| pid.to_string());
    let bundle_id = properties
        .get_str("application.id")
        .filter(|s| !s.is_empty())
        .or(binary);
    Some(AudioApp {
        pid,
        app_pid: pid,
        name,
        bundle_id,
        app_bundle_id: None,
        is_playing,
        is_recording,
    })
}

pub(crate) struct Recorder(Stream);

impl Recorder {
    pub(crate) fn ended(&self) -> bool {
        matches!(
            self.0.get_state(),
            StreamState::Terminated | StreamState::Failed
        )
    }

    pub(crate) fn drain(&mut self, pending: &mut VecDeque<f32>) -> Result<()> {
        if self.ended() {
            return Err(Error::Stream("PulseAudio input disconnected".into()));
        }
        loop {
            match self.0.peek()? {
                PeekResult::Empty => return Ok(()),
                PeekResult::Hole(bytes) => pending.resize(pending.len() + bytes / 4, 0.0),
                PeekResult::Data(bytes) => pending.extend(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(f32::from_ne_bytes),
                ),
            }
            self.0.discard()?;
        }
    }
}

pub(crate) struct Player {
    stream: Stream,
    bytes: Vec<u8>,
}

impl Player {
    pub(crate) fn play(&mut self, rt: &mut RtState) -> Result<()> {
        if self.stream.get_state() != StreamState::Ready {
            return Err(Error::Stream("PulseAudio feed disconnected".into()));
        }
        let room = self.stream.writable_size().unwrap_or_default() / 4;
        let mut samples = [0.0; RATE as usize / 100];
        let count = room.min(samples.len());
        if count > 0 {
            rt.render(&mut samples[..count]);
            self.bytes.clear();
            self.bytes
                .extend(samples[..count].iter().flat_map(|s| s.to_ne_bytes()));
            self.stream.write_copy(&self.bytes, 0, SeekMode::Relative)?;
        }
        Ok(())
    }
}

pub(crate) type Level = ChannelVolumes;
pub(crate) struct Volume {
    pub(crate) id: String,
    pub(crate) app: AudioApp,
    pub(crate) level: Level,
    index: u32,
}

impl Volume {
    pub(crate) fn apply(
        &self,
        session: &mut Session,
        mut original: Level,
        gain: f32,
    ) -> Result<Level> {
        original.sw_multiply_scalar(VolumeLinear(f64::from(gain)).into());
        if original != self.level {
            let success = Rc::new(Cell::new(false));
            let result = success.clone();
            let op = session.context.introspect().set_sink_input_volume(
                self.index,
                &original,
                Some(Box::new(move |ok| result.set(ok))),
            );
            session.wait(op)?;
            if !success.get() {
                return Err(session.context.errno().into());
            }
        }
        Ok(original)
    }
}
