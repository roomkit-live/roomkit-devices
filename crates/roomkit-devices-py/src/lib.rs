//! Python binding: `roomkit_devices._native`. The Python package re-exports it.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pyo3::create_exception;
use pyo3::exceptions::{PyEOFError, PyPermissionError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use roomkit_devices as core;

create_exception!(
    roomkit_devices,
    DevicesError,
    PyRuntimeError,
    "A device failed."
);
create_exception!(
    roomkit_devices,
    UnsupportedError,
    DevicesError,
    "This system has no backend for the feature."
);
create_exception!(
    roomkit_devices,
    NotInstalledError,
    DevicesError,
    "The feature needs a driver this computer does not have."
);

fn to_py(err: core::Error) -> PyErr {
    let message = err.to_string();
    match err {
        core::Error::Unsupported(_) => UnsupportedError::new_err(message),
        core::Error::NotInstalled(_) => NotInstalledError::new_err(message),
        core::Error::NotPermitted(_) => PyPermissionError::new_err(message),
        core::Error::InvalidConfig(_) => PyValueError::new_err(message),
        core::Error::Closed => PyEOFError::new_err(message),
        core::Error::Os { .. } | core::Error::Stream(_) => DevicesError::new_err(message),
    }
}

/// A block of interleaved signed 16-bit PCM (`s16le`), as RoomKit's ``AudioFrame`` carries it.
#[pyclass(frozen, module = "roomkit_devices._native", name = "AudioFrame")]
struct AudioFrame(core::AudioFrame);

#[pymethods]
impl AudioFrame {
    /// The input that delivered the samples.
    #[getter]
    fn audio_source(&self) -> &'static str {
        self.0.audio_source.as_str()
    }

    /// Direction relative to the consuming application.
    #[getter]
    fn audio_direction(&self) -> &'static str {
        "inbound"
    }

    /// The samples as little-endian bytes.
    #[getter]
    fn data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let samples = &self.0.samples;
        PyBytes::new_with(py, samples.len() * 2, |buf| {
            for (out, s) in buf.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                out.copy_from_slice(&s.to_le_bytes());
            }
            Ok(())
        })
    }

    #[getter]
    fn sample_rate(&self) -> u32 {
        self.0.sample_rate
    }

    #[getter]
    fn channels(&self) -> u16 {
        self.0.channels
    }

    /// Bytes per sample: always 2.
    #[getter]
    fn sample_width(&self) -> u8 {
        2
    }

    /// When the first sample was heard, on the clock of ``time.monotonic_ns()``.
    #[getter]
    fn timestamp_ns(&self) -> u64 {
        self.0.timestamp_ns
    }

    /// Samples per channel.
    #[getter]
    fn frames(&self) -> usize {
        self.0.frames()
    }

    #[getter]
    fn duration_ms(&self) -> f64 {
        self.0.duration().as_secs_f64() * 1000.0
    }

    fn __repr__(&self) -> String {
        format!(
            "AudioFrame({} Hz, {} ch, {:.0} ms, t={})",
            self.0.sample_rate,
            self.0.channels,
            self.0.duration().as_secs_f64() * 1000.0,
            self.0.timestamp_ns
        )
    }
}

/// A process that has opened an audio device.
#[pyclass(frozen, module = "roomkit_devices._native", name = "AudioApp")]
struct AudioApp(core::AudioApp);

#[pymethods]
impl AudioApp {
    #[getter]
    fn pid(&self) -> i32 {
        self.0.pid
    }

    #[getter]
    fn bundle_id(&self) -> Option<&str> {
        self.0.bundle_id.as_deref()
    }

    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }

    /// The app this process works for (Chrome for its helper, Safari or a Tauri app for
    /// ``com.apple.WebKit.GPU``); its own pid when it works for itself.
    #[getter]
    fn app_pid(&self) -> i32 {
        self.0.app_pid
    }

    /// That app's bundle ID, when it is another process.
    #[getter]
    fn app_bundle_id(&self) -> Option<&str> {
        self.0.app_bundle_id.as_deref()
    }

    /// Playing sound right now.
    #[getter]
    fn is_playing(&self) -> bool {
        self.0.is_playing
    }

    /// Recording (a microphone) right now.
    #[getter]
    fn is_recording(&self) -> bool {
        self.0.is_recording
    }

    fn __repr__(&self) -> String {
        format!(
            "AudioApp(pid={}, bundle_id={:?}, name={:?}, app={:?}, playing={}, recording={})",
            self.0.pid,
            self.0.bundle_id.as_deref().unwrap_or(""),
            self.0.name,
            self.0.app_bundle_id.as_deref().unwrap_or(""),
            self.0.is_playing,
            self.0.is_recording
        )
    }
}

/// Live capture of a microphone, selected applications, or system output as fixed-size frames.
#[pyclass(module = "roomkit_devices._native", name = "AudioCapture")]
struct AudioCapture {
    config: core::CaptureConfig,
    inner: Mutex<Option<Arc<core::AudioCapture>>>,
}

impl AudioCapture {
    fn configured(
        target: core::CaptureTarget,
        sample_rate: u32,
        channels: u16,
        frame_ms: u32,
        buffer_ms: u32,
    ) -> PyResult<Self> {
        let config = core::CaptureConfig {
            target,
            sample_rate,
            channels,
            frame_ms,
            buffer_ms,
        };
        config.validate().map_err(to_py)?;
        Ok(Self {
            config,
            inner: Mutex::new(None),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Option<Arc<core::AudioCapture>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn current(&self) -> PyResult<Arc<core::AudioCapture>> {
        self.inner()
            .clone()
            .ok_or_else(|| DevicesError::new_err("the capture was never started"))
    }
}

#[pymethods]
impl AudioCapture {
    #[new]
    #[pyo3(signature = (
        *,
        bundle_ids = None,
        pids = None,
        system = false,
        exclude_bundle_ids = None,
        exclude_pids = None,
        sample_rate = 16_000,
        channels = 1,
        frame_ms = 20,
        buffer_ms = 2_000,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        bundle_ids: Option<Vec<String>>,
        pids: Option<Vec<i32>>,
        system: bool,
        exclude_bundle_ids: Option<Vec<String>>,
        exclude_pids: Option<Vec<i32>>,
        sample_rate: u32,
        channels: u16,
        frame_ms: u32,
        buffer_ms: u32,
    ) -> PyResult<Self> {
        let target = if system {
            if bundle_ids.is_some() || pids.is_some() {
                return Err(PyValueError::new_err(
                    "system=True captures everything: name what to leave out with exclude_*",
                ));
            }
            core::CaptureTarget::System {
                exclude_bundle_ids: exclude_bundle_ids.unwrap_or_default(),
                exclude_pids: exclude_pids.unwrap_or_default(),
            }
        } else {
            if exclude_bundle_ids.is_some() || exclude_pids.is_some() {
                return Err(PyValueError::new_err(
                    "exclude_* only applies with system=True",
                ));
            }
            core::CaptureTarget::Apps {
                bundle_ids: bundle_ids.unwrap_or_default(),
                pids: pids.unwrap_or_default(),
            }
        };
        Self::configured(target, sample_rate, channels, frame_ms, buffer_ms)
    }

    /// Capture the default input, or the input selected by its Core Audio device UID.
    #[staticmethod]
    #[pyo3(signature = (*, device_uid = None, sample_rate = 16_000, channels = 1, frame_ms = 20, buffer_ms = 2_000))]
    fn microphone(
        device_uid: Option<String>,
        sample_rate: u32,
        channels: u16,
        frame_ms: u32,
        buffer_ms: u32,
    ) -> PyResult<Self> {
        Self::configured(
            core::CaptureTarget::Microphone { device_uid },
            sample_rate,
            channels,
            frame_ms,
            buffer_ms,
        )
    }

    /// Starts capturing. A capture stopped earlier starts afresh.
    fn start(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| {
            let mut inner = self.inner();
            if inner.as_ref().is_some_and(|c| c.is_running()) {
                return Err(core::Error::Stream("the capture is already running".into()));
            }
            *inner = Some(Arc::new(core::AudioCapture::start(self.config.clone())?));
            Ok(())
        })
        .map_err(to_py)
    }

    /// The next frame, or ``None`` when ``timeout`` seconds pass first (``None`` waits).
    /// Once stopped, the frames already captured come out, then ``EOFError``.
    #[pyo3(signature = (timeout = None))]
    fn read(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<Option<AudioFrame>> {
        let timeout = match timeout {
            Some(t) if !(t >= 0.0 && t.is_finite()) => {
                return Err(PyValueError::new_err(
                    "timeout must be a non-negative number",
                ));
            }
            t => t.map(Duration::from_secs_f64),
        };
        let capture = self.current()?;
        let frame = py.detach(|| capture.read(timeout)).map_err(to_py)?;
        Ok(frame.map(AudioFrame))
    }

    /// Stops capturing and releases the device. Idempotent.
    fn stop(&self, py: Python<'_>) {
        py.detach(|| {
            if let Some(capture) = self.inner().as_ref() {
                capture.stop();
            }
        });
    }

    #[getter]
    fn running(&self) -> bool {
        self.inner().as_ref().is_some_and(|c| c.is_running())
    }

    /// Rate of the frames read.
    #[getter]
    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    #[getter]
    fn channels(&self) -> u16 {
        self.config.channels
    }

    #[getter]
    fn frame_ms(&self) -> u32 {
        self.config.frame_ms
    }

    /// The rate and channel count the OS delivers, before conversion.
    #[getter]
    fn source_format(&self) -> PyResult<(u32, u16)> {
        Ok(self.current()?.source_format())
    }

    /// The processes captured right now (or left out, with ``system=True``).
    #[getter]
    fn matched_pids(&self) -> PyResult<Vec<i32>> {
        Ok(self.current()?.matched_pids())
    }

    /// Frames dropped because the reader fell behind by more than ``buffer_ms``.
    #[getter]
    fn dropped_frames(&self) -> PyResult<u64> {
        Ok(self.current()?.dropped_frames())
    }

    /// Device frames lost before conversion.
    #[getter]
    fn overruns(&self) -> PyResult<u64> {
        Ok(self.current()?.overruns())
    }

    fn __enter__(slf: PyRef<'_, Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        slf.start(py)?;
        Ok(slf.into())
    }

    #[pyo3(signature = (*_exc))]
    fn __exit__(&self, py: Python<'_>, _exc: &Bound<'_, pyo3::types::PyTuple>) -> bool {
        self.stop(py);
        false
    }
}

/// An input device a passthrough can relay.
#[pyclass(frozen, module = "roomkit_devices._native", name = "InputDevice")]
struct InputDevice(core::InputDevice);

#[pymethods]
impl InputDevice {
    /// What ``VirtualMicrophone(passthrough=...)`` takes.
    #[getter]
    fn uid(&self) -> &str {
        &self.0.uid
    }

    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }

    #[getter]
    fn channels(&self) -> u16 {
        self.0.channels
    }

    #[getter]
    fn sample_rate(&self) -> u32 {
        self.0.sample_rate
    }

    /// The system's default input right now.
    #[getter]
    fn is_default(&self) -> bool {
        self.0.is_default
    }

    fn __repr__(&self) -> String {
        format!(
            "InputDevice(uid={:?}, name={:?}, {} ch, {} Hz{})",
            self.0.uid,
            self.0.name,
            self.0.channels,
            self.0.sample_rate,
            if self.0.is_default { ", default" } else { "" }
        )
    }
}

/// Plays audio into RoomKit Microphone, the virtual input a video call can pick.
#[pyclass(module = "roomkit_devices._native", name = "VirtualMicrophone")]
struct VirtualMicrophone {
    config: core::MicrophoneConfig,
    inner: Mutex<Option<Arc<core::VirtualMicrophone>>>,
}

impl VirtualMicrophone {
    fn inner(&self) -> MutexGuard<'_, Option<Arc<core::VirtualMicrophone>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn current(&self) -> PyResult<Arc<core::VirtualMicrophone>> {
        self.inner()
            .clone()
            .ok_or_else(|| DevicesError::new_err("the microphone was never started"))
    }
}

#[pymethods]
impl VirtualMicrophone {
    /// ``passthrough``: ``True`` relays the default input (your real microphone) beside the
    /// assistant, a device UID relays that device, ``False`` carries the assistant alone.
    #[new]
    #[pyo3(signature = (*, buffer_ms = 1_000, passthrough = None))]
    fn new(buffer_ms: u32, passthrough: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let passthrough = match passthrough {
            None => core::Passthrough::Off,
            Some(value) => {
                if let Ok(on) = value.extract::<bool>() {
                    if on {
                        core::Passthrough::DefaultInput
                    } else {
                        core::Passthrough::Off
                    }
                } else if let Ok(uid) = value.extract::<String>() {
                    core::Passthrough::Device(uid)
                } else {
                    return Err(PyValueError::new_err(
                        "passthrough is True, False or an input device's UID",
                    ));
                }
            }
        };
        let config = core::MicrophoneConfig {
            buffer_ms,
            passthrough,
        };
        config.validate().map_err(to_py)?;
        Ok(Self {
            config,
            inner: Mutex::new(None),
        })
    }

    /// Starts playing into the microphone, and relaying the passthrough. Raises
    /// ``NotInstalledError`` without the driver or virtual cable.
    fn start(&self, py: Python<'_>) -> PyResult<()> {
        if self.inner().as_ref().is_some_and(|m| m.is_open()) {
            return Err(DevicesError::new_err("the microphone is already running"));
        }
        let config = self.config.clone();
        let mic = py
            .detach(|| core::VirtualMicrophone::open(config))
            .map_err(to_py)?;
        *self.inner() = Some(Arc::new(mic));
        Ok(())
    }

    /// Queues ``s16le`` audio and returns once it is queued: it waits while ``buffer_ms`` of
    /// audio is ahead, so a voice generated faster than real time goes out at speaking speed.
    /// Returns early when ``clear()`` drops it.
    #[pyo3(signature = (data, sample_rate, channels = 1))]
    fn write(&self, py: Python<'_>, data: &[u8], sample_rate: u32, channels: u16) -> PyResult<()> {
        if !data.len().is_multiple_of(2) {
            return Err(PyValueError::new_err(
                "data must be 16-bit samples (an even number of bytes)",
            ));
        }
        let samples: Vec<i16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        let mic = self.current()?;
        py.detach(|| mic.write(&samples, sample_rate, channels))
            .map_err(to_py)
    }

    /// Queues what is held back of the last writes (up to 10 ms): call it when an utterance
    /// ends.
    fn flush(&self, py: Python<'_>) -> PyResult<()> {
        let mic = self.current()?;
        py.detach(|| mic.flush()).map_err(to_py)
    }

    /// Drops everything queued and not yet played: the microphone falls silent at once.
    fn clear(&self) -> PyResult<()> {
        self.current()?.clear();
        Ok(())
    }

    /// Stops playing into the microphone. Idempotent.
    fn stop(&self, py: Python<'_>) {
        let mic = self.inner().clone();
        if let Some(mic) = mic {
            py.detach(|| mic.close());
        }
    }

    #[getter]
    fn running(&self) -> bool {
        self.inner().as_ref().is_some_and(|m| m.is_open())
    }

    #[getter]
    fn buffer_ms(&self) -> u32 {
        self.config.buffer_ms
    }

    /// The relayed microphone's name, or ``None`` without a passthrough.
    #[getter]
    fn passthrough_device(&self) -> PyResult<Option<String>> {
        Ok(self.current()?.passthrough_device().map(str::to_owned))
    }

    /// Silences the relayed microphone — you, not the assistant. A call's own mute button
    /// would silence both.
    #[getter]
    fn passthrough_muted(&self) -> PyResult<bool> {
        Ok(self.current()?.passthrough_muted())
    }

    #[setter]
    fn set_passthrough_muted(&self, muted: bool) -> PyResult<()> {
        self.current()?.set_passthrough_muted(muted);
        Ok(())
    }

    /// How often the relayed microphone's audio came late.
    #[getter]
    fn passthrough_underflows(&self) -> PyResult<u64> {
        Ok(self.current()?.passthrough_underflows())
    }

    /// Milliseconds of audio queued and not yet played.
    #[getter]
    fn queued_ms(&self) -> PyResult<f64> {
        Ok(self.current()?.queued().as_secs_f64() * 1000.0)
    }

    /// How often the microphone ran out in the middle of queued audio.
    #[getter]
    fn underruns(&self) -> PyResult<u64> {
        Ok(self.current()?.underruns())
    }

    /// The rate and channel count the microphone runs at.
    #[getter]
    fn device_format(&self) -> PyResult<(u32, u16)> {
        Ok(self.current()?.device_format())
    }

    fn __enter__(slf: PyRef<'_, Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        slf.start(py)?;
        Ok(slf.into())
    }

    #[pyo3(signature = (*_exc))]
    fn __exit__(&self, py: Python<'_>, _exc: &Bound<'_, pyo3::types::PyTuple>) -> bool {
        self.stop(py);
        false
    }
}

/// Lowers what other applications play while an assistant talks, and brings it back.
#[pyclass(module = "roomkit_devices._native", name = "OutputDucker")]
struct OutputDucker {
    config: core::DuckingConfig,
    inner: core::OutputDucker,
}

#[pymethods]
impl OutputDucker {
    /// Opens nothing yet: ``duck()`` does. ``level_db``: their level while lowered, below what
    /// they play (−60 to 0). ``fade_ms``: how long the level takes to go down and come back.
    /// ``exclude_bundle_ids`` / ``exclude_pids``: applications left as they are, beside this
    /// process, which is never lowered.
    #[new]
    #[pyo3(signature = (*, level_db = -15.0, fade_ms = 300, exclude_bundle_ids = Vec::new(), exclude_pids = Vec::new()))]
    fn new(
        level_db: f32,
        fade_ms: u32,
        exclude_bundle_ids: Vec<String>,
        exclude_pids: Vec<i32>,
    ) -> PyResult<Self> {
        let config = core::DuckingConfig {
            level_db,
            fade_ms,
            exclude_bundle_ids,
            exclude_pids,
        };
        let inner = core::OutputDucker::new(config.clone()).map_err(to_py)?;
        Ok(Self { config, inner })
    }

    /// Lowers the other applications, fading down. Idempotent; a fade back up still under way
    /// turns around. Raises ``PermissionError`` before lowering anything when macOS does not
    /// let this app hear them, ``UnsupportedError`` before macOS 14.2.
    fn duck(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| self.inner.duck()).map_err(to_py)
    }

    /// Fades the other applications back up, then lets them play directly again; returns
    /// once done (the fade's length). Idempotent.
    fn restore(&self, py: Python<'_>) {
        py.detach(|| self.inner.restore());
    }

    /// Lets the other applications play directly again at once. Idempotent.
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.inner.close());
    }

    /// Lowering them right now.
    #[getter]
    fn ducked(&self) -> bool {
        self.inner.is_ducked()
    }

    /// The current default output. Linux and Windows keep each application on its own output.
    #[getter]
    fn output_device(&self) -> Option<String> {
        self.inner.output_device()
    }

    /// Why lowering stopped by itself (no output left to play them on), if it did.
    #[getter]
    fn error(&self) -> Option<String> {
        self.inner.error()
    }

    /// How often their sound came late to the output (a click each time).
    #[getter]
    fn underflows(&self) -> u64 {
        self.inner.underflows()
    }

    #[getter]
    fn level_db(&self) -> f32 {
        self.config.level_db
    }

    #[getter]
    fn fade_ms(&self) -> u32 {
        self.config.fade_ms
    }

    fn __enter__(slf: PyRef<'_, Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        slf.duck(py)?;
        Ok(slf.into())
    }

    #[pyo3(signature = (*_exc))]
    fn __exit__(&self, py: Python<'_>, _exc: &Bound<'_, pyo3::types::PyTuple>) -> bool {
        self.restore(py);
        false
    }
}

/// The input devices a passthrough can relay: every one but RoomKit's own.
#[pyfunction]
fn list_input_devices(py: Python<'_>) -> PyResult<Vec<InputDevice>> {
    let devices = py.detach(core::list_input_devices).map_err(to_py)?;
    Ok(devices.into_iter().map(InputDevice).collect())
}

/// Whether the virtual microphone and its feed are available.
#[pyfunction]
fn virtual_microphone_installed(py: Python<'_>) -> bool {
    py.detach(core::virtual_microphone_installed)
}

/// Every process that has opened an audio device.
#[pyfunction]
fn list_audio_apps(py: Python<'_>) -> PyResult<Vec<AudioApp>> {
    let apps = py.detach(core::list_audio_apps).map_err(to_py)?;
    Ok(apps.into_iter().map(AudioApp).collect())
}

/// RoomKit Microphone's name as the system shows it (in a call's device list, in
/// sounddevice's), read from the device itself; ``None`` without the driver or virtual cable. Match devices by
/// it, never by a copy of the name.
#[pyfunction]
fn virtual_microphone_name(py: Python<'_>) -> PyResult<Option<String>> {
    py.detach(core::virtual_microphone_name).map_err(to_py)
}

/// The processes recording from RoomKit Microphone right now: the calls it speaks into (a
/// browser's audio helper for a web call). Raises ``NotInstalledError`` without the driver or virtual cable.
#[pyfunction]
fn list_virtual_microphone_apps(py: Python<'_>) -> PyResult<Vec<AudioApp>> {
    let apps = py
        .detach(core::list_virtual_microphone_apps)
        .map_err(to_py)?;
    Ok(apps.into_iter().map(AudioApp).collect())
}

/// ``"granted"``, ``"denied"``, ``"not_determined"`` or ``"unknown"``: whether captures will
/// hear anything. Without it, macOS delivers silence rather than an error.
#[pyfunction]
fn audio_capture_permission() -> &'static str {
    match core::audio_capture_permission() {
        core::Permission::Granted => "granted",
        core::Permission::Denied => "denied",
        core::Permission::NotDetermined => "not_determined",
        core::Permission::Unknown => "unknown",
    }
}

/// Native, bounded virtual camera writer shared with Rust callers.
#[pyclass(frozen, module = "roomkit_devices._native", name = "CameraWriter")]
struct CameraWriter(Mutex<Option<core::VirtualCamera>>);

#[pymethods]
impl CameraWriter {
    #[new]
    #[pyo3(signature=(width, height, codec, device=None))]
    fn new(
        py: Python<'_>,
        width: usize,
        height: usize,
        codec: &str,
        device: Option<&str>,
    ) -> PyResult<Self> {
        let format = match codec {
            "raw_rgb24" => core::PixelFormat::Rgb24,
            "raw_bgr24" => core::PixelFormat::Bgr24,
            "raw_yuv420p" => core::PixelFormat::I420,
            "raw_nv12" => core::PixelFormat::Nv12,
            _ => return Err(PyValueError::new_err("expected a raw video format")),
        };
        let writer = py
            .detach(|| core::VirtualCamera::open(width, height, format, device))
            .map_err(to_py)?;
        Ok(Self(Mutex::new(Some(writer))))
    }

    fn send(&self, py: Python<'_>, data: &[u8]) -> PyResult<bool> {
        py.detach(|| {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .ok_or(core::Error::Closed)?
                .send(data)
        })
        .map_err(to_py)
    }

    fn close(&self, py: Python<'_>) {
        py.detach(|| {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        });
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("DevicesError", py.get_type::<DevicesError>())?;
    m.add("UnsupportedError", py.get_type::<UnsupportedError>())?;
    m.add("NotInstalledError", py.get_type::<NotInstalledError>())?;
    m.add_class::<AudioFrame>()?;
    m.add_class::<AudioApp>()?;
    m.add_class::<AudioCapture>()?;
    m.add("AppAudioCapture", py.get_type::<AudioCapture>())?;
    m.add_class::<VirtualMicrophone>()?;
    m.add_class::<CameraWriter>()?;
    m.add_class::<InputDevice>()?;
    m.add_class::<OutputDucker>()?;
    m.add_function(wrap_pyfunction!(list_audio_apps, m)?)?;
    m.add_function(wrap_pyfunction!(audio_capture_permission, m)?)?;
    m.add_function(wrap_pyfunction!(virtual_microphone_installed, m)?)?;
    m.add_function(wrap_pyfunction!(list_input_devices, m)?)?;
    m.add_function(wrap_pyfunction!(list_virtual_microphone_apps, m)?)?;
    m.add_function(wrap_pyfunction!(virtual_microphone_name, m)?)?;
    Ok(())
}
