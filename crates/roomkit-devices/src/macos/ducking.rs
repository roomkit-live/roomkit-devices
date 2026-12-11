//! Lowering what other applications play (macOS 14.2+): a muted tap, played again quieter.
//!
//! A tap of everything but this process, muted while it is read (`MutedWhenTapped`), takes the
//! other applications off the speakers. Its IOProc copies what they play into a ring; the
//! supervisor thread converts it to the default output's format; the output's IOProc plays it
//! again under a gain that fades (`MicMix` keeps the two clocks together, as it does for the
//! passthrough).
//!
//! Nothing stays lowered after this process: a tap belongs to the process that created it, and
//! `MutedWhenTapped` mutes only while the tap is read. When the process ends, however it ends,
//! the system stops reading and destroys the tap, and the applications play directly again.
//!
//! The supervisor owns both IOProcs. It keeps the tap on every other process as they come and
//! go, and follows the default output: a headset connected while lowered gets the sound, as the
//! applications would have sent it there. With no output left, it lets go of the tap first —
//! the applications play directly again — rather than keep them silent.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_core_audio::{
    AudioHardwareDestroyAggregateDevice, AudioObjectAddPropertyListener, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectRemovePropertyListener, CATapMuteBehavior,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyProcessObjectList,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeOutput, kAudioTapPropertyFormat, kAudioTapPropertyUID,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
};
use objc2_foundation::NSUUID;
use rtrb::{Consumer, Producer, RingBuffer};

use super::hal::{IoProc, SYSTEM_OBJECT, check, get, get_string, global, stream_format};
use super::passthrough::MicMix;
use super::permission::audio_capture_permission;
use super::tap::{DestroyTap, Retarget, create_aggregate, describe, process_refs, tap_functions};
use crate::capture::{CaptureTarget, select};
use crate::convert::FrameConverter;
use crate::ducking::DuckingConfig;
use crate::{Error, Permission, Result};

/// How often the supervisor wakes to convert what the tap delivered.
const POLL: Duration = Duration::from_millis(2);
/// The converter's chunk: what the output's ring receives at a time.
const CHUNK_MS: u32 = 5;
/// Room in each ring.
const RING_MS: u32 = 500;
/// The most output frames rendered in one piece; a larger buffer is rendered in parts.
const SCRATCH_FRAMES: usize = 1024;
/// Beyond the fade, how long `restore` waits for the level to come back before letting go.
const RESTORE_GRACE: Duration = Duration::from_millis(500);

const PROCESS_LIST: AudioObjectPropertyAddress = AudioObjectPropertyAddress {
    mSelector: kAudioHardwarePropertyProcessObjectList,
    mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain,
};
const DEFAULT_OUTPUT: AudioObjectPropertyAddress = AudioObjectPropertyAddress {
    mSelector: kAudioHardwarePropertyDefaultOutputDevice,
    mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain,
};

pub(crate) struct Ducker {
    config: DuckingConfig,
    session: Mutex<Option<Arc<Session>>>,
    /// Across sessions, so the count outlives `restore`.
    underflows: Arc<AtomicU64>,
}

impl Ducker {
    pub(crate) fn new(config: DuckingConfig) -> Self {
        Self {
            config,
            session: Mutex::new(None),
            underflows: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn duck(&self) -> Result<()> {
        let mut slot = lock(&self.session);
        if let Some(session) = slot.as_ref()
            && !session.shared.ended.load(Ordering::Acquire)
        {
            // Lowered already, or coming back up: (back) down.
            session.releasing.store(false, Ordering::Release);
            session.shared.set_target(self.config.gain());
            return Ok(());
        }
        // One that ended by itself goes now, before another tap.
        *slot = None;
        if matches!(
            audio_capture_permission(),
            Permission::Denied | Permission::NotDetermined
        ) {
            // A tap that hears nothing would still mute: the applications would go silent.
            return Err(Error::NotPermitted(
                "macOS does not let this app hear other applications (Privacy & Security → \
                 Screen & System Audio Recording)",
            ));
        }
        *slot = Some(Arc::new(Session::start(&self.config, &self.underflows)?));
        Ok(())
    }

    pub(crate) fn restore(&self) {
        let session = {
            let slot = lock(&self.session);
            let Some(session) = slot.clone() else {
                return;
            };
            session.releasing.store(true, Ordering::Release);
            session.shared.set_target(1.0);
            session
        };
        // Outside the lock: `duck` may turn the fade around meanwhile, and keep the session.
        let fade = Duration::from_millis(u64::from(self.config.fade_ms));
        session.wait_restored(Instant::now() + fade + RESTORE_GRACE);
        let mut slot = lock(&self.session);
        if session.releasing.load(Ordering::Acquire)
            && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session))
        {
            *slot = None;
        }
        drop(slot);
        // The last reference, unless `duck` kept it: torn down here, outside the lock.
        drop(session);
    }

    pub(crate) fn close(&self) {
        let session = lock(&self.session).take();
        drop(session);
    }

    pub(crate) fn is_ducked(&self) -> bool {
        lock(&self.session)
            .as_ref()
            .is_some_and(|s| !s.shared.ended.load(Ordering::Acquire))
    }

    pub(crate) fn output_device(&self) -> Option<String> {
        lock(&self.session)
            .as_ref()
            .and_then(|s| lock(&s.shared.output_name).clone())
    }

    pub(crate) fn error(&self) -> Option<String> {
        lock(&self.session)
            .as_ref()
            .and_then(|s| lock(&s.shared.error).clone())
    }

    pub(crate) fn underflows(&self) -> u64 {
        self.underflows.load(Ordering::Relaxed)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Between the ducker, the supervisor, the output's IOProc and the listeners.
struct Shared {
    stop: AtomicBool,
    /// The supervisor gave up (no output left) and let the applications play directly.
    ended: AtomicBool,
    retarget: AtomicBool,
    output_changed: AtomicBool,
    /// The gain the output fades to, and the one it has reached (`f32` bits).
    target: AtomicU32,
    reached: AtomicU32,
    fade_ms: u32,
    underflows: Arc<AtomicU64>,
    output_name: Mutex<Option<String>>,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn new(gain: f32, fade_ms: u32, underflows: Arc<AtomicU64>) -> Self {
        Self {
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            retarget: AtomicBool::new(false),
            output_changed: AtomicBool::new(false),
            target: AtomicU32::new(gain.to_bits()),
            // The replay starts where the applications were, then fades down.
            reached: AtomicU32::new(1f32.to_bits()),
            fade_ms,
            underflows,
            output_name: Mutex::new(None),
            error: Mutex::new(None),
        }
    }

    fn set_target(&self, gain: f32) {
        self.target.store(gain.to_bits(), Ordering::Release);
    }

    fn target(&self) -> f32 {
        f32::from_bits(self.target.load(Ordering::Acquire))
    }

    fn reached(&self) -> f32 {
        f32::from_bits(self.reached.load(Ordering::Acquire))
    }
}

/// One stretch of lowering: the tap, its listeners and the supervisor.
struct Session {
    shared: Arc<Shared>,
    /// `restore` is fading it up, to let go of it.
    releasing: AtomicBool,
    supervisor: Option<JoinHandle<()>>,
    // Held for their `Drop`, after the supervisor is joined, in this order.
    _listeners: Listeners,
    _tap: TapObjects,
}

impl Session {
    fn start(config: &DuckingConfig, underflows: &Arc<AtomicU64>) -> Result<Self> {
        let (create_tap, destroy_tap) = tap_functions().ok_or(Error::Unsupported(
            "lowering other applications before macOS 14.2",
        ))?;
        let shared = Arc::new(Shared::new(
            config.gain(),
            config.fade_ms,
            Arc::clone(underflows),
        ));
        let own_pid = std::process::id() as i32;
        let target = CaptureTarget::System {
            exclude_bundle_ids: config.exclude_bundle_ids.clone(),
            exclude_pids: config.exclude_pids.clone(),
        };
        let processes = process_refs()?;
        let objects: Vec<u32> = select(&target, &processes, own_pid)
            .iter()
            .map(|p| p.object_id)
            .collect();

        // Whatever gets created below is torn down by `tap` and `listeners` if a step fails.
        let mut tap = TapObjects::default();
        let uuid = autoreleasepool(|_| NSUUID::new().UUIDString().to_string());
        let mute = CATapMuteBehavior::MutedWhenTapped;
        let description = describe(&uuid, &objects, true, false, mute);
        let mut tap_id: AudioObjectID = 0;
        // SAFETY: a valid description and out-parameter.
        check("AudioHardwareCreateProcessTap", unsafe {
            create_tap(&description, &mut tap_id)
        })?;
        tap.tap = Some((tap_id, destroy_tap));
        // SAFETY: the property is an AudioStreamBasicDescription.
        let format: AudioStreamBasicDescription =
            unsafe { get(tap_id, global(kAudioTapPropertyFormat), "tap format")? };
        check_float(&format, "the other applications' sound")?;
        let source = (
            format.mSampleRate.round() as u32,
            format.mChannelsPerFrame as usize,
        );
        let tap_uid = get_string(tap_id, global(kAudioTapPropertyUID), "tap uid")?
            .unwrap_or_else(|| uuid.clone());
        let aggregate = create_aggregate(&tap_uid)?;
        tap.aggregate = Some(aggregate);
        let listeners = Listeners::add(&shared)?;

        // The output first: it waits for sound while the tap mutes nothing yet.
        let output = Output::open(&shared, source)?;
        let (raw_tx, raw_rx) = RingBuffer::<f32>::new(ring_len(source.0, source.1));
        // SAFETY: `on_tap` reads its client as a `TapRt`. From here the applications are muted.
        let tap_io = unsafe {
            IoProc::start(
                aggregate,
                TapRt {
                    raw: raw_tx,
                    channels: source.1,
                },
                Some(on_tap),
            )?
        };
        let supervisor = Supervisor {
            shared: Arc::clone(&shared),
            raw: raw_rx,
            source,
            tap_io: Some(tap_io),
            output: Some(output),
            retarget: Retarget {
                tap: tap_id,
                uuid,
                target,
                exclusive: true,
                mono: false,
                mute,
                own_pid,
                objects,
            },
        };
        // On failure the closure, and the supervisor in it, is dropped: unmuted at once.
        let supervisor = thread::Builder::new()
            .name("roomkit-devices-ducking".into())
            .spawn(move || supervisor.run())
            .map_err(|e| Error::Stream(format!("cannot start the ducking thread: {e}")))?;
        Ok(Self {
            shared,
            releasing: AtomicBool::new(false),
            supervisor: Some(supervisor),
            _listeners: listeners,
            _tap: tap,
        })
    }

    /// Until the level is back, the fade turned around, or `deadline`.
    fn wait_restored(&self, deadline: Instant) {
        while Instant::now() < deadline
            && self.releasing.load(Ordering::Acquire)
            && !self.shared.ended.load(Ordering::Acquire)
            && self.shared.reached() < 0.999
        {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 1. The supervisor lets go of the tap's IOProc (the applications play directly
        //    again), then of the output's, and stops touching the tap.
        self.shared.stop.store(true, Ordering::Release);
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.thread().unpark();
            let _ = supervisor.join();
        }
        // 2. Then the listeners are removed and the tap destroyed, as fields drop.
    }
}

/// The tap and its private aggregate device.
#[derive(Default)]
struct TapObjects {
    tap: Option<(AudioObjectID, DestroyTap)>,
    aggregate: Option<AudioObjectID>,
}

impl Drop for TapObjects {
    fn drop(&mut self) {
        // SAFETY: created here, read by nothing any more (the IOProc is gone).
        unsafe {
            if let Some(aggregate) = self.aggregate {
                AudioHardwareDestroyAggregateDevice(aggregate);
            }
            if let Some((tap, destroy_tap)) = self.tap {
                destroy_tap(tap);
            }
        }
    }
}

/// Processes coming and going, and the default output changing.
struct Listeners {
    /// A strong count of `Shared`, released once both listeners are removed.
    client: *mut c_void,
    added: Vec<&'static AudioObjectPropertyAddress>,
}

// SAFETY: `client` is an owned strong count, touched only by `drop`.
unsafe impl Send for Listeners {}
unsafe impl Sync for Listeners {}

impl Listeners {
    fn add(shared: &Arc<Shared>) -> Result<Self> {
        let mut listeners = Self {
            client: Arc::into_raw(Arc::clone(shared))
                .cast_mut()
                .cast::<c_void>(),
            added: Vec::with_capacity(2),
        };
        for address in [&PROCESS_LIST, &DEFAULT_OUTPUT] {
            // SAFETY: `client` stays valid until the listener is removed (`drop`).
            check("AudioObjectAddPropertyListener", unsafe {
                AudioObjectAddPropertyListener(
                    SYSTEM_OBJECT,
                    NonNull::from(address),
                    Some(on_change),
                    listeners.client,
                )
            })?;
            listeners.added.push(address);
        }
        // A process can open audio between the tap's snapshot and the listener.
        shared.retarget.store(true, Ordering::Release);
        Ok(listeners)
    }
}

impl Drop for Listeners {
    fn drop(&mut self) {
        // SAFETY: registered with exactly these arguments; the strong count is ours.
        unsafe {
            for address in &self.added {
                AudioObjectRemovePropertyListener(
                    SYSTEM_OBJECT,
                    NonNull::from(*address),
                    Some(on_change),
                    self.client,
                );
            }
            drop(Arc::from_raw(self.client.cast::<Shared>()));
        }
    }
}

unsafe extern "C-unwind" fn on_change(
    _object: AudioObjectID,
    count: u32,
    addresses: NonNull<AudioObjectPropertyAddress>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` holds a strong count of `Shared` while the listener is registered; the
    // HAL passes `count` addresses.
    let (shared, addresses) = unsafe {
        (
            &*client.cast::<Shared>(),
            slice::from_raw_parts(addresses.as_ptr(), count as usize),
        )
    };
    for address in addresses {
        if address.mSelector == kAudioHardwarePropertyProcessObjectList {
            shared.retarget.store(true, Ordering::Release);
        } else if address.mSelector == kAudioHardwarePropertyDefaultOutputDevice {
            shared.output_changed.store(true, Ordering::Release);
        }
    }
    0
}

/// The supervisor thread: tap → output, the tap kept on its processes, the output followed.
struct Supervisor {
    shared: Arc<Shared>,
    raw: Consumer<f32>,
    /// The tap's rate and channels.
    source: (u32, usize),
    // Released in this order (`drop`): the tap's IOProc, then the output.
    tap_io: Option<IoProc>,
    output: Option<Output>,
    retarget: Retarget,
}

impl Supervisor {
    fn run(mut self) {
        let mut buf = Vec::new();
        while !self.shared.stop.load(Ordering::Acquire) {
            if self.shared.retarget.swap(false, Ordering::AcqRel) {
                autoreleasepool(|_| self.retarget.update());
            }
            if self.shared.output_changed.swap(false, Ordering::AcqRel) {
                // The old output first: never two outputs playing the applications.
                self.output = None;
                match Output::open(&self.shared, self.source) {
                    Ok(output) => self.output = Some(output),
                    Err(e) => return self.end(format!("no output to play them on: {e}")),
                }
            }
            if let Err(e) = self.pump(&mut buf) {
                return self.end(e.to_string());
            }
            thread::park_timeout(POLL);
        }
    }

    /// What the tap delivered, converted into the output's ring.
    fn pump(&mut self, buf: &mut Vec<f32>) -> Result<()> {
        let Some(Output { converter, mix, .. }) = &mut self.output else {
            return Ok(());
        };
        let available = self.raw.slots();
        let n = available - available % self.source.1;
        if n == 0 {
            return Ok(());
        }
        let Ok(chunk) = self.raw.read_chunk(n) else {
            return Ok(());
        };
        let (head, tail) = chunk.as_slices();
        buf.clear();
        buf.extend_from_slice(head);
        buf.extend_from_slice(tail);
        chunk.commit_all();
        converter.push(buf, |samples, _| {
            // The output not taking (stalled): drop rather than queue stale sound.
            if mix.slots() >= samples.len()
                && let Ok(out) = mix.write_chunk_uninit(samples.len())
            {
                out.fill_from_iter(samples.iter().copied());
            }
        })
    }

    /// Gives up: the applications play directly again.
    fn end(mut self, error: String) {
        self.tap_io = None;
        self.output = None;
        *lock(&self.shared.error) = Some(error);
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // Unmuted first: a moment of both is better than a moment of silence.
        drop(self.tap_io.take());
        drop(self.output.take());
        self.shared.ended.store(true, Ordering::Release);
    }
}

/// The default output, playing the applications again.
struct Output {
    /// Holds the `OutRt`: dropped (stopped) first.
    _io: IoProc,
    mix: Producer<f32>,
    converter: FrameConverter,
}

impl Output {
    fn open(shared: &Arc<Shared>, (src_rate, src_channels): (u32, usize)) -> Result<Self> {
        let device = default_output()?
            .ok_or_else(|| Error::Stream("this computer has no output device".into()))?;
        let format = stream_format(device, kAudioObjectPropertyScopeOutput)?
            .ok_or_else(|| Error::Stream("the default output has no output stream".into()))?;
        check_float(&format, "the default output")?;
        let rate = format.mSampleRate.round() as u32;
        let channels = format.mChannelsPerFrame as usize;
        let mixed = channels.min(2);
        let converter = FrameConverter::new(src_rate, src_channels, rate, mixed, CHUNK_MS)?;
        let (mix_tx, mix_rx) = RingBuffer::<f32>::new(ring_len(rate, mixed));
        let rt = OutRt {
            mix: MicMix::new(
                mix_rx,
                rate,
                mixed,
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&shared.underflows),
            ),
            channels,
            mixed,
            gain: shared.reached(),
            step: fade_step(shared.fade_ms, rate),
            scratch: vec![0.0; SCRATCH_FRAMES * mixed],
            shared: Arc::clone(shared),
        };
        // SAFETY: `on_output` reads its client as an `OutRt`.
        let io = unsafe { IoProc::start_output(device, rt, Some(on_output))? };
        let name = get_string(device, global(kAudioObjectPropertyName), "name")
            .ok()
            .flatten();
        *lock(&shared.output_name) = name;
        Ok(Self {
            _io: io,
            mix: mix_tx,
            converter,
        })
    }
}

fn default_output() -> Result<Option<AudioObjectID>> {
    // SAFETY: the property is an AudioObjectID.
    let device: AudioObjectID = unsafe {
        get(
            SYSTEM_OBJECT,
            global(kAudioHardwarePropertyDefaultOutputDevice),
            "default output",
        )?
    };
    Ok((device != 0).then_some(device))
}

/// Packed, interleaved `f32`: what the IOProcs read and write.
fn check_float(format: &AudioStreamBasicDescription, what: &str) -> Result<()> {
    if format.mFormatID != kAudioFormatLinearPCM
        || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
        || format.mBitsPerChannel != 32
        || format.mChannelsPerFrame == 0
        || format.mSampleRate < 1.0
    {
        return Err(Error::Stream(format!(
            "{what} has an unexpected format ({} Hz, {} channels, flags {:#x})",
            format.mSampleRate, format.mChannelsPerFrame, format.mFormatFlags
        )));
    }
    Ok(())
}

fn ring_len(rate: u32, channels: usize) -> usize {
    (rate * RING_MS / 1000) as usize * channels
}

/// The gain's change per output frame: from 1 to 0 in `fade_ms`.
fn fade_step(fade_ms: u32, rate: u32) -> f32 {
    let frames = fade_ms as f32 * rate as f32 / 1000.0;
    if frames < 1.0 { 1.0 } else { 1.0 / frames }
}

/// What the tap's real-time thread owns: it copies, nothing else.
struct TapRt {
    raw: Producer<f32>,
    channels: usize,
}

impl TapRt {
    /// The tap's buffers come last in an aggregate (here they are all of them): one
    /// interleaved buffer, or one buffer per channel.
    fn write(&mut self, buffers: &[AudioBuffer]) {
        let ch = self.channels;
        let (input, planar) = match buffers.last() {
            Some(last) if last.mNumberChannels as usize == ch => (slice::from_ref(last), false),
            _ if ch > 1 && buffers.len() >= ch => (&buffers[buffers.len() - ch..], true),
            _ => return,
        };
        if input
            .iter()
            .any(|b| b.mData.is_null() || (planar && b.mNumberChannels != 1))
        {
            return;
        }
        let frames = input
            .iter()
            .map(|b| b.mDataByteSize as usize / size_of::<f32>() / b.mNumberChannels as usize)
            .min()
            .unwrap_or(0);
        let needed = frames * ch;
        // A supervisor that fell behind loses this buffer; the output rides it out.
        if needed == 0 || self.raw.slots() < needed {
            return;
        }
        let Ok(chunk) = self.raw.write_chunk_uninit(needed) else {
            return;
        };
        if !planar {
            // SAFETY: the buffer holds `needed` floats (checked against its size).
            let data = unsafe { slice::from_raw_parts(input[0].mData.cast::<f32>(), needed) };
            chunk.fill_from_iter(data.iter().copied());
        } else {
            chunk.fill_from_iter((0..frames).flat_map(|i| {
                // SAFETY: each plane holds `frames` floats.
                input
                    .iter()
                    .map(move |b| unsafe { *b.mData.cast::<f32>().add(i) })
            }));
        }
    }
}

unsafe extern "C-unwind" fn on_tap(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the TapRt registered with this IOProc, alive until it is destroyed;
    // only this thread touches it. Core Audio passes a valid list.
    let (rt, buffers) = unsafe {
        let list = input.as_ptr();
        (
            &mut *client.cast::<TapRt>(),
            slice::from_raw_parts((*list).mBuffers.as_ptr(), (*list).mNumberBuffers as usize),
        )
    };
    rt.write(buffers);
    0
}

/// What the output's real-time thread owns: the mix and the fading gain.
struct OutRt {
    mix: MicMix,
    /// The output stream's channels, and the mix's (the first one or two of them).
    channels: usize,
    mixed: usize,
    gain: f32,
    step: f32,
    scratch: Vec<f32>,
    shared: Arc<Shared>,
}

impl OutRt {
    fn render(&mut self, out: &mut [f32]) {
        let target = self.shared.target();
        let (ch, mixed) = (self.channels, self.mixed);
        let frames = out.len() / ch;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(SCRATCH_FRAMES);
            let scratch = &mut self.scratch[..n * mixed];
            scratch.fill(0.0);
            self.mix.mix_into(scratch);
            for (i, frame) in out[done * ch..(done + n) * ch]
                .chunks_exact_mut(ch)
                .enumerate()
            {
                self.gain = toward(self.gain, target, self.step);
                for (c, sample) in frame.iter_mut().enumerate() {
                    *sample = if c < mixed {
                        scratch[i * mixed + c] * self.gain
                    } else {
                        0.0
                    };
                }
            }
            done += n;
        }
        out[frames * ch..].fill(0.0);
        self.shared
            .reached
            .store(self.gain.to_bits(), Ordering::Release);
    }
}

fn toward(gain: f32, target: f32, step: f32) -> f32 {
    if gain < target {
        (gain + step).min(target)
    } else {
        (gain - step).max(target)
    }
}

unsafe extern "C-unwind" fn on_output(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the OutRt registered with this IOProc, alive until it is destroyed;
    // only this thread touches it. Core Audio passes a valid list.
    let (rt, buffers) = unsafe {
        let list = output.as_ptr();
        (
            &mut *client.cast::<OutRt>(),
            slice::from_raw_parts_mut(
                (*list).mBuffers.as_mut_ptr(),
                (*list).mNumberBuffers as usize,
            ),
        )
    };
    // The first stream plays the applications; any other is left silent.
    for (i, buffer) in buffers.iter_mut().enumerate() {
        if buffer.mData.is_null() {
            continue;
        }
        let len = buffer.mDataByteSize as usize / size_of::<f32>();
        // SAFETY: Core Audio's buffer holds `mDataByteSize` bytes of `f32`.
        let out = unsafe { slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), len) };
        if i == 0 && buffer.mNumberChannels as usize == rt.channels {
            rt.render(out);
        } else {
            out.fill(0.0);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz, so `MicMix` waits for 30 frames before playing.
    fn out_rt(channels: usize, mixed: usize, target: f32, step: f32) -> (Producer<f32>, OutRt) {
        let (tx, rx) = RingBuffer::new(4_000);
        let shared = Arc::new(Shared::new(target, 0, Arc::new(AtomicU64::new(0))));
        let rt = OutRt {
            mix: MicMix::new(
                rx,
                1_000,
                mixed,
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&shared.underflows),
            ),
            channels,
            mixed,
            gain: 1.0,
            step,
            scratch: vec![0.0; SCRATCH_FRAMES * mixed],
            shared,
        };
        (tx, rt)
    }

    #[test]
    fn fades_down_to_the_level_then_holds_it() {
        let (mut tx, mut rt) = out_rt(1, 1, 0.5, 0.1);
        for _ in 0..40 {
            tx.push(1.0).unwrap();
        }
        let mut out = [9.0; 8];
        rt.render(&mut out);
        let expected = [0.9, 0.8, 0.7, 0.6, 0.5, 0.5, 0.5, 0.5];
        for (got, want) in out.iter().zip(expected) {
            assert!((got - want).abs() < 1e-5, "{out:?}");
        }
        assert_eq!(rt.shared.reached(), 0.5);
        rt.shared.set_target(1.0);
        rt.render(&mut out);
        assert!((out[0] - 0.6).abs() < 1e-5 && out[7] == 1.0, "{out:?}");
    }

    #[test]
    fn plays_stereo_into_the_first_two_channels() {
        let (mut tx, mut rt) = out_rt(4, 2, 1.0, 1.0);
        for _ in 0..40 {
            tx.push(0.25).unwrap();
            tx.push(-0.25).unwrap();
        }
        let mut out = [9.0; 8];
        rt.render(&mut out);
        assert_eq!(out, [0.25, -0.25, 0.0, 0.0, 0.25, -0.25, 0.0, 0.0]);
    }

    #[test]
    fn silence_until_the_cushion_fills() {
        let (mut tx, mut rt) = out_rt(2, 2, 0.5, 1.0);
        tx.push(1.0).unwrap();
        tx.push(1.0).unwrap();
        let mut out = [9.0; 6];
        rt.render(&mut out);
        assert_eq!(out, [0.0; 6]);
    }

    #[test]
    fn a_fade_lasts_its_length() {
        assert_eq!(fade_step(0, 48_000), 1.0);
        assert!((fade_step(300, 48_000) * 14_400.0 - 1.0).abs() < 1e-6);
    }

    fn buffer(data: &mut [f32], channels: u32) -> AudioBuffer {
        AudioBuffer {
            mNumberChannels: channels,
            mDataByteSize: std::mem::size_of_val(data) as u32,
            mData: data.as_mut_ptr().cast(),
        }
    }

    #[test]
    fn copies_an_interleaved_tap_and_interleaves_planes() {
        let (tx, mut rx) = RingBuffer::<f32>::new(64);
        let mut rt = TapRt {
            raw: tx,
            channels: 2,
        };
        let mut both = [1.0, 2.0, 3.0, 4.0];
        rt.write(&[buffer(&mut both, 2)]);
        let (mut left, mut right) = ([5.0, 7.0], [6.0, 8.0]);
        rt.write(&[buffer(&mut left, 1), buffer(&mut right, 1)]);
        let got: Vec<f32> = std::iter::from_fn(|| rx.pop().ok()).collect();
        assert_eq!(got, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    }
}
