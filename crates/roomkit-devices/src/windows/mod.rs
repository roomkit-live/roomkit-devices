//! WASAPI. A process loopback client captures a whole process tree, across
//! endpoints. Keep COM objects on the thread that initialized the apartment.
mod processes;

use std::collections::VecDeque;
use std::ptr;

use wasapi::{
    AudioCaptureClient, AudioClient, AudioRenderClient, Device, DeviceEnumerator, Direction,
    SampleType, StreamMode, WasapiError, WaveFormat,
};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2,
    IAudioSessionManager2, ISimpleAudioVolume,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::Interface;

use crate::desktop::{RATE, Selection, Source, merge_apps, select_outputs};
pub(crate) use crate::desktop::{list_audio_apps, list_input_devices, microphone};
use crate::feed::RtState;
use crate::{AudioApp, CaptureTarget, Error, InputDevice, Result};
use processes::Processes;

impl From<windows::core::Error> for Error {
    fn from(error: windows::core::Error) -> Self {
        if error.code() == E_ACCESSDENIED {
            Error::NotPermitted("Windows denied audio access")
        } else {
            Error::Stream(format!("Windows audio: {error}"))
        }
    }
}

impl From<WasapiError> for Error {
    fn from(error: WasapiError) -> Self {
        match error {
            WasapiError::Windows(e) => e.into(),
            other => Error::Stream(format!("WASAPI: {other}")),
        }
    }
}

pub(crate) fn monotonic_ns() -> Result<u64> {
    let (mut ticks, mut frequency) = (0, 0);
    // SAFETY: each call receives a valid out pointer.
    unsafe {
        QueryPerformanceCounter(&mut ticks)?;
        QueryPerformanceFrequency(&mut frequency)?;
    }
    Ok((i128::from(ticks) * 1_000_000_000 / i128::from(frequency)) as u64)
}

struct Apartment(bool);

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches a successful CoInitializeEx on this thread, after
            // dropping the streams and device enumerator.
            unsafe { wasapi::deinitialize() };
        }
    }
}

pub(crate) struct Session {
    devices: DeviceEnumerator,
    _apartment: Apartment,
}

pub(crate) type Output = u32;

pub(crate) struct Cable {
    pub(crate) name: String,
    pub(crate) feed: String,
    input: String,
}

const CABLE_MIC: &str = "CABLE Output (VB-Audio Virtual Cable)";
const CABLE_FEED: &str = "CABLE Input (VB-Audio Virtual Cable)";
const NATIVE_ADAPTER: &str = "RoomKit Audio";

fn native(device: &Device) -> bool {
    // The driver exposes exactly one pin per direction. Windows localizes
    // the speaker name, while the adapter name comes from RoomKitAudio.inf.
    device
        .get_interface_friendlyname()
        .is_ok_and(|name| name == NATIVE_ADAPTER)
}

impl Session {
    pub(crate) fn connect() -> Result<Self> {
        // Enumeration may be called by a GUI thread already using an STA.
        let status = wasapi::initialize_mta();
        if status != RPC_E_CHANGED_MODE {
            status.ok()?;
        }
        let apartment = Apartment(status.is_ok());
        Ok(Self {
            devices: DeviceEnumerator::new()?,
            _apartment: apartment,
        })
    }

    pub(crate) fn pump(&mut self) -> Result<()> {
        // WASAPI has no mainloop. The stream calls themselves poll the engine.
        Ok(())
    }

    pub(crate) fn inputs(&mut self) -> Result<Vec<InputDevice>> {
        let default = self
            .devices
            .get_default_device(Direction::Capture)
            .and_then(|d| d.get_id())
            .ok();
        let mic = std::env::var("ROOMKIT_MICROPHONE_NAME").unwrap_or_else(|_| CABLE_MIC.into());
        let devices = self.devices.get_device_collection(Direction::Capture)?;
        let mut inputs = Vec::new();
        for device in (&devices).into_iter().flatten() {
            let (Ok(uid), Ok(name), Ok(format)) = (
                device.get_id(),
                device.get_friendlyname(),
                device.get_device_format(),
            ) else {
                continue;
            };
            if name == mic || native(&device) {
                continue;
            }
            inputs.push(InputDevice {
                is_default: default.as_ref() == Some(&uid),
                uid,
                name,
                channels: format.get_nchannels(),
                sample_rate: format.get_samplespersec(),
            });
        }
        Ok(inputs)
    }

    fn cable_endpoint(&self, direction: Direction, name: Option<&str>) -> Result<Option<Device>> {
        let devices = self.devices.get_device_collection(direction)?;
        let mut matches = (&devices).into_iter().flatten().filter(|d| match name {
            Some(name) => d.get_friendlyname().is_ok_and(|n| n == name),
            None => native(d),
        });
        let device = matches.next();
        if matches.next().is_some() {
            return Err(Error::InvalidConfig(format!(
                "ambiguous virtual cable endpoint {}",
                name.unwrap_or(NATIVE_ADAPTER)
            )));
        }
        Ok(device)
    }

    pub(crate) fn cable(&mut self) -> Result<Option<Cable>> {
        let mic = std::env::var("ROOMKIT_MICROPHONE_NAME").ok();
        let feed = std::env::var("ROOMKIT_FEED_NAME").ok();
        // An explicit selection wins, including a partial override of the
        // legacy cable. Never join half a native pair to another device.
        if mic.is_none()
            && feed.is_none()
            && let Some(pair) = self.pair(None, None)?
        {
            return Ok(Some(pair));
        }
        self.pair(
            Some(mic.as_deref().unwrap_or(CABLE_MIC)),
            Some(feed.as_deref().unwrap_or(CABLE_FEED)),
        )
    }

    fn pair(&self, mic: Option<&str>, feed: Option<&str>) -> Result<Option<Cable>> {
        let Some(input) = self.cable_endpoint(Direction::Capture, mic)? else {
            return Ok(None);
        };
        let Some(output) = self.cable_endpoint(Direction::Render, feed)? else {
            return Ok(None);
        };
        Ok(Some(Cable {
            name: input.get_friendlyname()?,
            input: input.get_id()?,
            feed: output.get_id()?,
        }))
    }

    pub(crate) fn output_name(&mut self) -> Result<String> {
        Ok(self
            .devices
            .get_default_device(Direction::Render)?
            .get_friendlyname()?)
    }

    fn sessions(
        &self,
        processes: &Processes,
        direction: Direction,
        only: Option<&str>,
    ) -> Result<Vec<(AudioApp, IAudioSessionControl2)>> {
        let devices = self.devices.get_device_collection(direction)?;
        let mut sessions = Vec::new();
        for device in (&devices).into_iter().flatten() {
            if only.is_some_and(|id| device.get_id().as_deref().ok() != Some(id)) {
                continue;
            }
            // SAFETY: COM is initialized, each interface stays on this thread.
            // Sessions can expire between enumeration and reading their state.
            unsafe {
                let manager: IAudioSessionManager2 =
                    device.as_immdevice().Activate(CLSCTX_ALL, None)?;
                let list = manager.GetSessionEnumerator()?;
                for index in 0..list.GetCount()? {
                    let Ok(control) = list
                        .GetSession(index)
                        .and_then(|s| s.cast::<IAudioSessionControl2>())
                    else {
                        continue;
                    };
                    let (Ok(pid), Ok(state)) = (control.GetProcessId(), control.GetState()) else {
                        continue;
                    };
                    if pid == 0 || state == AudioSessionStateExpired {
                        continue;
                    }
                    let active = state == AudioSessionStateActive;
                    let name = processes.name(pid);
                    sessions.push((
                        AudioApp {
                            pid: pid as i32,
                            app_pid: pid as i32,
                            name: name.clone().unwrap_or_else(|| pid.to_string()),
                            bundle_id: name,
                            app_bundle_id: None,
                            is_playing: active && direction == Direction::Render,
                            is_recording: active && direction == Direction::Capture,
                        },
                        control,
                    ));
                }
            }
        }
        Ok(sessions)
    }

    pub(crate) fn apps(&mut self, virtual_only: bool) -> Result<Vec<AudioApp>> {
        let processes = Processes::snapshot()?;
        let only = if virtual_only {
            Some(self.cable()?.ok_or(microphone::MISSING)?.input)
        } else {
            None
        };
        let mut sessions = self.sessions(&processes, Direction::Capture, only.as_deref())?;
        if virtual_only {
            sessions.retain(|(app, _)| app.is_recording && app.pid != std::process::id() as i32);
        } else {
            sessions.extend(self.sessions(&processes, Direction::Render, None)?);
        }
        Ok(merge_apps(sessions.into_iter().map(|(app, _)| app)))
    }

    pub(crate) fn select(&mut self, target: &CaptureTarget) -> Result<Selection> {
        // Fail synchronously even if no application has started playing yet.
        // An endpoint-wide loopback would violate the process exclusions.
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: version is writable and its size field describes this layout.
        unsafe { RtlGetVersion(&mut version).ok()? };
        if version.dwBuildNumber < 20348 {
            return Err(Error::Unsupported(
                "WASAPI process loopback (requires Windows build 20348+)",
            ));
        }
        let processes = Processes::snapshot()?;
        let streams = self
            .sessions(&processes, Direction::Render, None)?
            .into_iter()
            .filter(|(a, _)| a.is_playing)
            .map(|(a, _)| (a.pid as u32, a))
            .collect();
        let mut selection = select_outputs(target, streams);
        processes.prune_trees(target, &mut selection);
        Ok(selection)
    }

    pub(crate) fn record(&mut self, source: &Source, channels: u16) -> Result<Recorder> {
        let mut client = match source {
            Source::Input(uid) => self.devices.get_device(uid)?.get_iaudioclient()?,
            Source::Output(pid) => AudioClient::new_application_loopback_client(*pid, true)?,
        };
        let format = WaveFormat::new(
            32,
            32,
            SampleType::Float,
            RATE as usize,
            channels.into(),
            None,
        );
        let mode = StreamMode::PollingShared {
            autoconvert: true,
            buffer_duration_hns: 1_000_000,
        };
        client.initialize_client(&format, Direction::Capture, mode, None)?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        Ok(Recorder {
            capture,
            client,
            bytes: Vec::new(),
            stride: usize::from(channels) * 4,
        })
    }

    pub(crate) fn player(&mut self, feed: &str) -> Result<Player> {
        let mut client = self.devices.get_device(feed)?.get_iaudioclient()?;
        let format = WaveFormat::new(32, 32, SampleType::Float, RATE as usize, 1, None);
        let mode = StreamMode::PollingShared {
            autoconvert: true,
            buffer_duration_hns: 300_000,
        };
        client.initialize_client(&format, Direction::Render, mode, None)?;
        let render = client.get_audiorenderclient()?;
        let bytes = vec![0; client.get_buffer_size()? as usize * 4];
        render.write_to_device(&bytes, None)?;
        client.start_stream()?;
        Ok(Player {
            render,
            client,
            bytes,
        })
    }

    pub(crate) fn volumes(&mut self) -> Result<Vec<Volume>> {
        let processes = Processes::snapshot()?;
        let mut volumes = Vec::new();
        for (app, control) in self.sessions(&processes, Direction::Render, None)? {
            // SAFETY: GetSessionInstanceIdentifier returns a CoTaskMem string.
            // Convert it before freeing it, including on conversion failure.
            unsafe {
                let volume: ISimpleAudioVolume = control.cast()?;
                let level = volume.GetMasterVolume()?;
                let raw = control.GetSessionInstanceIdentifier()?;
                let id = raw.to_string();
                CoTaskMemFree(Some(raw.as_ptr().cast()));
                let id = id.map_err(|e| Error::Stream(e.to_string()))?;
                volumes.push(Volume {
                    id,
                    app,
                    level,
                    volume,
                });
            }
        }
        Ok(volumes)
    }
}

pub(crate) struct Recorder {
    capture: AudioCaptureClient,
    client: AudioClient,
    bytes: Vec<u8>,
    stride: usize,
}

impl Recorder {
    pub(crate) fn ended(&self) -> bool {
        // Process loopback keeps clocking silence until removed on refresh.
        false
    }

    pub(crate) fn drain(&mut self, pending: &mut VecDeque<f32>) -> Result<()> {
        // Process loopback does not expose a reliable endpoint buffer size.
        // GetNextPacketSize is in frames. wasapi zeroes silent packets.
        while let Some(count) = self.capture.get_next_packet_size()?.filter(|&n| n > 0) {
            self.bytes.resize(count as usize * self.stride, 0);
            let (frames, _) = self.capture.read_from_device(&mut self.bytes)?;
            if frames == 0 {
                break;
            }
            let data = &self.bytes[..frames as usize * self.stride];
            pending.extend(
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes),
            );
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

pub(crate) struct Player {
    render: AudioRenderClient,
    client: AudioClient,
    bytes: Vec<u8>,
}

impl Player {
    pub(crate) fn play(&mut self, rt: &mut RtState) -> Result<()> {
        let mut samples = [0.0; RATE as usize / 100];
        // A Windows timer tick can exceed 10 ms. Refill all available space
        // on each wakeup, keeping the mixer callbacks at most 10 ms long.
        let mut remaining = self.client.get_available_space_in_frames()? as usize;
        if remaining == 0 {
            return Ok(());
        }
        self.bytes.clear();
        while remaining > 0 {
            let count = remaining.min(samples.len());
            rt.render(&mut samples[..count]);
            self.bytes
                .extend(samples[..count].iter().flat_map(|s| s.to_le_bytes()));
            remaining -= count;
        }
        self.render.write_to_device(&self.bytes, None)?;
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

pub(crate) type Level = f32;
pub(crate) struct Volume {
    pub(crate) id: String,
    pub(crate) app: AudioApp,
    pub(crate) level: Level,
    volume: ISimpleAudioVolume,
}

impl Volume {
    pub(crate) fn apply(&self, _: &mut Session, original: Level, gain: f32) -> Result<Level> {
        let level = original * gain;
        if self.level != level {
            // SAFETY: null means no event context. This interface is for one
            // application session, never the entire endpoint.
            unsafe { self.volume.SetMasterVolume(level, ptr::null())? };
        }
        Ok(level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasapi::Role;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;

    #[test]
    #[ignore = "needs the native Windows driver and no cable name overrides"]
    fn native_microphone_endpoints() -> Result<()> {
        let mut session = Session::connect()?;
        let cable = session.cable()?.expect("virtual microphone pair");
        assert!(native(&session.devices.get_device(&cable.input)?));
        assert!(native(&session.devices.get_device(&cable.feed)?));
        assert_ne!(cable.input, cable.feed);
        assert!(session.inputs()?.iter().all(|d| d.uid != cable.input));
        // A machine without speakers may have no default output. It must
        // never route system sounds or call playback to the microphone.
        for direction in [Direction::Render, Direction::Capture] {
            for role in [Role::Console, Role::Multimedia, Role::Communications] {
                match session.devices.get_default_device_for_role(direction, role) {
                    Ok(device) => assert!(
                        !native(&device),
                        "RoomKit is default for {direction} {role}"
                    ),
                    Err(WasapiError::Windows(e)) if e.code() == ERROR_NOT_FOUND.to_hresult() => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }

    // The private recorder can target this silent test process directly, even
    // without speakers. The public selector always excludes the caller.
    #[test]
    #[ignore = "needs the Windows audio service and build 20348 or later"]
    fn wasapi_loopback() -> Result<()> {
        let mut session = Session::connect()?;
        let mut recorder = session.record(&Source::Output(std::process::id()), 1)?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        recorder.drain(&mut VecDeque::new())
    }
}
