//! The AudioServerPlugIn interface: the function table the HAL calls, and the factory that
//! hands it over.
//!
//! One driver object, static. The HAL calls the property functions on its own threads, and the
//! IO functions (`GetZeroTimeStamp`, `DoIOOperation`…) on each device's real-time thread: those
//! take no lock and allocate nothing. Nothing may unwind into the HAL — the audio server hosts
//! this code — so the property functions catch panics and report an error instead.

use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{LazyLock, Mutex};

use objc2_core_audio::{
    AudioObjectID, AudioObjectPropertyAddress, AudioServerPlugInIOOperation,
    kAudioHardwareBadObjectError, kAudioHardwareBadPropertySizeError,
    kAudioHardwareIllegalOperationError, kAudioHardwareUnspecifiedError,
    kAudioHardwareUnsupportedOperationError, kAudioObjectPropertyOwnedObjects,
    kAudioPlugInPropertyTranslateUIDToDevice,
};
use objc2_core_audio_types::AudioTimeStamp;
use objc2_core_foundation::{CFRetained, CFString};

use crate::clock::Clock;
use crate::loopback::Loopback;
use crate::model::{
    self, CHANNELS, Device, Object, Qualifier, RING_FRAMES, SAMPLE_RATE, Value, property,
};

type OSStatus = i32;
type Boolean = u8;
type DriverRef = *mut c_void;

/// `CFUUIDBytes`: how COM passes an interface ID.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct UuidBytes([u8; 16]);

/// `kAudioServerPlugInTypeUUID`: what the HAL asks the factory for.
const PLUGIN_TYPE: UuidBytes = UuidBytes([
    0x44, 0x3A, 0xBA, 0xB8, 0xE7, 0xB3, 0x49, 0x1A, 0xB9, 0x85, 0xBE, 0xB9, 0x18, 0x70, 0x30, 0xDB,
]);
/// `kAudioServerPlugInDriverInterfaceUUID`.
const DRIVER_INTERFACE: UuidBytes = UuidBytes([
    0xEE, 0xA5, 0x77, 0x3D, 0xCC, 0x43, 0x49, 0xF1, 0x8E, 0x00, 0x8F, 0x96, 0xE7, 0xD2, 0x3B, 0x17,
]);
/// `IUnknownUUID`.
const IUNKNOWN: UuidBytes = UuidBytes([
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
]);
const E_NOINTERFACE: i32 = 0x8000_0004_u32 as i32;

/// `AudioServerPlugInIOCycleInfo` (no packing pragma in the header: natural C layout).
#[repr(C)]
pub struct IoCycleInfo {
    pub io_cycle_counter: u64,
    pub nominal_io_buffer_frame_size: u32,
    pub current_time: AudioTimeStamp,
    pub input_time: AudioTimeStamp,
    pub output_time: AudioTimeStamp,
    pub main_host_ticks_per_frame: f64,
    pub device_host_ticks_per_frame: f64,
}

/// `AudioServerPlugInDriverInterface`, field for field.
#[repr(C)]
pub struct Interface {
    _reserved: *mut c_void,
    query_interface: unsafe extern "C" fn(*mut c_void, UuidBytes, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
    release: unsafe extern "C" fn(*mut c_void) -> u32,
    initialize: unsafe extern "C" fn(DriverRef, *const c_void) -> OSStatus,
    create_device: unsafe extern "C" fn(
        DriverRef,
        *const c_void,
        *const c_void,
        *mut AudioObjectID,
    ) -> OSStatus,
    destroy_device: unsafe extern "C" fn(DriverRef, AudioObjectID) -> OSStatus,
    add_device_client: unsafe extern "C" fn(DriverRef, AudioObjectID, *const c_void) -> OSStatus,
    remove_device_client: unsafe extern "C" fn(DriverRef, AudioObjectID, *const c_void) -> OSStatus,
    perform_device_configuration_change:
        unsafe extern "C" fn(DriverRef, AudioObjectID, u64, *mut c_void) -> OSStatus,
    abort_device_configuration_change:
        unsafe extern "C" fn(DriverRef, AudioObjectID, u64, *mut c_void) -> OSStatus,
    has_property: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        i32,
        *const AudioObjectPropertyAddress,
    ) -> Boolean,
    is_property_settable: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        i32,
        *const AudioObjectPropertyAddress,
        *mut Boolean,
    ) -> OSStatus,
    get_property_data_size: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        *mut u32,
    ) -> OSStatus,
    get_property_data: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        u32,
        *mut u32,
        *mut c_void,
    ) -> OSStatus,
    set_property_data: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        u32,
        *const c_void,
    ) -> OSStatus,
    start_io: unsafe extern "C" fn(DriverRef, AudioObjectID, u32) -> OSStatus,
    stop_io: unsafe extern "C" fn(DriverRef, AudioObjectID, u32) -> OSStatus,
    get_zero_time_stamp: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        u32,
        *mut f64,
        *mut u64,
        *mut u64,
    ) -> OSStatus,
    will_do_io_operation: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        u32,
        u32,
        *mut Boolean,
        *mut Boolean,
    ) -> OSStatus,
    begin_io_operation: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        u32,
        u32,
        u32,
        *const IoCycleInfo,
    ) -> OSStatus,
    do_io_operation: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        AudioObjectID,
        u32,
        u32,
        u32,
        *const IoCycleInfo,
        *mut c_void,
        *mut c_void,
    ) -> OSStatus,
    end_io_operation: unsafe extern "C" fn(
        DriverRef,
        AudioObjectID,
        u32,
        u32,
        u32,
        *const IoCycleInfo,
    ) -> OSStatus,
}

// SAFETY: immutable function pointers; `_reserved` is always null.
unsafe impl Sync for Interface {}

static INTERFACE: Interface = Interface {
    _reserved: ptr::null_mut(),
    query_interface,
    add_ref,
    release,
    initialize,
    create_device,
    destroy_device,
    add_device_client,
    remove_device_client,
    perform_device_configuration_change,
    abort_device_configuration_change,
    has_property,
    is_property_settable,
    get_property_data_size,
    get_property_data,
    set_property_data,
    start_io,
    stop_io,
    get_zero_time_stamp,
    will_do_io_operation,
    begin_io_operation,
    do_io_operation,
    end_io_operation,
};

/// The driver object COM-style: a pointer to the function table. Its address is the
/// `AudioServerPlugInDriverRef`.
#[repr(transparent)]
struct DriverObject(&'static Interface);

static DRIVER_OBJECT: DriverObject = DriverObject(&INTERFACE);

fn driver_ref() -> DriverRef {
    ptr::from_ref(&DRIVER_OBJECT).cast_mut().cast()
}

struct Driver {
    /// `AudioServerPlugInHostRef`, kept for notifications.
    host: AtomicPtr<c_void>,
    clock: Clock,
    /// Clients doing IO on the microphone and on the feed.
    io: Mutex<[u32; 2]>,
    loopback: Loopback,
}

static DRIVER: LazyLock<Driver> = LazyLock::new(|| Driver {
    host: AtomicPtr::new(ptr::null_mut()),
    clock: Clock::new(host_ticks_per_second(), SAMPLE_RATE, RING_FRAMES),
    io: Mutex::new([0, 0]),
    loopback: Loopback::new(RING_FRAMES, CHANNELS),
});

impl Driver {
    fn running(&self, device: Device) -> bool {
        self.io
            .lock()
            .map(|io| io[slot(device)] > 0)
            .unwrap_or(false)
    }
}

fn slot(device: Device) -> usize {
    match device {
        Device::Mic => 0,
        Device::Feed => 1,
    }
}

/// The factory `Info.plist` names (`CFPlugInFactories`): the driver object, when the HAL asks
/// for an audio server plug-in.
///
/// # Safety
/// Called by CFPlugIn with a valid `CFUUIDRef`.
#[allow(non_snake_case)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RoomKitAudioDriver_Create(
    _allocator: *const c_void,
    requested_type: *const c_void,
) -> *mut c_void {
    // SAFETY: CFPlugIn passes a CFUUIDRef.
    if requested_type.is_null() || unsafe { CFUUIDGetUUIDBytes(requested_type) } != PLUGIN_TYPE {
        return ptr::null_mut();
    }
    LazyLock::force(&DRIVER);
    driver_ref()
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> UuidBytes;
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    fn mach_absolute_time() -> u64;
}

fn host_ticks_per_second() -> f64 {
    let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
    // SAFETY: plain out-parameter.
    unsafe { mach_timebase_info(&mut info) };
    if info.numer == 0 || info.denom == 0 {
        return 1e9;
    }
    1e9 * f64::from(info.denom) / f64::from(info.numer)
}

/// Runs a property call; a panic becomes an error status instead of taking the audio server
/// down.
fn guard(call: impl FnOnce() -> OSStatus) -> OSStatus {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(kAudioHardwareUnspecifiedError)
}

fn check_driver(driver: DriverRef) -> Result<(), OSStatus> {
    if driver == driver_ref() {
        Ok(())
    } else {
        Err(kAudioHardwareBadObjectError)
    }
}

// --- IUnknown ---------------------------------------------------------------------------------

unsafe extern "C" fn query_interface(
    driver: *mut c_void,
    uuid: UuidBytes,
    out: *mut *mut c_void,
) -> i32 {
    if driver != driver_ref() || out.is_null() {
        return kAudioHardwareBadObjectError;
    }
    if uuid == IUNKNOWN || uuid == DRIVER_INTERFACE {
        // SAFETY: checked non-null; the HAL passes room for one pointer.
        unsafe { *out = driver };
        return 0;
    }
    E_NOINTERFACE
}

/// The driver is static: references are not counted.
unsafe extern "C" fn add_ref(_driver: *mut c_void) -> u32 {
    1
}

unsafe extern "C" fn release(_driver: *mut c_void) -> u32 {
    1
}

// --- Basic operations -------------------------------------------------------------------------

unsafe extern "C" fn initialize(driver: DriverRef, host: *const c_void) -> OSStatus {
    if let Err(status) = check_driver(driver) {
        return status;
    }
    DRIVER.host.store(host.cast_mut(), Ordering::Release);
    0
}

/// Devices are fixed: none is created or destroyed on request.
unsafe extern "C" fn create_device(
    _driver: DriverRef,
    _description: *const c_void,
    _client: *const c_void,
    _out: *mut AudioObjectID,
) -> OSStatus {
    kAudioHardwareUnsupportedOperationError
}

unsafe extern "C" fn destroy_device(_driver: DriverRef, _device: AudioObjectID) -> OSStatus {
    kAudioHardwareUnsupportedOperationError
}

unsafe extern "C" fn add_device_client(
    driver: DriverRef,
    device: AudioObjectID,
    _client: *const c_void,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

unsafe extern "C" fn remove_device_client(
    driver: DriverRef,
    device: AudioObjectID,
    _client: *const c_void,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

/// The driver never asks for a configuration change, so the HAL never performs one.
unsafe extern "C" fn perform_device_configuration_change(
    driver: DriverRef,
    device: AudioObjectID,
    _action: u64,
    _info: *mut c_void,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

unsafe extern "C" fn abort_device_configuration_change(
    driver: DriverRef,
    device: AudioObjectID,
    _action: u64,
    _info: *mut c_void,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

fn check_device(driver: DriverRef, device: AudioObjectID) -> Result<Device, OSStatus> {
    check_driver(driver)?;
    Device::from_id(device).ok_or(kAudioHardwareBadObjectError)
}

// --- Properties -------------------------------------------------------------------------------

/// The answer for `object`/`address`, with what the HAL sent along.
///
/// # Safety
/// `address` valid; `qualifier` holds `qualifier_size` readable bytes.
unsafe fn lookup(
    driver: DriverRef,
    object: AudioObjectID,
    address: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
) -> Result<Value, OSStatus> {
    check_driver(driver)?;
    if address.is_null() {
        return Err(kAudioHardwareIllegalOperationError);
    }
    let object = model::object(object)?;
    // SAFETY: checked non-null; the HAL passes a valid address.
    let address = unsafe { &*address };
    // SAFETY: as the caller vouches.
    let qualifier = unsafe { read_qualifier(address.mSelector, qualifier_size, qualifier) };
    let running = match object {
        Object::Device(device) => DRIVER.running(device),
        _ => false,
    };
    property(object, address, &qualifier, running)
}

/// # Safety
/// `data` holds `size` readable bytes.
unsafe fn read_qualifier(selector: u32, size: u32, data: *const c_void) -> Qualifier {
    if data.is_null() || size == 0 {
        return Qualifier::None;
    }
    match selector {
        kAudioPlugInPropertyTranslateUIDToDevice
            if size as usize >= size_of::<*const CFString>() =>
        {
            // SAFETY: the qualifier is a CFStringRef.
            let string = unsafe { data.cast::<*const CFString>().read_unaligned() };
            if string.is_null() {
                return Qualifier::None;
            }
            // SAFETY: a live CFString the HAL owns.
            Qualifier::Uid(unsafe { &*string }.to_string())
        }
        kAudioObjectPropertyOwnedObjects => {
            let count = size as usize / size_of::<u32>();
            let classes = (0..count)
                // SAFETY: `count` u32s fit in `size` bytes.
                .map(|i| unsafe { data.cast::<u32>().add(i).read_unaligned() })
                .collect();
            Qualifier::Classes(classes)
        }
        _ => Qualifier::None,
    }
}

unsafe extern "C" fn has_property(
    driver: DriverRef,
    object: AudioObjectID,
    _pid: i32,
    address: *const AudioObjectPropertyAddress,
) -> Boolean {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: no qualifier.
        Boolean::from(unsafe { lookup(driver, object, address, 0, ptr::null()) }.is_ok())
    }))
    .unwrap_or(0)
}

/// Nothing is settable: one rate, one format, fixed devices.
unsafe extern "C" fn is_property_settable(
    driver: DriverRef,
    object: AudioObjectID,
    _pid: i32,
    address: *const AudioObjectPropertyAddress,
    out: *mut Boolean,
) -> OSStatus {
    guard(|| {
        // SAFETY: no qualifier.
        if let Err(status) = unsafe { lookup(driver, object, address, 0, ptr::null()) } {
            return status;
        }
        if out.is_null() {
            return kAudioHardwareIllegalOperationError;
        }
        // SAFETY: checked non-null.
        unsafe { *out = 0 };
        0
    })
}

unsafe extern "C" fn get_property_data_size(
    driver: DriverRef,
    object: AudioObjectID,
    _pid: i32,
    address: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
    out_size: *mut u32,
) -> OSStatus {
    guard(|| {
        // SAFETY: the HAL's arguments.
        let value = match unsafe { lookup(driver, object, address, qualifier_size, qualifier) } {
            Ok(value) => value,
            Err(status) => return status,
        };
        if out_size.is_null() {
            return kAudioHardwareIllegalOperationError;
        }
        // SAFETY: checked non-null.
        unsafe { *out_size = value_size(&value) };
        0
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn get_property_data(
    driver: DriverRef,
    object: AudioObjectID,
    _pid: i32,
    address: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
    in_size: u32,
    out_size: *mut u32,
    out: *mut c_void,
) -> OSStatus {
    guard(|| {
        // SAFETY: the HAL's arguments.
        let value = match unsafe { lookup(driver, object, address, qualifier_size, qualifier) } {
            Ok(value) => value,
            Err(status) => return status,
        };
        if out_size.is_null() || out.is_null() {
            return kAudioHardwareIllegalOperationError;
        }
        // SAFETY: `out` holds `in_size` writable bytes, as the HAL vouches.
        match unsafe { write_value(&value, in_size, out) } {
            Ok(written) => {
                // SAFETY: checked non-null.
                unsafe { *out_size = written };
                0
            }
            Err(status) => status,
        }
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn set_property_data(
    driver: DriverRef,
    object: AudioObjectID,
    _pid: i32,
    address: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
    _in_size: u32,
    _in_data: *const c_void,
) -> OSStatus {
    guard(|| {
        // SAFETY: the HAL's arguments.
        match unsafe { lookup(driver, object, address, qualifier_size, qualifier) } {
            Ok(_) => kAudioHardwareUnsupportedOperationError,
            Err(status) => status,
        }
    })
}

/// Bytes the HAL must provide for `value`.
fn value_size(value: &Value) -> u32 {
    let bytes = match value {
        Value::U32(_) => size_of::<u32>(),
        Value::F64(_) => size_of::<f64>(),
        Value::Str(_) => size_of::<*const CFString>(),
        Value::Format(f) => size_of_val(f),
        Value::U32s(items) => size_of_val(items.as_slice()),
        Value::Formats(items) => size_of_val(items.as_slice()),
        Value::Ranges(items) => size_of_val(items.as_slice()),
    };
    bytes as u32
}

/// Writes `value` into `out` (`size` bytes): a scalar must fit, an array is cut to the items
/// that fit — as the HAL expects. Returns the bytes written.
///
/// # Safety
/// `out` holds `size` writable bytes.
unsafe fn write_value(value: &Value, size: u32, out: *mut c_void) -> Result<u32, OSStatus> {
    /// # Safety
    /// As for `write_value`.
    unsafe fn scalar<T>(value: T, size: u32, out: *mut c_void) -> Result<u32, OSStatus> {
        if (size as usize) < size_of::<T>() {
            return Err(kAudioHardwareBadPropertySizeError);
        }
        // SAFETY: room checked; the HAL's buffer may not be aligned for `T`.
        unsafe { out.cast::<T>().write_unaligned(value) };
        Ok(size_of::<T>() as u32)
    }
    /// # Safety
    /// As for `write_value`.
    unsafe fn array<T: Copy>(items: &[T], size: u32, out: *mut c_void) -> Result<u32, OSStatus> {
        let count = items.len().min(size as usize / size_of::<T>());
        // SAFETY: `count` items fit in `size` bytes; byte copy, no alignment needed.
        unsafe {
            ptr::copy_nonoverlapping(
                items.as_ptr().cast::<u8>(),
                out.cast::<u8>(),
                count * size_of::<T>(),
            )
        };
        Ok((count * size_of::<T>()) as u32)
    }
    // SAFETY: as the caller vouches, for each.
    unsafe {
        match value {
            Value::U32(v) => scalar(*v, size, out),
            Value::F64(v) => scalar(*v, size, out),
            Value::Format(f) => scalar(*f, size, out),
            Value::Str(s) => {
                if (size as usize) < size_of::<*const CFString>() {
                    return Err(kAudioHardwareBadPropertySizeError);
                }
                // A +1 reference: the HAL releases it.
                let string = CFRetained::into_raw(CFString::from_str(s));
                scalar(string.as_ptr().cast_const(), size, out)
            }
            Value::U32s(items) => array(items, size, out),
            Value::Formats(items) => array(items, size, out),
            Value::Ranges(items) => array(items, size, out),
        }
    }
}

// --- IO ---------------------------------------------------------------------------------------

unsafe extern "C" fn start_io(driver: DriverRef, device: AudioObjectID, _client: u32) -> OSStatus {
    guard(|| {
        let device = match check_device(driver, device) {
            Ok(device) => device,
            Err(status) => return status,
        };
        let Ok(mut io) = DRIVER.io.lock() else {
            return kAudioHardwareUnspecifiedError;
        };
        let new_timeline = io.iter().all(|clients| *clients == 0);
        if new_timeline {
            // SAFETY: no arguments.
            DRIVER.clock.restart(unsafe { mach_absolute_time() });
        }
        if new_timeline || (device == Device::Feed && io[slot(device)] == 0) {
            DRIVER.loopback.reset();
        }
        io[slot(device)] += 1;
        0
    })
}

unsafe extern "C" fn stop_io(driver: DriverRef, device: AudioObjectID, _client: u32) -> OSStatus {
    guard(|| {
        let device = match check_device(driver, device) {
            Ok(device) => device,
            Err(status) => return status,
        };
        let Ok(mut io) = DRIVER.io.lock() else {
            return kAudioHardwareUnspecifiedError;
        };
        io[slot(device)] = io[slot(device)].saturating_sub(1);
        0
    })
}

unsafe extern "C" fn get_zero_time_stamp(
    driver: DriverRef,
    device: AudioObjectID,
    _client: u32,
    out_sample_time: *mut f64,
    out_host_time: *mut u64,
    out_seed: *mut u64,
) -> OSStatus {
    if let Err(status) = check_device(driver, device) {
        return status;
    }
    if out_sample_time.is_null() || out_host_time.is_null() || out_seed.is_null() {
        return kAudioHardwareIllegalOperationError;
    }
    // SAFETY: no arguments.
    let (sample_time, host_time, seed) = DRIVER
        .clock
        .zero_time_stamp(unsafe { mach_absolute_time() });
    // SAFETY: checked non-null.
    unsafe {
        *out_sample_time = sample_time;
        *out_host_time = host_time;
        *out_seed = seed;
    }
    0
}

/// The microphone reads its input, the feed writes its mix; both in place.
fn does(device: Device, operation: u32) -> bool {
    let operation = AudioServerPlugInIOOperation(operation);
    match device {
        Device::Mic => operation == AudioServerPlugInIOOperation::ReadInput,
        Device::Feed => operation == AudioServerPlugInIOOperation::WriteMix,
    }
}

unsafe extern "C" fn will_do_io_operation(
    driver: DriverRef,
    device: AudioObjectID,
    _client: u32,
    operation: u32,
    out_will_do: *mut Boolean,
    out_in_place: *mut Boolean,
) -> OSStatus {
    let device = match check_device(driver, device) {
        Ok(device) => device,
        Err(status) => return status,
    };
    // SAFETY: the HAL passes valid out-parameters (null ones are skipped).
    unsafe {
        if !out_will_do.is_null() {
            *out_will_do = Boolean::from(does(device, operation));
        }
        if !out_in_place.is_null() {
            *out_in_place = 1;
        }
    }
    0
}

unsafe extern "C" fn begin_io_operation(
    driver: DriverRef,
    device: AudioObjectID,
    _client: u32,
    _operation: u32,
    _frames: u32,
    _cycle: *const IoCycleInfo,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn do_io_operation(
    driver: DriverRef,
    device: AudioObjectID,
    _stream: AudioObjectID,
    _client: u32,
    operation: u32,
    frames: u32,
    cycle: *const IoCycleInfo,
    main: *mut c_void,
    _secondary: *mut c_void,
) -> OSStatus {
    let device = match check_device(driver, device) {
        Ok(device) => device,
        Err(status) => return status,
    };
    if !does(device, operation) || cycle.is_null() || main.is_null() {
        return 0;
    }
    let len = frames as usize * CHANNELS as usize;
    // SAFETY: the main buffer holds `frames` frames in the stream's format (`f32`, CHANNELS);
    // the cycle info is valid for this call.
    unsafe {
        let samples = std::slice::from_raw_parts_mut(main.cast::<f32>(), len);
        match device {
            Device::Mic => DRIVER
                .loopback
                .read((*cycle).input_time.mSampleTime as i64, samples),
            Device::Feed => DRIVER
                .loopback
                .write((*cycle).output_time.mSampleTime as i64, samples),
        }
    }
    0
}

unsafe extern "C" fn end_io_operation(
    driver: DriverRef,
    device: AudioObjectID,
    _client: u32,
    _operation: u32,
    _frames: u32,
    _cycle: *const IoCycleInfo,
) -> OSStatus {
    check_device(driver, device).err().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FEED, FEED_UID, MIC, PLUGIN};
    use objc2_core_audio::{
        kAudioDevicePropertyDeviceUID, kAudioObjectPropertyElementMain,
        kAudioObjectPropertyScopeGlobal, kAudioPlugInPropertyDeviceList,
    };

    fn address(selector: u32) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        }
    }

    #[test]
    fn the_factory_answers_only_for_audio_plugins() {
        unsafe extern "C" {
            fn CFUUIDCreateFromUUIDBytes(alloc: *const c_void, bytes: UuidBytes) -> *const c_void;
        }
        let plugin = unsafe { CFUUIDCreateFromUUIDBytes(ptr::null(), PLUGIN_TYPE) };
        let other = unsafe { CFUUIDCreateFromUUIDBytes(ptr::null(), IUNKNOWN) };
        assert_eq!(
            unsafe { RoomKitAudioDriver_Create(ptr::null(), plugin) },
            driver_ref()
        );
        assert!(unsafe { RoomKitAudioDriver_Create(ptr::null(), other) }.is_null());
    }

    #[test]
    fn query_interface_hands_back_the_driver() {
        let mut out = ptr::null_mut();
        let status = unsafe { query_interface(driver_ref(), DRIVER_INTERFACE, &mut out) };
        assert_eq!((status, out), (0, driver_ref()));
        let status = unsafe { query_interface(driver_ref(), PLUGIN_TYPE, &mut out) };
        assert_eq!(status, E_NOINTERFACE);
    }

    #[test]
    fn sizes_match_what_is_written() {
        let list = address(kAudioPlugInPropertyDeviceList);
        let mut size = 0;
        let status = unsafe {
            get_property_data_size(driver_ref(), PLUGIN, 0, &list, 0, ptr::null(), &mut size)
        };
        assert_eq!((status, size), (0, 8));
        let mut ids = [0u32; 2];
        let mut written = 0;
        let status = unsafe {
            get_property_data(
                driver_ref(),
                PLUGIN,
                0,
                &list,
                0,
                ptr::null(),
                size,
                &mut written,
                ids.as_mut_ptr().cast(),
            )
        };
        assert_eq!((status, written, ids), (0, 8, [MIC, FEED]));
        // Room for one: one comes back.
        let status = unsafe {
            get_property_data(
                driver_ref(),
                PLUGIN,
                0,
                &list,
                0,
                ptr::null(),
                4,
                &mut written,
                ids.as_mut_ptr().cast(),
            )
        };
        assert_eq!((status, written), (0, 4));
    }

    #[test]
    fn strings_come_back_as_cfstrings_and_uids_translate() {
        let uid = address(kAudioDevicePropertyDeviceUID);
        let mut string: *const CFString = ptr::null();
        let mut written = 0;
        let status = unsafe {
            get_property_data(
                driver_ref(),
                FEED,
                0,
                &uid,
                0,
                ptr::null(),
                8,
                &mut written,
                ptr::from_mut(&mut string).cast(),
            )
        };
        assert_eq!(status, 0);
        let string = unsafe { CFRetained::from_raw(ptr::NonNull::new(string.cast_mut()).unwrap()) };
        assert_eq!(string.to_string(), FEED_UID);

        let translate = address(kAudioPlugInPropertyTranslateUIDToDevice);
        let qualifier: *const CFString = &*string;
        let mut device = 0u32;
        let status = unsafe {
            get_property_data(
                driver_ref(),
                PLUGIN,
                0,
                &translate,
                8,
                ptr::from_ref(&qualifier).cast(),
                4,
                &mut written,
                ptr::from_mut(&mut device).cast(),
            )
        };
        assert_eq!((status, device), (0, FEED));
    }

    #[test]
    fn a_scalar_needs_its_size() {
        let uid = address(kAudioDevicePropertyDeviceUID);
        let mut written = 0;
        let mut small = 0u32;
        let status = unsafe {
            get_property_data(
                driver_ref(),
                MIC,
                0,
                &uid,
                0,
                ptr::null(),
                4,
                &mut written,
                ptr::from_mut(&mut small).cast(),
            )
        };
        assert_eq!(status, kAudioHardwareBadPropertySizeError);
    }

    #[test]
    fn the_feed_reaches_the_microphone() {
        assert_eq!(unsafe { start_io(driver_ref(), MIC, 1) }, 0);
        assert_eq!(unsafe { start_io(driver_ref(), FEED, 2) }, 0);
        let cycle = |time: f64| {
            let mut stamp: AudioTimeStamp = unsafe { std::mem::zeroed() };
            stamp.mSampleTime = time;
            IoCycleInfo {
                io_cycle_counter: 0,
                nominal_io_buffer_frame_size: 4,
                current_time: stamp,
                input_time: stamp,
                output_time: stamp,
                main_host_ticks_per_frame: 0.0,
                device_host_ticks_per_frame: 0.0,
            }
        };
        let mut played = [0.25f32, 0.5, -0.5, -0.25];
        let status = unsafe {
            do_io_operation(
                driver_ref(),
                FEED,
                5,
                2,
                AudioServerPlugInIOOperation::WriteMix.0,
                4,
                &cycle(1000.0),
                played.as_mut_ptr().cast(),
                ptr::null_mut(),
            )
        };
        assert_eq!(status, 0);
        let mut heard = [9.0f32; 4];
        let status = unsafe {
            do_io_operation(
                driver_ref(),
                MIC,
                3,
                1,
                AudioServerPlugInIOOperation::ReadInput.0,
                4,
                &cycle(1000.0),
                heard.as_mut_ptr().cast(),
                ptr::null_mut(),
            )
        };
        assert_eq!((status, heard), (0, [0.25, 0.5, -0.5, -0.25]));
        unsafe {
            stop_io(driver_ref(), FEED, 2);
            stop_io(driver_ref(), MIC, 1);
        }
    }

    #[test]
    fn a_foreign_driver_ref_is_refused() {
        let mut out = 0u8;
        let status = unsafe {
            is_property_settable(
                ptr::null_mut(),
                PLUGIN,
                0,
                &address(kAudioPlugInPropertyDeviceList),
                &mut out,
            )
        };
        assert_eq!(status, kAudioHardwareBadObjectError);
    }
}
