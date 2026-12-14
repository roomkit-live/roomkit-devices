//! Both servers accept 48 kHz mono float and convert to the endpoint format.
//! Never fall back to the speakers when the virtual cable is missing.
use std::collections::VecDeque;

use rtrb::{Producer, RingBuffer};

use super::{RATE, Source, Worker, resolve};
use crate::feed::{FeedPlayer, RtState};
use crate::mix::MicMix;
use crate::platform::{Player, Recorder, Session};
use crate::{AudioApp, Error, MicrophoneConfig, Passthrough, Result};

pub(crate) const MISSING: Error = Error::NotInstalled("virtual microphone and feed");

pub(crate) fn installed() -> bool {
    matches!(name(), Ok(Some(_)))
}

pub(crate) fn name() -> Result<Option<String>> {
    Ok(Session::connect()?.cable()?.map(|c| c.name))
}

pub(crate) fn apps() -> Result<Vec<AudioApp>> {
    Session::connect()?.apps(true)
}

pub(crate) struct Devices {
    _worker: Worker,
}

impl FeedPlayer {
    pub(crate) fn open(config: &MicrophoneConfig) -> Result<Self> {
        Self::start(config, (RATE, 1), |mut rt, muted, underflows| {
            let source = config.passthrough.clone();
            let (worker, name) = Worker::start(
                "roomkit-feed",
                move || {
                    let mut session = Session::connect()?;
                    let cable = session.cable()?.ok_or(MISSING)?;
                    let input = match source {
                        Passthrough::Off => None,
                        Passthrough::DefaultInput => Some(resolve(&mut session, None)?),
                        Passthrough::Device(uid) => Some(resolve(&mut session, Some(&uid))?),
                    };
                    let mut relay = None;
                    let mut name = None;
                    if let Some(input) = input {
                        let recorder = session.record(&Source::Input(input.uid), 1)?;
                        let (tx, rx) = RingBuffer::new(RATE as usize / 2);
                        rt.mic = Some(MicMix::new(rx, RATE, 1, muted, underflows));
                        relay = Some((recorder, tx));
                        name = Some(input.name);
                    }
                    let player = session.player(&cable.feed)?;
                    Ok((
                        Feed {
                            player,
                            relay,
                            rt,
                            session,
                            pending: VecDeque::new(),
                        },
                        name,
                    ))
                },
                Feed::poll,
                |_| {},
            )?;
            Ok((Devices { _worker: worker }, name))
        })
    }
}

struct Feed {
    player: Player,
    relay: Option<(Recorder, Producer<f32>)>,
    rt: RtState,
    session: Session,
    pending: VecDeque<f32>,
}

impl Feed {
    fn poll(&mut self) -> Result<()> {
        self.session.pump()?;
        if let Some((recorder, ring)) = &mut self.relay {
            recorder.drain(&mut self.pending)?;
            let count = self.pending.len().min(ring.slots());
            if let Ok(chunk) = ring.write_chunk_uninit(count) {
                chunk.fill_from_iter(self.pending.drain(..count));
            }
            self.pending.clear();
        }
        self.player.play(&mut self.rt)
    }
}
