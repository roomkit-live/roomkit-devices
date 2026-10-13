//! The objects the driver publishes and what each answers when the HAL asks about it.
//!
//! Pure data: `driver.rs` turns these answers into the bytes the HAL reads.

use objc2_core_audio::AudioStreamRangedDescription;
use objc2_core_audio::{
    AudioClassID, AudioDeviceClockAlgorithmSelector, AudioObjectID, AudioObjectPropertyAddress,
    kAudioDeviceClassID, kAudioDevicePropertyAvailableNominalSampleRates,
    kAudioDevicePropertyClockAlgorithm, kAudioDevicePropertyClockDomain,
    kAudioDevicePropertyClockIsStable, kAudioDevicePropertyDeviceCanBeDefaultDevice,
    kAudioDevicePropertyDeviceCanBeDefaultSystemDevice, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceIsRunning, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyIsHidden, kAudioDevicePropertyLatency, kAudioDevicePropertyModelUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyPreferredChannelsForStereo,
    kAudioDevicePropertyRelatedDevices, kAudioDevicePropertySafetyOffset,
    kAudioDevicePropertyStreams, kAudioDevicePropertyTransportType,
    kAudioDevicePropertyZeroTimeStampPeriod, kAudioDeviceTransportTypeVirtual,
    kAudioHardwareBadObjectError, kAudioHardwareUnknownPropertyError, kAudioObjectClassID,
    kAudioObjectPlugInObject, kAudioObjectPropertyBaseClass, kAudioObjectPropertyClass,
    kAudioObjectPropertyControlList, kAudioObjectPropertyManufacturer, kAudioObjectPropertyName,
    kAudioObjectPropertyOwnedObjects, kAudioObjectPropertyOwner, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectUnknown, kAudioPlugInClassID,
    kAudioPlugInPropertyBoxList, kAudioPlugInPropertyDeviceList,
    kAudioPlugInPropertyResourceBundle, kAudioPlugInPropertyTranslateUIDToBox,
    kAudioPlugInPropertyTranslateUIDToDevice, kAudioStreamClassID,
    kAudioStreamPropertyAvailablePhysicalFormats, kAudioStreamPropertyAvailableVirtualFormats,
    kAudioStreamPropertyDirection, kAudioStreamPropertyIsActive, kAudioStreamPropertyLatency,
    kAudioStreamPropertyPhysicalFormat, kAudioStreamPropertyStartingChannel,
    kAudioStreamPropertyTerminalType, kAudioStreamPropertyVirtualFormat,
    kAudioStreamTerminalTypeLine, kAudioStreamTerminalTypeMicrophone,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, AudioValueRange, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};

pub(crate) const PLUGIN: AudioObjectID = kAudioObjectPlugInObject;
pub(crate) const MIC: AudioObjectID = 2;
pub(crate) const MIC_STREAM: AudioObjectID = 3;
pub(crate) const FEED: AudioObjectID = 4;
pub(crate) const FEED_STREAM: AudioObjectID = 5;

pub(crate) const SAMPLE_RATE: f64 = 48_000.0;
/// Mono: a microphone. Video calls send mono.
pub(crate) const CHANNELS: u32 = 1;
/// Frames in the loopback ring, and between two zero timestamps (~341 ms).
pub(crate) const RING_FRAMES: u32 = 16_384;

const MANUFACTURER: &str = "RoomKit";
/// roomkit-devices finds the devices by these (`macos/microphone.rs`): keep them in step.
pub(crate) const MIC_UID: &str = "com.roomkit.devices.microphone";
pub(crate) const FEED_UID: &str = "com.roomkit.devices.microphone.feed";
const MODEL_UID: &str = "com.roomkit.devices.microphone.model";
/// Same value on both devices: they run on one clock.
const CLOCK_DOMAIN: u32 = u32::from_be_bytes(*b"rkmc");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Device {
    Mic,
    Feed,
}

impl Device {
    pub(crate) fn from_id(id: AudioObjectID) -> Option<Self> {
        match id {
            MIC => Some(Self::Mic),
            FEED => Some(Self::Feed),
            _ => None,
        }
    }

    pub(crate) fn id(self) -> AudioObjectID {
        match self {
            Self::Mic => MIC,
            Self::Feed => FEED,
        }
    }

    fn stream(self) -> AudioObjectID {
        match self {
            Self::Mic => MIC_STREAM,
            Self::Feed => FEED_STREAM,
        }
    }

    fn uid(self) -> &'static str {
        match self {
            Self::Mic => MIC_UID,
            Self::Feed => FEED_UID,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mic => "RoomKit Microphone",
            Self::Feed => "RoomKit Microphone Feed",
        }
    }

    fn is_input(self) -> bool {
        self == Self::Mic
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Object {
    PlugIn,
    Device(Device),
    Stream(Device),
}

impl Object {
    pub(crate) fn from_id(id: AudioObjectID) -> Option<Self> {
        match id {
            PLUGIN => Some(Self::PlugIn),
            MIC_STREAM => Some(Self::Stream(Device::Mic)),
            FEED_STREAM => Some(Self::Stream(Device::Feed)),
            id => Device::from_id(id).map(Self::Device),
        }
    }
}

/// What came with the property address.
#[derive(Debug, Default)]
pub(crate) enum Qualifier {
    #[default]
    None,
    /// `kAudioPlugInPropertyTranslateUIDToDevice`: the UID to look up.
    Uid(String),
    /// `kAudioObjectPropertyOwnedObjects`: only objects of these classes.
    Classes(Vec<AudioClassID>),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Value {
    U32(u32),
    F64(f64),
    U32s(Vec<u32>),
    /// Handed over as a new `CFString` the caller releases.
    Str(&'static str),
    Format(AudioStreamBasicDescription),
    Formats(Vec<AudioStreamRangedDescription>),
    Ranges(Vec<AudioValueRange>),
}

/// The answer to `address` on `object`. `running`: whether the object's device does IO now.
/// `Err` is the status for the HAL: an unknown property.
pub(crate) fn property(
    object: Object,
    address: &AudioObjectPropertyAddress,
    qualifier: &Qualifier,
    running: bool,
) -> Result<Value, i32> {
    match object {
        Object::PlugIn => plugin_property(address.mSelector, qualifier),
        Object::Device(device) => device_property(device, address, qualifier, running),
        Object::Stream(device) => stream_property(device, address.mSelector),
    }
    .ok_or(kAudioHardwareUnknownPropertyError)
}

/// `Err(kAudioHardwareBadObjectError)` for an object this driver does not publish.
pub(crate) fn object(id: AudioObjectID) -> Result<Object, i32> {
    Object::from_id(id).ok_or(kAudioHardwareBadObjectError)
}

fn plugin_property(selector: u32, qualifier: &Qualifier) -> Option<Value> {
    let value = match selector {
        kAudioObjectPropertyBaseClass => Value::U32(kAudioObjectClassID),
        kAudioObjectPropertyClass => Value::U32(kAudioPlugInClassID),
        kAudioObjectPropertyOwner => Value::U32(kAudioObjectUnknown),
        kAudioObjectPropertyManufacturer => Value::Str(MANUFACTURER),
        kAudioObjectPropertyOwnedObjects => Value::U32s(owned(
            &[(MIC, kAudioDeviceClassID), (FEED, kAudioDeviceClassID)],
            qualifier,
        )),
        kAudioPlugInPropertyDeviceList => Value::U32s(vec![MIC, FEED]),
        kAudioPlugInPropertyBoxList => Value::U32s(Vec::new()),
        kAudioPlugInPropertyTranslateUIDToDevice => Value::U32(match qualifier {
            Qualifier::Uid(uid) if uid == MIC_UID => MIC,
            Qualifier::Uid(uid) if uid == FEED_UID => FEED,
            _ => kAudioObjectUnknown,
        }),
        kAudioPlugInPropertyTranslateUIDToBox => Value::U32(kAudioObjectUnknown),
        kAudioPlugInPropertyResourceBundle => Value::Str(""),
        _ => return None,
    };
    Some(value)
}

fn device_property(
    device: Device,
    address: &AudioObjectPropertyAddress,
    qualifier: &Qualifier,
    running: bool,
) -> Option<Value> {
    let scope = address.mScope;
    // The direction the property asks about has this device's stream.
    let in_scope = match scope {
        kAudioObjectPropertyScopeInput => device.is_input(),
        kAudioObjectPropertyScopeOutput => !device.is_input(),
        _ => true,
    };
    let value = match address.mSelector {
        kAudioObjectPropertyBaseClass => Value::U32(kAudioObjectClassID),
        kAudioObjectPropertyClass => Value::U32(kAudioDeviceClassID),
        kAudioObjectPropertyOwner => Value::U32(PLUGIN),
        kAudioObjectPropertyName => Value::Str(device.name()),
        kAudioObjectPropertyManufacturer => Value::Str(MANUFACTURER),
        kAudioObjectPropertyOwnedObjects => {
            Value::U32s(owned(&[(device.stream(), kAudioStreamClassID)], qualifier))
        }
        kAudioObjectPropertyControlList => Value::U32s(Vec::new()),
        kAudioDevicePropertyDeviceUID => Value::Str(device.uid()),
        kAudioDevicePropertyModelUID => Value::Str(MODEL_UID),
        kAudioDevicePropertyTransportType => Value::U32(kAudioDeviceTransportTypeVirtual),
        kAudioDevicePropertyRelatedDevices => Value::U32s(vec![device.id()]),
        kAudioDevicePropertyClockDomain => Value::U32(CLOCK_DOMAIN),
        kAudioDevicePropertyClockAlgorithm => {
            // The stamps are exact (`clock.rs`): no filtering, so both devices agree.
            Value::U32(AudioDeviceClockAlgorithmSelector::AlgorithmRaw.0)
        }
        kAudioDevicePropertyClockIsStable => Value::U32(1),
        kAudioDevicePropertyDeviceIsAlive => Value::U32(1),
        kAudioDevicePropertyDeviceIsRunning => Value::U32(u32::from(running)),
        // The microphone may be the default input; the feed is nobody's default.
        kAudioDevicePropertyDeviceCanBeDefaultDevice => {
            Value::U32(u32::from(device.is_input() && in_scope))
        }
        kAudioDevicePropertyDeviceCanBeDefaultSystemDevice => Value::U32(0),
        kAudioDevicePropertyIsHidden => Value::U32(u32::from(!device.is_input())),
        kAudioDevicePropertyLatency | kAudioDevicePropertySafetyOffset => Value::U32(0),
        kAudioDevicePropertyStreams => Value::U32s(if in_scope {
            vec![device.stream()]
        } else {
            Vec::new()
        }),
        kAudioDevicePropertyNominalSampleRate => Value::F64(SAMPLE_RATE),
        kAudioDevicePropertyAvailableNominalSampleRates => Value::Ranges(vec![AudioValueRange {
            mMinimum: SAMPLE_RATE,
            mMaximum: SAMPLE_RATE,
        }]),
        kAudioDevicePropertyPreferredChannelsForStereo => Value::U32s(vec![1, CHANNELS.min(2)]),
        kAudioDevicePropertyZeroTimeStampPeriod => Value::U32(RING_FRAMES),
        _ => return None,
    };
    Some(value)
}

fn stream_property(device: Device, selector: u32) -> Option<Value> {
    let value = match selector {
        kAudioObjectPropertyBaseClass => Value::U32(kAudioObjectClassID),
        kAudioObjectPropertyClass => Value::U32(kAudioStreamClassID),
        kAudioObjectPropertyOwner => Value::U32(device.id()),
        kAudioObjectPropertyOwnedObjects => Value::U32s(Vec::new()),
        kAudioStreamPropertyIsActive => Value::U32(1),
        kAudioStreamPropertyDirection => Value::U32(u32::from(device.is_input())),
        kAudioStreamPropertyTerminalType => Value::U32(if device.is_input() {
            kAudioStreamTerminalTypeMicrophone
        } else {
            kAudioStreamTerminalTypeLine
        }),
        kAudioStreamPropertyStartingChannel => Value::U32(1),
        kAudioStreamPropertyLatency => Value::U32(0),
        kAudioStreamPropertyVirtualFormat | kAudioStreamPropertyPhysicalFormat => {
            Value::Format(format())
        }
        kAudioStreamPropertyAvailableVirtualFormats
        | kAudioStreamPropertyAvailablePhysicalFormats => {
            Value::Formats(vec![AudioStreamRangedDescription {
                mFormat: format(),
                mSampleRateRange: AudioValueRange {
                    mMinimum: SAMPLE_RATE,
                    mMaximum: SAMPLE_RATE,
                },
            }])
        }
        _ => return None,
    };
    Some(value)
}

/// Packed native-endian `f32`, the only format: the HAL converts for each client.
pub(crate) fn format() -> AudioStreamBasicDescription {
    let bytes = 4 * CHANNELS;
    AudioStreamBasicDescription {
        mSampleRate: SAMPLE_RATE,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: bytes,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes,
        mChannelsPerFrame: CHANNELS,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// `objects`, or only those of the classes the qualifier lists.
fn owned(objects: &[(AudioObjectID, AudioClassID)], qualifier: &Qualifier) -> Vec<u32> {
    objects
        .iter()
        .filter(|(_, class)| match qualifier {
            Qualifier::Classes(wanted) if !wanted.is_empty() => wanted
                .iter()
                .any(|w| *w == *class || *w == kAudioObjectClassID),
            _ => true,
        })
        .map(|(id, _)| *id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_audio::{kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal};

    fn ask(object: AudioObjectID, selector: u32, scope: u32, qualifier: &Qualifier) -> Value {
        let address = AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMain,
        };
        property(Object::from_id(object).unwrap(), &address, qualifier, false).unwrap()
    }

    fn global(object: AudioObjectID, selector: u32) -> Value {
        ask(
            object,
            selector,
            kAudioObjectPropertyScopeGlobal,
            &Qualifier::None,
        )
    }

    #[test]
    fn the_plugin_lists_both_devices() {
        assert_eq!(
            global(PLUGIN, kAudioPlugInPropertyDeviceList),
            Value::U32s(vec![MIC, FEED])
        );
        let streams_only = Qualifier::Classes(vec![kAudioStreamClassID]);
        assert_eq!(
            ask(
                PLUGIN,
                kAudioObjectPropertyOwnedObjects,
                kAudioObjectPropertyScopeGlobal,
                &streams_only
            ),
            Value::U32s(vec![])
        );
    }

    #[test]
    fn uids_translate_to_devices() {
        let translate = |uid: &str| {
            ask(
                PLUGIN,
                kAudioPlugInPropertyTranslateUIDToDevice,
                kAudioObjectPropertyScopeGlobal,
                &Qualifier::Uid(uid.into()),
            )
        };
        assert_eq!(translate(MIC_UID), Value::U32(MIC));
        assert_eq!(translate(FEED_UID), Value::U32(FEED));
        assert_eq!(translate("elsewhere"), Value::U32(kAudioObjectUnknown));
    }

    #[test]
    fn the_microphone_is_an_input_the_feed_a_hidden_output() {
        let streams =
            |device, scope| ask(device, kAudioDevicePropertyStreams, scope, &Qualifier::None);
        assert_eq!(
            streams(MIC, kAudioObjectPropertyScopeInput),
            Value::U32s(vec![MIC_STREAM])
        );
        assert_eq!(
            streams(MIC, kAudioObjectPropertyScopeOutput),
            Value::U32s(vec![])
        );
        assert_eq!(
            streams(FEED, kAudioObjectPropertyScopeOutput),
            Value::U32s(vec![FEED_STREAM])
        );
        assert_eq!(global(MIC, kAudioDevicePropertyIsHidden), Value::U32(0));
        assert_eq!(global(FEED, kAudioDevicePropertyIsHidden), Value::U32(1));
        assert_eq!(
            global(MIC_STREAM, kAudioStreamPropertyDirection),
            Value::U32(1)
        );
        assert_eq!(
            global(FEED_STREAM, kAudioStreamPropertyDirection),
            Value::U32(0)
        );
        assert_eq!(
            global(FEED, kAudioDevicePropertyDeviceCanBeDefaultDevice),
            Value::U32(0)
        );
    }

    #[test]
    fn both_devices_share_a_clock() {
        assert_eq!(
            global(MIC, kAudioDevicePropertyClockDomain),
            global(FEED, kAudioDevicePropertyClockDomain)
        );
        assert_ne!(global(MIC, kAudioDevicePropertyClockDomain), Value::U32(0));
    }

    #[test]
    fn streams_carry_mono_float_at_48k() {
        let Value::Format(f) = global(MIC_STREAM, kAudioStreamPropertyVirtualFormat) else {
            panic!("not a format");
        };
        assert_eq!(
            (f.mSampleRate, f.mChannelsPerFrame, f.mBitsPerChannel),
            (48_000.0, 1, 32)
        );
        assert_eq!(f.mBytesPerFrame, 4);
    }

    #[test]
    fn unknown_objects_and_properties_are_refused() {
        assert_eq!(object(99), Err(kAudioHardwareBadObjectError));
        let address = AudioObjectPropertyAddress {
            mSelector: u32::from_be_bytes(*b"zzzz"),
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        assert_eq!(
            property(Object::PlugIn, &address, &Qualifier::None, false),
            Err(kAudioHardwareUnknownPropertyError)
        );
    }
}
