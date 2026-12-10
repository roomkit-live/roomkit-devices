//! Hearing applications through a Core Audio process tap (macOS 14.2+).
//!
//! A tap is the mix of what some processes play. Nothing reads a tap directly: it joins a
//! private aggregate device, whose IOProc delivers its audio on Core Audio's real-time thread.
//! There the samples go into a lock-free ring and nothing else happens. A worker thread turns
//! them into frames, and keeps the tap on its target as processes come and go — a browser
//! starts the helper that plays a call only once the call starts.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use objc2::AllocAnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyClass;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareDestroyAggregateDevice,
    AudioObjectAddPropertyListener, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectRemovePropertyListener, AudioObjectSetPropertyData, CATapDescription,
    CATapMuteBehavior, kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioTapPropertyDescription, kAudioTapPropertyFormat,
    kAudioTapPropertyUID,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags,
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSObject, NSString, NSUUID};
use rtrb::{Consumer, Producer, RingBuffer};

use super::hal::{
    SYSTEM_OBJECT, check, get, get_string, global, host_time_now, host_time_to_ns, lookup, timebase,
};
use super::processes::audio_processes;
use crate::capture::{CaptureConfig, CaptureTarget, ProcessRef, select};
use crate::convert::{FrameConverter, output_time_ns, to_i16};
use crate::queue::FrameQueue;
use crate::{AudioFrame, Error, Result};

/// What the tap and its aggregate device are called (both private to this process).
const NAME: &str = "RoomKit Devices";
/// How often the worker wakes to convert what the device delivered.
const POLL: Duration = Duration::from_millis(5);
/// Room in the real-time ring: one second of device audio.
const RING_SECONDS: usize = 1;

const PROCESS_LIST: AudioObjectPropertyAddress = AudioObjectPropertyAddress {
    mSelector: kAudioHardwarePropertyProcessObjectList,
    mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain,
};

pub(crate) struct TapCapture {
    // First: dropped (torn down) before what the listener and the worker share.
    running: Mutex<Option<Running>>,
    queue: Arc<FrameQueue>,
    shared: Arc<Shared>,
    source: (u32, u16),
}

/// Between the capture, its worker, the IOProc and the process-list listener.
struct Shared {
    stop: AtomicBool,
    retarget: AtomicBool,
    matched: Mutex<Vec<i32>>,
    overruns: AtomicU64,
}

impl Shared {
    fn matched(&self) -> MutexGuard<'_, Vec<i32>> {
        self.matched.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// Resolve the 14.2 entry points only when opening a tap. The microphone and the
// Python extension can still load on earlier systems.
type CreateTap = unsafe extern "C-unwind" fn(&CATapDescription, *mut AudioObjectID) -> i32;
type DestroyTap = unsafe extern "C-unwind" fn(AudioObjectID) -> i32;

fn tap_functions() -> Option<(CreateTap, DestroyTap)> {
    AnyClass::get(c"CATapDescription")?;
    let create = lookup(None, c"AudioHardwareCreateProcessTap")?;
    let destroy = lookup(None, c"AudioHardwareDestroyProcessTap")?;
    // SAFETY: these signatures match Core Audio's AudioHardwareTapping.h.
    unsafe {
        Some((
            std::mem::transmute::<*mut c_void, CreateTap>(create.as_ptr()),
            std::mem::transmute::<*mut c_void, DestroyTap>(destroy.as_ptr()),
        ))
    }
}

impl TapCapture {
    pub(crate) fn start(config: CaptureConfig) -> Result<Self> {
        let (create_tap, destroy_tap) = tap_functions().ok_or(Error::Unsupported(
            "application audio capture before macOS 14.2",
        ))?;
        timebase();
        let own_pid = std::process::id() as i32;
        let exclusive = matches!(config.target, CaptureTarget::System { .. });
        let mono = config.channels == 1;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            retarget: AtomicBool::new(false),
            matched: Mutex::new(Vec::new()),
            overruns: AtomicU64::new(0),
        });
        // Whatever gets created below is torn down by `running` if a later step fails.
        let mut running = Running::default();

        let processes = process_refs()?;
        let selected = select(&config.target, &processes, own_pid);
        let objects: Vec<u32> = selected.iter().map(|p| p.object_id).collect();
        *shared.matched() = selected.iter().map(|p| p.pid).collect();

        let uuid = autoreleasepool(|_| NSUUID::new().UUIDString().to_string());
        let description = describe(&uuid, &objects, exclusive, mono);
        let mut tap: AudioObjectID = 0;
        // SAFETY: a valid description and out-parameter.
        check("AudioHardwareCreateProcessTap", unsafe {
            create_tap(&description, &mut tap)
        })?;
        running.tap = Some((tap, destroy_tap));

        // SAFETY: the property is an AudioStreamBasicDescription.
        let format: AudioStreamBasicDescription =
            unsafe { get(tap, global(kAudioTapPropertyFormat), "tap format")? };
        if format.mFormatID != kAudioFormatLinearPCM
            || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || format.mBitsPerChannel != 32
        {
            return Err(Error::Stream(format!(
                "the tap delivers an unexpected format (id {:#x}, flags {:#x}, {} bits)",
                format.mFormatID, format.mFormatFlags, format.mBitsPerChannel
            )));
        }
        let src_rate = format.mSampleRate.round() as u32;
        let src_channels = format.mChannelsPerFrame as usize;
        let converter = FrameConverter::new(
            src_rate,
            src_channels,
            config.sample_rate,
            usize::from(config.channels),
            config.frame_ms,
        )?;

        let tap_uid = get_string(tap, global(kAudioTapPropertyUID), "tap uid")?
            .unwrap_or_else(|| uuid.clone());
        let aggregate = create_aggregate(&tap_uid)?;
        running.aggregate = Some(aggregate);

        let (samples_tx, samples_rx) =
            RingBuffer::<f32>::new(src_rate as usize * src_channels * RING_SECONDS);
        let (stamps_tx, stamps_rx) = RingBuffer::<Stamp>::new(1024);
        running.rt = Box::into_raw(Box::new(RtState {
            samples: samples_tx,
            stamps: stamps_tx,
            channels: src_channels,
            shared: Arc::clone(&shared),
        }));
        let mut io_proc: AudioDeviceIOProcID = None;
        // SAFETY: `rt` lives until the IOProc is destroyed (`Running::drop`).
        check("AudioDeviceCreateIOProcID", unsafe {
            AudioDeviceCreateIOProcID(
                aggregate,
                Some(io_proc_fn),
                running.rt.cast(),
                NonNull::from(&mut io_proc),
            )
        })?;
        running.io_proc = io_proc;

        let listener = Arc::into_raw(Arc::clone(&shared))
            .cast_mut()
            .cast::<c_void>();
        // SAFETY: `listener` holds a strong count, released after removal (`Running::drop`).
        let added = check("AudioObjectAddPropertyListener", unsafe {
            AudioObjectAddPropertyListener(
                SYSTEM_OBJECT,
                NonNull::from(&PROCESS_LIST),
                Some(on_process_list),
                listener,
            )
        });
        if let Err(e) = added {
            // SAFETY: not registered, so ours to release.
            drop(unsafe { Arc::from_raw(listener.cast::<Shared>()) });
            return Err(e);
        }
        running.listener = listener;

        let queue = Arc::new(FrameQueue::new(config.queue_capacity()));
        let worker = Worker {
            samples: samples_rx,
            stamps: stamps_rx,
            src_channels,
            channels: config.channels,
            converter,
            queue: Arc::clone(&queue),
            shared: Arc::clone(&shared),
            retarget: Retarget {
                tap,
                uuid,
                target: config.target,
                exclusive,
                mono,
                own_pid,
                objects,
            },
        };
        running.shared = Some(Arc::clone(&shared));
        running.worker = Some(
            thread::Builder::new()
                .name("roomkit-devices-tap".into())
                .spawn(move || worker.run())
                .map_err(|e| Error::Stream(format!("cannot start the capture thread: {e}")))?,
        );

        // SAFETY: a created device and IOProc.
        check("AudioDeviceStart", unsafe {
            AudioDeviceStart(aggregate, io_proc)
        })?;
        running.started = true;

        Ok(Self {
            running: Mutex::new(Some(running)),
            queue,
            shared,
            source: (src_rate, src_channels as u16),
        })
    }

    pub(crate) fn read(&self, timeout: Option<Duration>) -> Result<Option<AudioFrame>> {
        self.queue.pop(timeout)
    }

    pub(crate) fn stop(&self) {
        let running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(running);
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn source_format(&self) -> (u32, u16) {
        self.source
    }

    pub(crate) fn matched_pids(&self) -> Vec<i32> {
        self.shared.matched().clone()
    }

    pub(crate) fn dropped_frames(&self) -> u64 {
        self.queue.dropped()
    }

    pub(crate) fn overruns(&self) -> u64 {
        self.shared.overruns.load(Ordering::Relaxed)
    }
}

impl Drop for TapCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The OS resources of a running capture, released in an order that matters.
struct Running {
    tap: Option<(AudioObjectID, DestroyTap)>,
    aggregate: Option<AudioObjectID>,
    io_proc: AudioDeviceIOProcID,
    started: bool,
    rt: *mut RtState,
    listener: *mut c_void,
    worker: Option<JoinHandle<()>>,
    shared: Option<Arc<Shared>>,
}

// SAFETY: the raw pointers are owned allocations, touched only by `drop`.
unsafe impl Send for Running {}

impl Default for Running {
    fn default() -> Self {
        Self {
            tap: None,
            aggregate: None,
            io_proc: None,
            started: false,
            rt: ptr::null_mut(),
            listener: ptr::null_mut(),
            worker: None,
            shared: None,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // 1. No IOProc may run on freed state: stop, then destroy it (which waits for it).
        if let Some(aggregate) = self.aggregate
            && self.io_proc.is_some()
        {
            // SAFETY: created on this device; failures leave nothing to undo.
            unsafe {
                if self.started {
                    AudioDeviceStop(aggregate, self.io_proc);
                }
                AudioDeviceDestroyIOProcID(aggregate, self.io_proc);
            }
        }
        // 2. No more retargeting requests.
        if !self.listener.is_null() {
            // SAFETY: registered with exactly these arguments; the strong count is ours.
            unsafe {
                AudioObjectRemovePropertyListener(
                    SYSTEM_OBJECT,
                    NonNull::from(&PROCESS_LIST),
                    Some(on_process_list),
                    self.listener,
                );
                drop(Arc::from_raw(self.listener.cast::<Shared>()));
            }
        }
        // 3. The worker closes the queue and stops touching the tap.
        if let Some(shared) = &self.shared {
            shared.stop.store(true, Ordering::Release);
        }
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
        // 4. Then the device, the tap, and the IOProc's state.
        // SAFETY: created here, used by nothing any more.
        unsafe {
            if let Some(aggregate) = self.aggregate {
                AudioHardwareDestroyAggregateDevice(aggregate);
            }
            if let Some((tap, destroy_tap)) = self.tap {
                destroy_tap(tap);
            }
            if !self.rt.is_null() {
                drop(Box::from_raw(self.rt));
            }
        }
    }
}

/// One IOProc call: how many frames it wrote, and when the first was heard.
#[derive(Clone, Copy, Default)]
struct Stamp {
    host_time: u64,
    frames: u32,
}

/// What the real-time thread owns. It copies, it never allocates, locks or waits.
struct RtState {
    samples: Producer<f32>,
    stamps: Producer<Stamp>,
    channels: usize,
    shared: Arc<Shared>,
}

impl RtState {
    fn write(&mut self, buffers: &[AudioBuffer], host_time: u64) {
        // The tap's buffers end the list (an aggregate lists its sub-devices' streams first):
        // one interleaved buffer, or one buffer per channel.
        let mut first = buffers.len();
        let mut taken = 0;
        while first > 0 && taken < self.channels {
            first -= 1;
            taken += buffers[first].mNumberChannels as usize;
        }
        let tap = &buffers[first..];
        if taken != self.channels
            || tap
                .iter()
                .any(|b| b.mData.is_null() || b.mNumberChannels == 0)
        {
            return;
        }
        let frames =
            tap[0].mDataByteSize as usize / size_of::<f32>() / tap[0].mNumberChannels as usize;
        let needed = frames * self.channels;
        if frames == 0 {
            return;
        }
        if self.samples.slots() < needed || self.stamps.slots() == 0 {
            self.shared
                .overruns
                .fetch_add(frames as u64, Ordering::Relaxed);
            return;
        }
        let Ok(chunk) = self.samples.write_chunk_uninit(needed) else {
            return;
        };
        if let [only] = tap {
            // SAFETY: Core Audio's buffer holds `needed` floats (checked against its size).
            let data = unsafe { slice::from_raw_parts(only.mData.cast::<f32>(), needed) };
            chunk.fill_from_iter(data.iter().copied());
        } else {
            let planes = tap;
            chunk.fill_from_iter((0..frames).flat_map(|i| {
                planes.iter().flat_map(move |b| {
                    let ch = b.mNumberChannels as usize;
                    // SAFETY: each buffer holds `frames * ch` floats.
                    (0..ch).map(move |c| unsafe { *b.mData.cast::<f32>().add(i * ch + c) })
                })
            }));
        }
        let _ = self.stamps.push(Stamp {
            host_time,
            frames: frames as u32,
        });
    }
}

unsafe extern "C-unwind" fn io_proc_fn(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the RtState registered with this IOProc, alive until it is destroyed;
    // only this thread touches it.
    let rt = unsafe { &mut *client.cast::<RtState>() };
    let list = input.as_ptr();
    // SAFETY: Core Audio passes a valid list of `mNumberBuffers` buffers.
    let buffers = unsafe {
        let count = (*list).mNumberBuffers as usize;
        if count == 0 {
            return 0;
        }
        slice::from_raw_parts((*list).mBuffers.as_ptr(), count)
    };
    // SAFETY: a valid timestamp for the input.
    let time = unsafe { input_time.as_ref() };
    let host_time = if time.mFlags.contains(AudioTimeStampFlags::HostTimeValid) {
        time.mHostTime
    } else {
        host_time_now()
    };
    rt.write(buffers, host_time);
    0
}

unsafe extern "C-unwind" fn on_process_list(
    _object: AudioObjectID,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` holds a strong count of `Shared` while the listener is registered.
    let shared = unsafe { &*client.cast::<Shared>() };
    shared.retarget.store(true, Ordering::Release);
    0
}

/// The worker thread: real-time ring → frames, and the tap kept on its target.
struct Worker {
    samples: Consumer<f32>,
    stamps: Consumer<Stamp>,
    src_channels: usize,
    channels: u16,
    converter: FrameConverter,
    queue: Arc<FrameQueue>,
    shared: Arc<Shared>,
    retarget: Retarget,
}

impl Worker {
    fn run(mut self) {
        let mut buf: Vec<f32> = Vec::new();
        // Source frames converted so far: the timeline every stamp anchors to.
        let mut fed: u64 = 0;
        while !self.shared.stop.load(Ordering::Acquire) {
            if self.shared.retarget.swap(false, Ordering::AcqRel) {
                autoreleasepool(|_| self.retarget.update(&self.shared));
            }
            while let Ok(stamp) = self.stamps.pop() {
                let Ok(chunk) = self
                    .samples
                    .read_chunk(stamp.frames as usize * self.src_channels)
                else {
                    break;
                };
                let (head, tail) = chunk.as_slices();
                buf.clear();
                buf.extend_from_slice(head);
                buf.extend_from_slice(tail);
                chunk.commit_all();

                let (anchor_src, anchor_ns) = (fed, host_time_to_ns(stamp.host_time));
                fed += u64::from(stamp.frames);
                let delay = self.converter.delay_frames();
                let (src_rate, dst_rate) = (self.converter.src_rate(), self.converter.dst_rate());
                let (queue, channels) = (&self.queue, self.channels);
                let converted = self.converter.push(&buf, |samples, n| {
                    queue.push(AudioFrame {
                        samples: to_i16(samples),
                        sample_rate: dst_rate,
                        channels,
                        timestamp_ns: output_time_ns(
                            n, delay, src_rate, dst_rate, anchor_src, anchor_ns,
                        ),
                    })
                });
                if let Err(e) = converted {
                    self.queue.close(Some(e.to_string()));
                    return;
                }
            }
            thread::park_timeout(POLL);
        }
        self.queue.close(None);
    }
}

/// Keeps the tap's process list on its target.
struct Retarget {
    tap: AudioObjectID,
    uuid: String,
    target: CaptureTarget,
    exclusive: bool,
    mono: bool,
    own_pid: i32,
    objects: Vec<u32>,
}

impl Retarget {
    /// Best effort: on failure the tap keeps the processes it had.
    fn update(&mut self, shared: &Shared) {
        let Ok(processes) = process_refs() else {
            return;
        };
        let selected = select(&self.target, &processes, self.own_pid);
        let objects: Vec<u32> = selected.iter().map(|p| p.object_id).collect();
        if objects == self.objects {
            return;
        }
        let description = describe(&self.uuid, &objects, self.exclusive, self.mono);
        let value: *const CATapDescription = Retained::as_ptr(&description);
        // SAFETY: the property takes a CATapDescription pointer, retained by the HAL if kept.
        let status = unsafe {
            AudioObjectSetPropertyData(
                self.tap,
                NonNull::from(&global(kAudioTapPropertyDescription)),
                0,
                ptr::null(),
                size_of::<*const CATapDescription>() as u32,
                NonNull::from(&value).cast(),
            )
        };
        if status == 0 {
            self.objects = objects;
            *shared.matched() = selected.iter().map(|p| p.pid).collect();
        }
    }
}

fn process_refs() -> Result<Vec<ProcessRef>> {
    Ok(audio_processes()?.into_iter().map(|p| p.process).collect())
}

/// A private, unmuted tap: of `objects` (or of everything but them, when `exclusive`), mixed
/// down to mono or stereo by Core Audio itself.
fn describe(
    uuid: &str,
    objects: &[u32],
    exclusive: bool,
    mono: bool,
) -> Retained<CATapDescription> {
    let numbers: Vec<Retained<NSNumber>> =
        objects.iter().map(|id| NSNumber::new_u32(*id)).collect();
    let processes = NSArray::from_retained_slice(&numbers);
    let alloc = CATapDescription::alloc();
    // SAFETY: an array of process object IDs, as each initialiser takes.
    let description = unsafe {
        match (exclusive, mono) {
            (false, true) => CATapDescription::initMonoMixdownOfProcesses(alloc, &processes),
            (false, false) => CATapDescription::initStereoMixdownOfProcesses(alloc, &processes),
            (true, true) => {
                CATapDescription::initMonoGlobalTapButExcludeProcesses(alloc, &processes)
            }
            (true, false) => {
                CATapDescription::initStereoGlobalTapButExcludeProcesses(alloc, &processes)
            }
        }
    };
    // SAFETY: plain property setters.
    unsafe {
        description.setName(&NSString::from_str(NAME));
        if let Some(id) = NSUUID::initWithUUIDString(NSUUID::alloc(), &NSString::from_str(uuid)) {
            description.setUUID(&id);
        }
        description.setPrivate(true);
        description.setMuteBehavior(CATapMuteBehavior::Unmuted);
    }
    description
}

/// A private aggregate device holding only the tap: no sub-device, so opening it never opens
/// a microphone (a Bluetooth headset would drop to its call profile).
fn create_aggregate(tap_uid: &str) -> Result<AudioObjectID> {
    autoreleasepool(|_| {
        let tap = dictionary(vec![("uid", string(tap_uid)), ("drift", number(1))]);
        let taps = NSArray::from_retained_slice(&[tap]);
        let no_devices = NSArray::<NSObject>::new();
        let description = dictionary(vec![
            ("name", string(NAME)),
            ("uid", string(&NSUUID::new().UUIDString().to_string())),
            ("private", number(1)),
            ("stacked", number(0)),
            ("tapautostart", number(0)),
            ("subdevices", Retained::into_super(no_devices)),
            ("taps", Retained::into_super(taps)),
        ]);
        // SAFETY: NSDictionary is toll-free bridged to CFDictionary.
        let cf: &CFDictionary = unsafe { &*Retained::as_ptr(&description).cast::<CFDictionary>() };
        let mut device: AudioObjectID = 0;
        // SAFETY: a valid description and out-parameter.
        check("AudioHardwareCreateAggregateDevice", unsafe {
            AudioHardwareCreateAggregateDevice(cf, NonNull::from(&mut device))
        })?;
        Ok(device)
    })
}

fn dictionary(entries: Vec<(&str, Retained<NSObject>)>) -> Retained<NSObject> {
    let keys: Vec<Retained<NSString>> =
        entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<Retained<NSObject>> = entries.into_iter().map(|(_, v)| v).collect();
    Retained::into_super(NSDictionary::from_retained_objects(&key_refs, &values))
}

fn string(value: &str) -> Retained<NSObject> {
    Retained::into_super(NSString::from_str(value))
}

fn number(value: i32) -> Retained<NSObject> {
    Retained::into_super(Retained::into_super(NSNumber::new_i32(value)))
}
