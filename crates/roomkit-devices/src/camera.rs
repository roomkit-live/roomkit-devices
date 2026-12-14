//! A 720p RoomKit Camera writer. macOS receives BGRA frames. The Windows
//! Media Foundation and Linux V4L2 backends convert those frames to NV12.
use crate::{Error, Result};
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
const PIXELS: usize = WIDTH * HEIGHT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb24,
    Bgr24,
    I420,
    Nv12,
}

impl PixelFormat {
    fn bytes(self, pixels: usize) -> usize {
        match self {
            Self::Rgb24 | Self::Bgr24 => pixels * 3,
            Self::I420 | Self::Nv12 => pixels * 3 / 2,
        }
    }
}

struct Converter {
    width: usize,
    height: usize,
    format: PixelFormat,
    columns: Vec<usize>,
    rows: Vec<usize>,
    pixels: Vec<[u8; 4]>,
}

impl Converter {
    fn new(width: usize, height: usize, format: PixelFormat) -> Result<Self> {
        if !(2..=16384).contains(&width)
            || !(2..=16384).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err(Error::InvalidConfig(
                "camera dimensions must be even and in 2..=16384".into(),
            ));
        }
        // Preserve aspect ratio. The black margins never change between writes.
        let w = WIDTH.min((width * HEIGHT / height).max(1));
        let h = HEIGHT.min((height * WIDTH / width).max(1));
        Ok(Self {
            width,
            height,
            format,
            columns: (0..w).map(|x| x * width / w).collect(),
            rows: (0..h).map(|y| y * height / h).collect(),
            pixels: vec![[0, 0, 0, 255]; PIXELS],
        })
    }

    fn convert(&mut self, src: &[u8]) -> Result<&[[u8; 4]]> {
        let len = self.width * self.height;
        let expected = self.format.bytes(len);
        if src.len() != expected {
            return Err(Error::InvalidConfig(format!(
                "expected {expected} bytes, got {}",
                src.len()
            )));
        }
        let top = (HEIGHT - self.rows.len()) / 2;
        let left = (WIDTH - self.columns.len()) / 2;
        for (row, &y) in self.rows.iter().enumerate() {
            let start = (top + row) * WIDTH + left;
            let dest = &mut self.pixels[start..start + self.columns.len()];
            for (out, &x) in dest.iter_mut().zip(&self.columns) {
                let i = y * self.width + x;
                *out = match self.format {
                    PixelFormat::Rgb24 => [src[3 * i + 2], src[3 * i + 1], src[3 * i], 255],
                    PixelFormat::Bgr24 => [src[3 * i], src[3 * i + 1], src[3 * i + 2], 255],
                    PixelFormat::I420 | PixelFormat::Nv12 => {
                        let j = (y / 2) * (self.width / 2) + x / 2;
                        let (u, v) = if self.format == PixelFormat::I420 {
                            (src[len + j], src[len + len / 4 + j])
                        } else {
                            (src[len + 2 * j], src[len + 2 * j + 1])
                        };
                        yuv(src[i], u, v)
                    }
                }
            }
        }
        Ok(&self.pixels)
    }
}

// Limited-range BT.601, chroma shared by each 2x2 group.
fn yuv(y: u8, u: u8, v: u8) -> [u8; 4] {
    let y = 298 * (i32::from(y) - 16) + 128;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    let clip = |x: i32| ((x >> 8).clamp(0, 255)) as u8;
    [
        clip(y + 516 * u),
        clip(y - 100 * u - 208 * v),
        clip(y + 409 * v),
        255,
    ]
}

unsafe extern "C" {
    fn rk_camera_open(device: *const c_char, out: *mut *mut c_void) -> c_int;
    fn rk_camera_write(camera: *mut c_void, pixels: *const u8) -> c_int;
    fn rk_camera_close(camera: *mut c_void);
}

static WRITING: AtomicBool = AtomicBool::new(false);

/// A single producer. Drop the writer to release the device.
pub struct VirtualCamera {
    handle: NonNull<c_void>,
    converter: Converter,
}

// SAFETY: the platform handles are movable and exclusively accessed by &mut self.
// Windows keeps COM objects on a dedicated thread.
unsafe impl Send for VirtualCamera {}

impl VirtualCamera {
    pub fn open(
        width: usize,
        height: usize,
        format: PixelFormat,
        device: Option<&str>,
    ) -> Result<Self> {
        let converter = Converter::new(width, height, format)?;
        let name = CString::new(device.unwrap_or(""))
            .map_err(|_| Error::InvalidConfig("camera name contains NUL".into()))?;
        if WRITING.swap(true, Ordering::AcqRel) {
            return Err(Error::Stream("RoomKit Camera already has a writer".into()));
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: the backend copies the name and returns an owned opaque handle on success.
        let status = unsafe { rk_camera_open(name.as_ptr(), &mut handle) };
        if let Some(handle) = NonNull::new(handle) {
            return Ok(Self { handle, converter });
        }
        WRITING.store(false, Ordering::Release);
        Err(match status {
            -1 => Error::NotInstalled("RoomKit Camera"),
            #[cfg(target_os = "macos")]
            -4 => Error::Stream("RoomKit Camera is in use or denied the writer".into()),
            #[cfg(target_os = "macos")]
            -2 => Error::Stream(
                "RoomKit Camera has no input stream. Update the camera extension".into(),
            ),
            #[cfg(target_os = "linux")]
            n if n == -libc::EACCES => {
                Error::NotPermitted("RoomKit Camera needs write access to the loopback device")
            }
            #[cfg(target_os = "linux")]
            n if n == -libc::EBUSY => Error::Stream("the loopback camera is busy".into()),
            #[cfg(target_os = "windows")]
            n if n == 0x80070032u32 as i32 => {
                Error::Unsupported("Media Foundation virtual cameras (Windows 11 required)")
            }
            _ => Error::Os {
                call: "open RoomKit Camera",
                status,
            },
        })
    }

    /// Send a tightly packed raw frame. False means the bounded output queue
    /// was full and the frame was dropped instead of delaying the live producer.
    pub fn send(&mut self, data: &[u8]) -> Result<bool> {
        let pixels = self.converter.convert(data)?;
        // SAFETY: the platform call copies the 1280x720 BGRA pixels before returning.
        match unsafe { rk_camera_write(self.handle.as_ptr(), pixels.as_ptr().cast()) } {
            0 => Ok(true),
            1 => Ok(false),
            status => Err(Error::Os {
                call: "write RoomKit Camera",
                status,
            }),
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        // SAFETY: only this writer owns the handle, with no concurrent sends.
        unsafe { rk_camera_close(self.handle.as_ptr()) }
        WRITING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_layout_and_letterboxing() {
        for (format, rgb) in [
            (PixelFormat::Rgb24, [10, 20, 30]),
            (PixelFormat::Bgr24, [30, 20, 10]),
        ] {
            let mut c = Converter::new(2, 2, format).unwrap();
            assert!(c.convert(&[0; 11]).is_err());
            assert!(c.convert(&[0; 13]).is_err());
            let pixels = c.convert(&rgb.repeat(4)).unwrap();
            assert_eq!(pixels[279], [0, 0, 0, 255]);
            assert_eq!(pixels[280], [30, 20, 10, 255]);
            assert_eq!(pixels[719 * WIDTH + 999], [30, 20, 10, 255]);
            assert_eq!(pixels[719 * WIDTH + 1000], [0, 0, 0, 255]);
        }
        for w in [0, 1, 3, usize::MAX] {
            assert!(Converter::new(w, 2, PixelFormat::Rgb24).is_err());
        }
    }

    #[test]
    fn planar_and_interleaved_chroma() {
        assert_eq!(yuv(16, 128, 128), [0, 0, 0, 255]);
        assert_eq!(yuv(235, 128, 128), [255; 4]);
        for (format, uv) in [
            (PixelFormat::I420, [90, 54, 240, 34]),
            (PixelFormat::Nv12, [90, 240, 54, 34]),
        ] {
            let mut src = vec![81, 81, 145, 145, 81, 81, 145, 145];
            src.extend(uv);
            let mut c = Converter::new(4, 2, format).unwrap();
            let p = c.convert(&src).unwrap();
            assert_eq!(p[0], [0, 0, 0, 255]);
            assert_eq!(p[40 * WIDTH], [0, 0, 255, 255]);
            assert_eq!(p[40 * WIDTH + 640], [1, 255, 0, 255]);
        }
    }
}
