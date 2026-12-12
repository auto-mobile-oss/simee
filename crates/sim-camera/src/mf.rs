//! Windows cameras through Media Foundation: `MFEnumDeviceSources` lists the video capture
//! devices (physical, and virtual ones such as OBS Virtual Camera) by friendly name and symbolic
//! link, their native media types become the formats, and a capture is an `IMFSourceReader` read
//! one sample at a time on the capture thread of `stream`'s loop (this module is the `Device`
//! under it, as `v4l2.rs` is on Linux). Samples stay in the camera's own format (NV12, YUY2, I420
//! or Motion JPEG), converted on demand by `convert`. Hot-plug is a device interface notification
//! (`CM_Register_Notification`) for the camera classes. The camera permission is read from the
//! privacy settings' registry keys (Settings > Privacy & security > Camera), never prompting.
//!
//! The choice of a native type and the way a frame is laid out are plain functions over
//! [`Native`], tested on every host; only `host` talks to Windows.
#![allow(unsafe_code)]

use crate::catalog::Format;
use crate::convert::{self, fourcc_text};
use crate::select::{Interval, Rates};

/// One native media type of a camera, as its attributes state it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Native {
    /// The format as `convert` names it (`YUYV` for Media Foundation's `YUY2`); anything this
    /// crate can't convert keeps the subtype's own code.
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    /// The highest rate this type runs at, and the lowest (the same for a fixed rate).
    pub fastest: Interval,
    pub slowest: Interval,
}

/// A media subtype GUID's first field is its fourcc (`MFVideoFormat_NV12` is `'NV12'` plus the
/// fourcc-GUID tail): Media Foundation's names for the formats `convert` knows.
pub(crate) fn normalize_subtype(data1: u32) -> u32 {
    match &data1.to_le_bytes() {
        b"YUY2" => convert::YUYV,
        b"I420" | b"IYUV" => convert::YU12,
        _ => data1,
    }
}

/// An attribute holding two `u32`s in one `u64` (`MF_MT_FRAME_SIZE`: width, height; the frame
/// rates: numerator, denominator), high word first.
pub(crate) fn unpack(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

/// Frames a second `num/den` as the interval between frames.
fn interval(rate: u64) -> Option<Interval> {
    let (num, den) = unpack(rate);
    (num > 0 && den > 0).then_some(Interval { num: u64::from(den), den: u64::from(num) })
}

impl Native {
    /// A type from its attributes: the subtype's first field, `MF_MT_FRAME_SIZE`, and the packed rates (`MF_MT_FRAME_RATE`, and its `_RANGE_MIN` and `_RANGE_MAX`
    /// when the camera states a range). `None` without a size.
    pub(crate) fn new(subtype: u32, size: u64, rate: Option<u64>, min: Option<u64>, max: Option<u64>) -> Option<Native> {
        let (width, height) = unpack(size);
        if width == 0 || height == 0 {
            return None;
        }
        let fixed = rate.and_then(interval);
        let fastest = max.and_then(interval).or(fixed);
        let slowest = min.and_then(interval).or(fixed);
        // A type with no rate runs at whatever the camera does: 30 fps is the stand-in for ranking.
        let stand_in = Interval { num: 1, den: 30 };
        Some(Native {
            fourcc: normalize_subtype(subtype),
            width,
            height,
            fastest: fastest.or(slowest).unwrap_or(stand_in),
            slowest: slowest.or(fastest).unwrap_or(stand_in),
        })
    }

    /// Bytes per row of the Y plane (or of the packed rows) of a frame as `read_frame` leaves it:
    /// unpadded, whatever the camera's own pitch. 0 for Motion JPEG, which has none.
    pub(crate) fn row_bytes(&self) -> u32 {
        match self.fourcc {
            convert::YUYV => self.width * 2,
            convert::NV12 | convert::YU12 => self.width,
            _ => 0,
        }
    }

    fn rates(&self) -> Rates {
        Rates { fastest: self.fastest, slowest: self.slowest }
    }

    /// How far `fps` is from the rates this type runs at (0 inside them).
    fn rate_distance(&self, fps: f64) -> f64 {
        let (hi, lo) = (self.fastest.fps(), self.slowest.fps());
        if fps > hi {
            fps - hi
        } else if fps < lo {
            lo - fps
        } else {
            0.0
        }
    }
}

/// Rows of one plane of a frame: how many, how many bytes of each are picture, and the plane's
/// pitch as a fraction of the frame's (I420's chroma pitch is half the luma's): `(rows, bytes, pitch / divisor)`.
fn planes(fourcc: u32, width: usize, height: usize) -> Vec<(usize, usize, usize)> {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    match fourcc {
        convert::YUYV => vec![(height, width * 2, 1)],
        convert::NV12 => vec![(height, width, 1), (ch, cw * 2, 1)],
        convert::YU12 => vec![(height, width, 1), (ch, cw, 2), (ch, cw, 2)],
        _ => Vec::new(),
    }
}

/// Bytes a buffer with rows `pitch` apart must hold for a `width`x`height` frame of `fourcc`.
pub(crate) fn pitched_len(fourcc: u32, width: usize, height: usize, pitch: usize) -> usize {
    planes(fourcc, width, height).iter().map(|&(rows, _, div)| rows * (pitch / div)).sum()
}

/// Whether `need` bytes starting `offset` bytes into a locked buffer of `len` bytes lie inside it.
pub(crate) fn fits(offset: usize, len: usize, need: usize) -> bool {
    offset.checked_add(need).is_some_and(|end| end <= len)
}

/// A frame whose rows are `pitch` bytes apart (what `IMF2DBuffer::Lock2D` reports) as the unpadded
/// frame `convert` reads at `Native::row_bytes`. `None` when `src` is shorter than the pitch
/// implies, the pitch can't hold a row, or `fourcc` has no rows.
pub(crate) fn unpad(src: &[u8], pitch: usize, fourcc: u32, width: usize, height: usize) -> Option<Vec<u8>> {
    let planes = planes(fourcc, width, height);
    if planes.is_empty() || src.len() < pitched_len(fourcc, width, height, pitch) {
        return None;
    }
    let mut out = Vec::with_capacity(planes.iter().map(|&(rows, bytes, _)| rows * bytes).sum());
    let mut at = 0;
    for (rows, bytes, div) in planes {
        let row = pitch / div;
        if row < bytes {
            return None;
        }
        for r in 0..rows {
            out.extend_from_slice(&src[at + r * row..at + r * row + bytes]);
        }
        at += rows * row;
    }
    Some(out)
}

/// The types as `stream` offers them: one mode each, with the rates it runs at.
pub(crate) fn offers(types: &[Native]) -> Vec<crate::stream::Offer> {
    types
        .iter()
        .map(|t| crate::stream::Offer {
            fourcc: t.fourcc,
            mode: crate::select::Mode { width: t.width, height: t.height, rank: 0, rates: vec![t.rates()] },
        })
        .collect()
}

/// The native type to select for a format `stream` chose: of those with its fourcc and size, the
/// one whose rates are nearest `want` (the first when no rate is asked for).
pub(crate) fn pick(types: &[Native], fourcc: u32, width: u32, height: u32, want: Option<Interval>) -> Option<usize> {
    let matching = types.iter().enumerate().filter(|(_, t)| (t.fourcc, t.width, t.height) == (fourcc, width, height));
    match want {
        None => matching.map(|(i, _)| i).next(),
        Some(w) => matching.min_by(|a, b| a.1.rate_distance(w.fps()).total_cmp(&b.1.rate_distance(w.fps()))).map(|(i, _)| i),
    }
}

/// The catalog's formats for a camera's types: one per size and pixel format, at the highest rate
/// any of its types states for it, largest first.
pub(crate) fn formats(types: &[Native]) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for t in types {
        let pixel_format = fourcc_text(t.fourcc);
        let fps = Some(t.fastest.fps()).filter(|f| *f > 0.0);
        match out.iter_mut().find(|f| (f.width, f.height, &f.pixel_format) == (t.width, t.height, &pixel_format)) {
            Some(f) => f.max_fps = f.max_fps.into_iter().chain(fps).max_by(f64::total_cmp),
            None => out.push(Format { width: t.width, height: t.height, pixel_format, max_fps: fps }),
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(u64::from(f.width) * u64::from(f.height)));
    out
}

/// How the device is attached, from the first segment of its symbolic link
/// (`\\?\usb#vid_…`): `usb`, `pci`, `root`…
pub(crate) fn transport(symbolic_link: &str) -> Option<String> {
    let rest = symbolic_link.strip_prefix(r"\\?\").or_else(|| symbolic_link.strip_prefix(r"\\.\"))?;
    let bus = rest.split('#').next().filter(|b| !b.is_empty() && rest.contains('#'))?;
    Some(bus.to_ascii_lowercase())
}

/// The quarter turns clockwise that make a movie upright, from its `MF_MT_VIDEO_ROTATION`: the
/// attribute is the rotation the content has been given counter-clockwise, in degrees.
pub(crate) fn turns_from_degrees(degrees: u32) -> u8 {
    ((degrees / 90) % 4) as u8
}

/// Whether `rows` rows of `row_len` bytes, the first at byte `first` of a locked buffer of `len`
/// bytes and each `pitch` bytes after the one before (a bottom-up buffer has a negative pitch),
/// all lie inside it.
pub(crate) fn rows_fit(first: isize, pitch: isize, rows: usize, row_len: usize, len: usize) -> bool {
    if rows == 0 {
        return true;
    }
    let (Ok(rows), Ok(row_len), Ok(len)) = (isize::try_from(rows), isize::try_from(row_len), isize::try_from(len)) else { return false };
    let Some(last) = pitch.checked_mul(rows - 1).and_then(|d| first.checked_add(d)) else { return false };
    let (low, high) = (first.min(last), first.max(last));
    low >= 0 && high.checked_add(row_len).is_some_and(|end| end <= len)
}

/// A decoded RGB32 frame (`B G R X`, top row first, tightly packed) as the camera sources carry
/// it: the unused byte made opaque, turned `turns` quarter turns clockwise. Returns the shown
/// width and height with the pixels.
pub(crate) fn finish_rgb32(mut rows: Vec<u8>, width: u32, height: u32, turns: u8) -> Option<(u32, u32, Vec<u8>)> {
    if rows.len() != width as usize * height as usize * 4 {
        return None;
    }
    rows.as_chunks_mut::<4>().0.iter_mut().for_each(|px| px[3] = 255);
    if turns.is_multiple_of(4) {
        return Some((width, height, rows));
    }
    crate::frame::turn(&rows, width as usize * 4, width, height, turns)
}

/// The time between a movie's frames from its `MF_MT_FRAME_RATE` (33 ms when it states none).
pub(crate) fn frame_interval(rate: Option<u64>) -> std::time::Duration {
    interval(rate.unwrap_or(0))
        .map_or(std::time::Duration::from_millis(33), |i| std::time::Duration::from_secs_f64(i.num as f64 / i.den as f64))
}

#[cfg(windows)]
pub(crate) use host::{authorization_status, cameras, open, open_video, watch};

#[cfg(windows)]
mod host {
    use std::ffi::c_void;
    use std::io;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Duration;

    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0,
        CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Media::MediaFoundation::{
        IMF2DBuffer2, IMFActivate, IMFAttributes, IMFMediaBuffer, IMFMediaSource, IMFMediaType, IMFSourceReader,
        MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
        MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_RATE_RANGE_MAX,
        MF_MT_FRAME_RATE_RANGE_MIN, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_ROTATION, MF_PD_DURATION,
        MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
        MF2DBuffer_LockFlags_Read, MFCreateAttributes, MFCreateDeviceSource, MFCreateMediaType, MFCreateSourceReaderFromMediaSource,
        MFCreateSourceReaderFromURL, MFEnumDeviceSources, MFMediaType_Video, MFSTARTUP_LITE, MFStartup, MFVideoFormat_RGB32,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    use windows::Win32::System::Variant::{VT_I8, VT_UI8};
    use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR};

    use super::{
        Native, finish_rgb32, fits, formats, frame_interval, offers, pick, pitched_len, rows_fit, transport, turns_from_degrees, unpack,
        unpad,
    };
    use crate::catalog::{HostCamera, classify_windows};
    use crate::error::{Error, Result};
    use crate::frame::{CameraFrame, FrameSpec, Tick};
    use crate::hotplug::Signals;
    use crate::select::Interval;
    use crate::source::Source;
    use crate::stream::{self, Cause, Dequeued, Device, Negotiated, Offer, Stream};
    use crate::tcc::Authorization;
    use crate::video::{Decode, Sample};

    /// `MF_SOURCE_READER_FIRST_VIDEO_STREAM`.
    const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
    /// `MF_SOURCE_READER_FLAG_ERROR`, `_ENDOFSTREAM`.
    const FLAG_ERROR: u32 = 0x1;
    const FLAG_END_OF_STREAM: u32 = 0x2;
    /// `KSCATEGORY_VIDEO_CAMERA` and `KSCATEGORY_CAPTURE`: the interface classes cameras (real
    /// and virtual) register under.
    const CAMERA_CLASSES: [GUID; 2] =
        [GUID::from_u128(0xE5323777_F976_4F5B_9B55_B94699C46E44), GUID::from_u128(0x65E8773D_8F56_11D0_A3B9_00A0C9223196)];

    /// A Media Foundation object moved to the capture thread.
    struct Com<T>(T);

    // SAFETY: the source reader, the media source and the media types are free-threaded Media
    // Foundation objects (they run in the MTA and may be called from any thread); each is used by
    // one thread at a time (the capture thread), except `Shutdown`, which Media Foundation allows
    // from any thread to end a blocked read. Nothing else is wrapped: a new type needs its own
    // line, and its own reading of the documentation.
    unsafe impl Send for Com<IMFSourceReader> {}
    // SAFETY: as for the source reader.
    unsafe impl Send for Com<IMFMediaSource> {}
    // SAFETY: as for the source reader.
    unsafe impl Send for Com<IMFMediaType> {}

    fn fail(what: &str, e: &windows::core::Error) -> Error {
        Error::Capture(format!("{what}: {e}"))
    }

    /// The `io::Error` `stream::classify` turns into the crate's errors.
    fn io_error(what: &str, e: &windows::core::Error) -> io::Error {
        let detail = format!("{what} failed: {e}");
        let code = e.code();
        if code == MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED {
            Cause::Gone(detail).error()
        } else if code == MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED || code == HRESULT::from_win32(32) {
            Cause::Busy(detail).error()
        } else if code == HRESULT::from_win32(5) {
            Cause::Denied(detail).error()
        } else {
            io::Error::other(detail)
        }
    }

    /// This thread's COM apartment, from `CoInitializeEx`: balanced by `CoUninitialize` when the
    /// thread ends, but only if this call initialized it (`S_OK` or `S_FALSE`; a thread already in
    /// another apartment, `RPC_E_CHANGED_MODE`, keeps it and owes nothing).
    struct Apartment(bool);

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: balances this thread's one successful `CoInitializeEx`; the thread's
                // Media Foundation objects are released before its thread-local storage is.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Joins the calling thread to the MTA (once per thread, left at the thread's end) and starts
    /// Media Foundation (once per process). Every thread that calls Media Foundation, including the
    /// capture thread (`Device::enter_thread`), calls this first.
    pub(super) fn start() -> Result<()> {
        thread_local! {
            static COM: Apartment = {
                // SAFETY: plain apartment initialization on this thread.
                Apartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
            };
        }
        COM.with(|_| ());
        static MF: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        // SAFETY: MFStartup has no preconditions; the lite startup skips the sockets and work
        // queue setup a capture doesn't use. It is never undone: the process uses Media Foundation
        // until it exits.
        MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|e| e.to_string()))
            .clone()
            .map_err(|e| Error::Unavailable(format!("Media Foundation didn't start: {e}")))
    }

    fn video_attributes() -> windows::core::Result<IMFAttributes> {
        let mut attrs = None;
        // SAFETY: `attrs` is a valid out slot; the GUIDs are the documented key and value.
        unsafe {
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
            attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
            Ok(attrs)
        }
    }

    /// A string attribute (`GetAllocatedString` allocates with `CoTaskMemAlloc`).
    fn string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
        let mut value = PWSTR::null();
        let mut len = 0u32;
        // SAFETY: both out parameters are valid; on success `value` is a NUL-terminated UTF-16
        // string of `len` characters that this function frees.
        unsafe {
            attrs.GetAllocatedString(key, &mut value, &mut len).ok()?;
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(value.0, len as usize));
            CoTaskMemFree(Some(value.0 as *const c_void));
            Some(text)
        }
    }

    /// The native media types of a camera's first video stream, through its source reader.
    fn native_types(reader: &IMFSourceReader) -> (Vec<Native>, Vec<IMFMediaType>) {
        let (mut infos, mut types) = (Vec::new(), Vec::new());
        for index in 0.. {
            // SAFETY: plain call; it fails with MF_E_NO_MORE_TYPES past the last type.
            let Ok(ty) = (unsafe { reader.GetNativeMediaType(FIRST_VIDEO, index) }) else { break };
            // SAFETY: attribute reads on a live media type.
            let attr = |key| unsafe { ty.GetUINT64(key) }.ok();
            // SAFETY: as above.
            let subtype = unsafe { ty.GetGUID(&MF_MT_SUBTYPE) }.map(|g| g.data1);
            let native = subtype.ok().and_then(|sub| {
                Native::new(
                    sub,
                    attr(&MF_MT_FRAME_SIZE)?,
                    attr(&MF_MT_FRAME_RATE),
                    attr(&MF_MT_FRAME_RATE_RANGE_MIN),
                    attr(&MF_MT_FRAME_RATE_RANGE_MAX),
                )
            });
            // Keep the lists parallel: a type this crate can't read stays as a placeholder nobody picks.
            infos.push(native.unwrap_or(Native {
                fourcc: 0,
                width: 0,
                height: 0,
                fastest: Interval { num: 1, den: 30 },
                slowest: Interval { num: 1, den: 30 },
            }));
            types.push(ty);
        }
        (infos, types)
    }

    /// Opens the device with this symbolic link without starting a stream.
    fn create_source(link: &str) -> windows::core::Result<IMFMediaSource> {
        let attrs = video_attributes()?;
        let wide: Vec<u16> = link.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        unsafe {
            attrs.SetString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, PCWSTR(wide.as_ptr()))?;
            MFCreateDeviceSource(&attrs)
        }
    }

    /// The formats a camera offers, read through a short-lived source reader; empty when it can't
    /// be opened (in use, or camera access is off): listing never needs the permission.
    fn formats_of(link: &str) -> Vec<crate::catalog::Format> {
        let Ok(source) = create_source(link) else { return Vec::new() };
        // SAFETY: a live source; `Shutdown` releases the device again.
        let types =
            unsafe { MFCreateSourceReaderFromMediaSource(&source, None::<&IMFAttributes>) }.map(|r| native_types(&r).0).unwrap_or_default();
        // SAFETY: as above.
        let _ = unsafe { source.Shutdown() };
        formats(&types.into_iter().filter(|t| t.width > 0).collect::<Vec<_>>())
    }

    /// The array `MFEnumDeviceSources` returns: its activation objects not yet taken are released
    /// and the array freed when this goes, so an early return leaks neither.
    struct Activates {
        ptr: *mut Option<IMFActivate>,
        count: u32,
    }

    impl Activates {
        fn take(&mut self, i: usize) -> Option<IMFActivate> {
            if self.ptr.is_null() || i >= self.count as usize {
                return None;
            }
            // SAFETY: `i < count`, inside the array; `take` leaves None where the object was.
            unsafe { (*self.ptr.add(i)).take() }
        }
    }

    impl Drop for Activates {
        fn drop(&mut self) {
            for i in 0..self.count as usize {
                drop(self.take(i));
            }
            if !self.ptr.is_null() {
                // SAFETY: the array came from MFEnumDeviceSources, which allocates it with CoTaskMemAlloc.
                unsafe { CoTaskMemFree(Some(self.ptr as *const c_void)) };
            }
        }
    }

    pub(crate) fn cameras() -> Result<Vec<HostCamera>> {
        start()?;
        let attrs = video_attributes().map_err(|e| fail("creating the device query", &e))?;
        let mut list = Activates { ptr: std::ptr::null_mut(), count: 0 };
        // SAFETY: valid out parameters; on success `list` holds `count` activation objects in a
        // CoTaskMemAlloc'd array, which `Activates` releases and frees on every path out.
        unsafe { MFEnumDeviceSources(&attrs, &mut list.ptr, &mut list.count) }.map_err(|e| fail("MFEnumDeviceSources", &e))?;
        let mut cameras = Vec::new();
        for i in 0..list.count as usize {
            let Some(activate) = list.take(i) else { continue };
            let attrs: IMFAttributes = windows::core::Interface::cast(&activate).map_err(|e| fail("IMFActivate", &e))?;
            let (Some(link), name) = (
                string(&attrs, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK),
                string(&attrs, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
            ) else {
                continue;
            };
            let name = name.unwrap_or_else(|| link.clone());
            let (kind, is_virtual) = classify_windows(&link, &name);
            cameras.push(HostCamera {
                formats: formats_of(&link),
                transport: transport(&link),
                id: link.clone(),
                name,
                kind,
                is_virtual,
                manufacturer: None,
                model: None,
                path: Some(link),
            });
        }
        Ok(cameras)
    }

    /// The reader on one camera: [`Device`] for `stream`'s capture loop.
    struct Reader {
        name: String,
        reader: Com<IMFSourceReader>,
        types: Vec<Com<IMFMediaType>>,
        infos: Vec<Native>,
        current: usize,
        /// The sample just read, until the loop takes it.
        frame: Vec<u8>,
        ready: bool,
    }

    impl Reader {
        fn select(&mut self, index: usize) -> io::Result<()> {
            // SAFETY: a live reader and one of its own native media types.
            unsafe { self.reader.0.SetCurrentMediaType(FIRST_VIDEO, None, &self.types[index].0) }
                .map_err(|e| io_error("SetCurrentMediaType", &e))?;
            self.current = index;
            Ok(())
        }
    }

    impl Device for Reader {
        fn enter_thread(&mut self) -> io::Result<()> {
            start().map_err(|e| io::Error::other(e.to_string()))
        }

        fn offers(&mut self, _want: FrameSpec) -> io::Result<Vec<Offer>> {
            Ok(offers(&self.infos.iter().copied().filter(|t| t.width > 0).collect::<Vec<_>>()))
        }

        fn set_format(&mut self, fourcc: u32, width: u32, height: u32) -> io::Result<Negotiated> {
            let index = pick(&self.infos, fourcc, width, height, None)
                .ok_or_else(|| io::Error::other(format!("{} offers no {width}x{height} type", self.name)))?;
            self.select(index)?;
            let t = self.infos[index];
            Ok(Negotiated { fourcc: t.fourcc, width: t.width, height: t.height, stride: t.row_bytes() })
        }

        fn set_interval(&mut self, interval: Interval) -> io::Result<()> {
            let now = self.infos[self.current];
            match pick(&self.infos, now.fourcc, now.width, now.height, Some(interval)) {
                Some(index) if index != self.current => self.select(index),
                _ => Ok(()),
            }
        }

        fn request_buffers(&mut self, count: u32) -> io::Result<u32> {
            // SAFETY: a live reader.
            unsafe { self.reader.0.SetStreamSelection(FIRST_VIDEO, true) }.map_err(|e| io_error("SetStreamSelection", &e))?;
            Ok(count)
        }

        fn map(&mut self, _index: u32) -> io::Result<()> {
            Ok(())
        }

        fn queue(&mut self, _index: u32) -> io::Result<()> {
            Ok(())
        }

        fn stream_on(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn stream_off(&mut self) -> io::Result<()> {
            Ok(())
        }

        /// One synchronous read: it returns with the next frame (a camera streams at its rate), or
        /// with an error once the source is shut down.
        fn wait(&mut self, _timeout: Duration) -> io::Result<bool> {
            let (mut flags, mut sample) = (0u32, None);
            // SAFETY: valid out parameters on a live reader.
            unsafe { self.reader.0.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample)) }
                .map_err(|e| io_error("ReadSample", &e))?;
            if flags & (FLAG_ERROR | FLAG_END_OF_STREAM) != 0 {
                return Err(Cause::Gone(format!("the source reader reported flags {flags:#x}")).error());
            }
            let Some(sample) = sample else { return Ok(false) };
            // SAFETY: a live sample; the contiguous buffer it returns is owned by this scope.
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| io_error("ConvertToContiguousBuffer", &e))?;
            let t = self.infos[self.current];
            self.frame.clear();
            if !read_2d(&buffer, &t, &mut self.frame) {
                read_flat(&buffer, &mut self.frame)?;
            }
            self.ready = !self.frame.is_empty();
            Ok(self.ready)
        }

        fn dequeue(&mut self) -> io::Result<Option<Dequeued>> {
            Ok(std::mem::take(&mut self.ready).then_some(Dequeued { index: 0, used: self.frame.len(), damaged: false }))
        }

        fn data(&self, _index: u32, len: usize) -> &[u8] {
            &self.frame[..len.min(self.frame.len())]
        }
    }

    /// Copies a frame out of `buffer` through `IMF2DBuffer2::Lock2DSize`, which states the pitch
    /// the rows are really `pitch` bytes apart at and the extent of the locked memory (padding
    /// included, unlike `GetContiguousLength`), and unpads it; `false` when the buffer has no such
    /// interface, the pitch is negative (bottom-up) or the memory is shorter than the pitch implies.
    fn read_2d(buffer: &IMFMediaBuffer, t: &Native, out: &mut Vec<u8>) -> bool {
        let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() else { return false };
        let (mut first, mut start, mut pitch, mut len) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>(), 0i32, 0u32);
        // SAFETY: valid out parameters on a live buffer; on success `first` is the first row and
        // `start..start + len` the locked memory.
        if unsafe { two_d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut first, &mut pitch, &mut start, &mut len) }.is_err() {
            return false;
        }
        let (w, h) = (t.width as usize, t.height as usize);
        let copied = usize::try_from(pitch).ok().filter(|_| !first.is_null() && !start.is_null()).and_then(|pitch| {
            let need = pitched_len(t.fourcc, w, h, pitch);
            let offset = (first as usize).checked_sub(start as usize)?;
            // SAFETY: the buffer stays locked until `Unlock2D` below, and `fits` has checked that
            // `need` bytes from `first` lie inside the `len` bytes locked from `start`.
            fits(offset, len as usize, need).then(|| unpad(unsafe { std::slice::from_raw_parts(first, need) }, pitch, t.fourcc, w, h))?
        });
        // SAFETY: balances the successful `Lock2DSize`.
        let _ = unsafe { two_d.Unlock2D() };
        copied.map(|frame| *out = frame).is_some()
    }

    /// Copies a frame out of `buffer` through `Lock`: the rows unpadded (`width` times the pixel
    /// size apart), which is all a buffer without a 2D interface holds, and a compressed frame.
    fn read_flat(buffer: &IMFMediaBuffer, out: &mut Vec<u8>) -> io::Result<()> {
        let (mut data, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        // SAFETY: `Lock` gives a pointer valid for `len` bytes until `Unlock`.
        unsafe {
            buffer.Lock(&mut data, None, Some(&mut len)).map_err(|e| io_error("Lock", &e))?;
            if !data.is_null() {
                out.extend_from_slice(std::slice::from_raw_parts(data, len as usize));
            }
            let _ = buffer.Unlock();
        }
        Ok(())
    }

    /// A camera capturing: `stream`'s loop over a [`Reader`].
    pub(crate) struct Webcam {
        stream: Option<Stream>,
        source: Com<IMFMediaSource>,
    }

    impl Source for Webcam {
        fn frame(&mut self, spec: FrameSpec, tick: Tick) -> Result<CameraFrame> {
            self.stream.as_mut().ok_or_else(|| Error::Capture("the camera was closed".into()))?.frame(spec, tick)
        }
    }

    impl Drop for Webcam {
        fn drop(&mut self) {
            // Shutting the source down first ends a read blocked on a stalled camera, so the
            // capture thread can stop and be joined.
            // SAFETY: Shutdown may be called from any thread on a live source.
            let _ = unsafe { self.source.0.Shutdown() };
            drop(self.stream.take());
        }
    }

    /// Opens `camera` and streams in the mode nearest `spec`.
    pub(crate) fn open(camera: &HostCamera, spec: FrameSpec) -> Result<Webcam> {
        start()?;
        let link = camera.path.as_deref().unwrap_or(&camera.id);
        let source =
            create_source(link).map_err(|e| stream::classify(&io_error("opening the camera", &e), "MFCreateDeviceSource", &camera.name))?;
        // SAFETY: a live source; the reader keeps its own reference.
        let reader = unsafe { MFCreateSourceReaderFromMediaSource(&source, None::<&IMFAttributes>) }.map_err(|e| {
            stream::classify(&io_error("creating the source reader", &e), "MFCreateSourceReaderFromMediaSource", &camera.name)
        })?;
        let (infos, types) = native_types(&reader);
        let device = Reader {
            name: camera.name.clone(),
            reader: Com(reader),
            types: types.into_iter().map(Com).collect(),
            infos,
            current: 0,
            frame: Vec::new(),
            ready: false,
        };
        let source = Com(source);
        match Stream::open(device, &camera.name, spec) {
            Ok(stream) => Ok(Webcam { stream: Some(stream), source }),
            Err(e) => {
                // SAFETY: as in `Drop`.
                let _ = unsafe { source.0.Shutdown() };
                Err(e)
            }
        }
    }

    const CONSENT: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam";
    const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\AppPrivacy";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn registry_string(root: HKEY, key: &str, value: &str) -> Option<String> {
        let (key, value) = (wide(key), wide(value));
        let mut buf = [0u16; 64];
        let mut bytes = std::mem::size_of_val(&buf) as u32;
        // SAFETY: NUL-terminated names; `buf` is valid for `bytes` bytes, which RegGetValueW updates.
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        (status == ERROR_SUCCESS).then(|| {
            let units = (bytes as usize / 2).min(buf.len());
            String::from_utf16_lossy(&buf[..units]).trim_end_matches('\0').to_owned()
        })
    }

    fn registry_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
        let (key, value) = (wide(key), wide(value));
        let mut out = 0u32;
        let mut bytes = 4u32;
        // SAFETY: NUL-terminated names; `out` is valid for the 4 bytes of `bytes`.
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut out).cast()),
                Some(&mut bytes),
            )
        };
        (status == ERROR_SUCCESS).then_some(out)
    }

    /// The camera privacy setting: the master switch and the one for desktop apps (`NonPackaged`),
    /// for this machine and this user, and the `LetAppsAccessCamera` policy.
    pub(crate) fn authorization_status() -> Authorization {
        let mut values = Vec::new();
        for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
            values.push(registry_string(root, CONSENT, "Value"));
            values.push(registry_string(root, &format!(r"{CONSENT}\NonPackaged"), "Value"));
        }
        let policy = registry_dword(HKEY_LOCAL_MACHINE, POLICY, "LetAppsAccessCamera");
        let refs: Vec<Option<&str>> = values.iter().map(Option::as_deref).collect();
        Authorization::from_windows_consent(&refs, policy)
    }

    /// Device interface notifications for the camera classes, one signal per arrival or removal.
    struct Notifications {
        handles: Vec<HCMNOTIFICATION>,
        events: Receiver<()>,
        /// The callbacks' context; freed after the handles are unregistered.
        sender: *mut Sender<()>,
    }

    // SAFETY: the handles are used only to unregister, in `Drop`; the sender pointer is read by
    // the callbacks (which only call `send`, safe from any thread) until then.
    unsafe impl Send for Notifications {}

    unsafe extern "system" fn on_change(
        _: HCMNOTIFICATION,
        context: *const c_void,
        _: CM_NOTIFY_ACTION,
        _: *const CM_NOTIFY_EVENT_DATA,
        _: u32,
    ) -> u32 {
        // SAFETY: `context` is the boxed sender `watch` registered, alive until the notification
        // is unregistered (which waits for running callbacks).
        let _ = unsafe { &*(context as *const Sender<()>) }.send(());
        0
    }

    pub(crate) fn watch() -> Result<Box<dyn Signals>> {
        let (tx, events) = mpsc::channel();
        let sender = Box::into_raw(Box::new(tx));
        let mut notifications = Notifications { handles: Vec::new(), events, sender };
        for class in CAMERA_CLASSES {
            let filter = CM_NOTIFY_FILTER {
                cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
                FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
                u: CM_NOTIFY_FILTER_0 { DeviceInterface: CM_NOTIFY_FILTER_0_0 { ClassGuid: class } },
                ..Default::default()
            };
            let mut handle = HCMNOTIFICATION::default();
            // SAFETY: `filter` is valid for the call; the context outlives the registration (see
            // `Drop`); `handle` is a valid out slot.
            let status = unsafe { CM_Register_Notification(&filter, Some(sender as *const c_void), Some(on_change), &mut handle) };
            if status != CR_SUCCESS {
                // `notifications` unregisters what was registered and frees the sender.
                return Err(Error::Unavailable(format!("CM_Register_Notification failed ({})", status.0)));
            }
            notifications.handles.push(handle);
        }
        Ok(Box::new(notifications))
    }

    impl Signals for Notifications {
        fn wait(&mut self, timeout: Duration) -> Result<bool> {
            match self.events.recv_timeout(timeout) {
                Ok(()) => Ok(true),
                Err(RecvTimeoutError::Timeout) => Ok(false),
                Err(RecvTimeoutError::Disconnected) => Err(Error::Unavailable("the camera notifications stopped".into())),
            }
        }
    }

    impl Drop for Notifications {
        fn drop(&mut self) {
            for handle in self.handles.drain(..) {
                // SAFETY: a handle `CM_Register_Notification` returned, unregistered once; this
                // waits for a running callback, so none uses the sender after it returns.
                let _ = unsafe { CM_Unregister_Notification(handle) };
            }
            // SAFETY: `sender` came from `Box::into_raw` in `watch` and no callback can run now.
            drop(unsafe { Box::from_raw(self.sender) });
        }
    }

    // ----- movies ----------------------------------------------------------------------------

    /// `MF_SOURCE_READER_ALL_STREAMS`, `MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED`.
    const ALL_STREAMS: u32 = 0xFFFF_FFFE;
    const FLAG_TYPE_CHANGED: u32 = 0x20;
    /// Reads in a row that give neither a frame nor the end before the file is called broken.
    const EMPTY_READS: usize = 1000;

    /// A decoded frame, kept as the reader's buffer until it is shown (`pixels`).
    pub(crate) struct Frame {
        buffer: Com<IMFMediaBuffer>,
        width: u32,
        height: u32,
        stride: i32,
        turns: u8,
    }

    // SAFETY: as for the source reader: a media buffer is free-threaded, and the capture thread
    // that owns the player is the only one that locks this one.
    unsafe impl Send for Com<IMFMediaBuffer> {}

    /// A movie's first video track through a source reader, converted to RGB32 by the reader's
    /// video processor (hardware transforms allowed), one reader for every pass of the file: a
    /// jump is `SetCurrentPosition`.
    pub(crate) struct VideoReader {
        name: String,
        reader: Com<IMFSourceReader>,
        interval: Duration,
        end: Option<Duration>,
        turns: u8,
        width: u32,
        height: u32,
        stride: i32,
    }

    fn reader_for(path: &Path) -> windows::core::Result<IMFSourceReader> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let with = |hardware: bool| -> windows::core::Result<IMFSourceReader> {
            let mut attrs = None;
            // SAFETY: `attrs` is a valid out slot; the keys are documented source reader
            // attributes set to 1; `wide` is NUL-terminated and outlives the call.
            unsafe {
                MFCreateAttributes(&mut attrs, 2)?;
                let attrs: IMFAttributes = attrs.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
                if hardware {
                    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
                }
                MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs)
            }
        };
        // A machine whose hardware decoder refuses the reader still plays in software.
        with(true).or_else(|_| with(false))
    }

    /// The geometry of the reader's current (RGB32) output type: size and row stride.
    fn output_geometry(reader: &IMFSourceReader) -> Option<(u32, u32, i32)> {
        // SAFETY: attribute reads on a live media type.
        unsafe {
            let ty = reader.GetCurrentMediaType(FIRST_VIDEO).ok()?;
            let (w, h) = unpack(ty.GetUINT64(&MF_MT_FRAME_SIZE).ok()?);
            let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).ok().filter(|s| *s != 0);
            Some((w, h, stride.unwrap_or_else(|| i32::try_from(w.saturating_mul(4)).unwrap_or(i32::MAX))))
        }
    }

    impl VideoReader {
        fn open(name: &str, path: &Path) -> Result<VideoReader> {
            start()?;
            std::fs::metadata(path).map_err(|e| Error::Io(format!("{name}: {e}")))?;
            let reader = reader_for(path).map_err(|e| {
                Error::Invalid(format!("{name}: Media Foundation can't read it as a movie ({e}); is it an MP4 or MOV file?"))
            })?;
            // SAFETY: plain calls on the live reader and the media types it returns.
            let (interval, turns, end) = unsafe {
                reader.SetStreamSelection(ALL_STREAMS, false).map_err(|e| fail(name, &e))?;
                reader
                    .SetStreamSelection(FIRST_VIDEO, true)
                    .map_err(|_| Error::Invalid(format!("{name} has no video track Media Foundation can read")))?;
                let native = reader
                    .GetNativeMediaType(FIRST_VIDEO, 0)
                    .map_err(|_| Error::Invalid(format!("{name} has no video track Media Foundation can read")))?;
                let (w, h) = native.GetUINT64(&MF_MT_FRAME_SIZE).map(unpack).unwrap_or((1, 1));
                crate::synth::check_size_of("video", w.max(1), h.max(1)).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
                let interval = frame_interval(native.GetUINT64(&MF_MT_FRAME_RATE).ok());
                let turns = turns_from_degrees(native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0));
                let wanted = MFCreateMediaType().map_err(|e| fail(name, &e))?;
                wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| fail(name, &e))?;
                wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| fail(name, &e))?;
                reader
                    .SetCurrentMediaType(FIRST_VIDEO, None, &wanted)
                    .map_err(|_| Error::Io(format!("{name}: its video track can't be decoded to RGB32")))?;
                let end = reader
                    .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                    .ok()
                    .filter(|v| v.Anonymous.Anonymous.vt == VT_UI8)
                    .map(|v| Duration::from_nanos(v.Anonymous.Anonymous.Anonymous.uhVal.saturating_mul(100)))
                    .filter(|d| !d.is_zero());
                (interval, turns, end)
            };
            let (width, height, stride) =
                output_geometry(&reader).ok_or_else(|| Error::Io(format!("{name}: its decoded size is unknown")))?;
            Ok(VideoReader { name: name.to_string(), reader: Com(reader), interval, end, turns, width, height, stride })
        }
    }

    impl Decode for VideoReader {
        type Data = Frame;

        fn next(&mut self) -> Result<Option<Sample<Frame>>> {
            start()?;
            for _ in 0..EMPTY_READS {
                let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                // SAFETY: valid out parameters on a live reader.
                unsafe { self.reader.0.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }
                    .map_err(|e| fail(&self.name, &e))?;
                if flags & FLAG_ERROR != 0 {
                    return Err(Error::Capture(format!("{}: the source reader reported an error", self.name)));
                }
                if flags & FLAG_TYPE_CHANGED != 0
                    && let Some((w, h, stride)) = output_geometry(&self.reader.0)
                {
                    (self.width, self.height, self.stride) = (w, h, stride);
                }
                let Some(sample) = sample else {
                    if flags & FLAG_END_OF_STREAM != 0 {
                        return Ok(None);
                    }
                    continue;
                };
                // SAFETY: a live sample; the contiguous buffer it returns is owned by the frame.
                let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| fail(&self.name, &e))?;
                let pts = Duration::from_nanos(u64::try_from(time).unwrap_or(0).saturating_mul(100));
                let (shown_w, shown_h) = if self.turns % 2 == 1 { (self.height, self.width) } else { (self.width, self.height) };
                let data = Frame { buffer: Com(buffer), width: self.width, height: self.height, stride: self.stride, turns: self.turns };
                return Ok(Some(Sample { pts, width: shown_w, height: shown_h, data }));
            }
            Err(Error::Capture(format!("{}: the source reader gave no frames", self.name)))
        }

        fn pixels(&mut self, sample: &Sample<Frame>) -> Result<Vec<u8>> {
            let f = &sample.data;
            let rows = read_rows(&f.buffer.0, f.width, f.height, f.stride)
                .ok_or_else(|| Error::Capture(format!("{}: a decoded frame's pixels can't be read", self.name)))?;
            finish_rgb32(rows, f.width, f.height, f.turns)
                .map(|(_, _, bgra)| bgra)
                .ok_or_else(|| Error::Capture(format!("{}: a decoded frame has the wrong size", self.name)))
        }

        fn seek(&mut self, to: Duration) -> Result<()> {
            start()?;
            let mut position = PROPVARIANT::default();
            // SAFETY: a 64-bit integer variant (`VT_I8`, in 100 ns units) owns nothing, so it
            // needs no clearing; the reader reads it during the call only.
            unsafe {
                (*position.Anonymous.Anonymous).vt = VT_I8;
                (*position.Anonymous.Anonymous).Anonymous.hVal = i64::try_from(to.as_nanos() / 100).unwrap_or(i64::MAX);
                self.reader.0.SetCurrentPosition(&GUID::zeroed(), &position)
            }
            .map_err(|e| fail(&self.name, &e))
        }

        fn interval(&self) -> Duration {
            self.interval
        }

        fn end(&self) -> Option<Duration> {
            self.end
        }
    }

    /// The frame's rows out of `buffer`, tightly packed and top row first: through
    /// `IMF2DBuffer2::Lock2DSize` (which states the pitch, negative for a bottom-up buffer) or
    /// else a flat `Lock` with the type's stride.
    fn read_rows(buffer: &IMFMediaBuffer, width: u32, height: u32, stride: i32) -> Option<Vec<u8>> {
        let (w, h) = (width as usize, height as usize);
        let mut out = Vec::with_capacity(w * h * 4);
        if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
            let (mut first, mut start, mut pitch, mut len) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>(), 0i32, 0u32);
            // SAFETY: valid out parameters on a live buffer; on success `first` is the top row and
            // `start..start + len` the locked memory.
            if unsafe { two_d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut first, &mut pitch, &mut start, &mut len) }.is_ok() {
                // SAFETY: locked until the `Unlock2D` below; `copy_rows` checks the extent.
                let ok = unsafe { copy_rows(first, start, len as usize, pitch as isize, w, h, &mut out) };
                // SAFETY: balances the successful `Lock2DSize`.
                let _ = unsafe { two_d.Unlock2D() };
                return ok.then_some(out);
            }
        }
        let (mut data, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        // SAFETY: `Lock` gives a pointer valid for `len` bytes until `Unlock`.
        if unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.is_err() {
            return None;
        }
        let pitch = stride as isize;
        let top = if pitch < 0 { (h.saturating_sub(1) as isize * -pitch) as usize } else { 0 };
        // SAFETY: `top` is checked against `len` by `copy_rows` before anything is read; the
        // buffer stays locked until the `Unlock` below.
        let ok = !data.is_null() && unsafe { copy_rows(data.wrapping_add(top), data, len as usize, pitch, w, h, &mut out) };
        // SAFETY: balances the successful `Lock`.
        let _ = unsafe { buffer.Unlock() };
        ok.then_some(out)
    }

    /// Appends `h` rows of `w` BGRA pixels, the first at `first`, `pitch` bytes apart, to `out`.
    ///
    /// # Safety
    /// `start..start + len` must be readable memory, and `first` a pointer into or at it.
    unsafe fn copy_rows(first: *const u8, start: *const u8, len: usize, pitch: isize, w: usize, h: usize, out: &mut Vec<u8>) -> bool {
        if first.is_null() || start.is_null() {
            return false;
        }
        let offset = (first as isize).wrapping_sub(start as isize);
        if !rows_fit(offset, pitch, h, w * 4, len) {
            return false;
        }
        for y in 0..h {
            // SAFETY: `rows_fit` checked that row `y`'s `w * 4` bytes lie inside the locked memory.
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(first.offset(y as isize * pitch), w * 4) });
        }
        true
    }

    /// Opens `video:<path>`: the file's first video track, converted to RGB32 and looped at its
    /// own rate.
    pub(crate) fn open_video(path: &Path) -> Result<Box<dyn Source>> {
        let name = format!("video:{}", path.display());
        let reader = VideoReader::open(&name, path)?;
        Ok(Box::new(crate::video::Player::new(name, reader)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NV12: u32 = u32::from_le_bytes(*b"NV12");
    const YUY2: u32 = u32::from_le_bytes(*b"YUY2");
    const MJPG: u32 = u32::from_le_bytes(*b"MJPG");

    fn size(w: u32, h: u32) -> u64 {
        u64::from(w) << 32 | u64::from(h)
    }

    fn rate(n: u32, d: u32) -> Option<u64> {
        Some(u64::from(n) << 32 | u64::from(d))
    }

    fn native(subtype: u32, w: u32, h: u32, fps: u32) -> Native {
        Native::new(subtype, size(w, h), rate(fps, 1), None, None).unwrap_or_else(|| panic!("no type"))
    }

    #[test]
    fn media_foundation_subtypes_map_to_the_crates_fourccs() {
        assert_eq!(normalize_subtype(NV12), convert::NV12);
        assert_eq!(normalize_subtype(YUY2), convert::YUYV);
        assert_eq!(normalize_subtype(u32::from_le_bytes(*b"I420")), convert::YU12);
        assert_eq!(normalize_subtype(u32::from_le_bytes(*b"IYUV")), convert::YU12);
        assert_eq!(normalize_subtype(MJPG), convert::MJPG);
        assert_eq!(normalize_subtype(22), 22, "RGB32's D3DFMT code stays as it is, and unconvertible");
    }

    #[test]
    fn packed_attributes_split_high_word_first() {
        assert_eq!(unpack(size(1920, 1080)), (1920, 1080));
        assert_eq!(unpack(rate(30000, 1001).unwrap_or(0)), (30000, 1001));
    }

    #[test]
    fn a_type_states_its_size_and_rates() {
        let t = Native::new(NV12, size(1280, 720), rate(30, 1), rate(5, 1), rate(60, 1)).unwrap_or_else(|| panic!("no type"));
        assert_eq!((t.fourcc, t.width, t.height), (convert::NV12, 1280, 720));
        assert_eq!((t.fastest.fps(), t.slowest.fps()), (60.0, 5.0));
        let fixed = native(YUY2, 640, 480, 30);
        assert_eq!((fixed.fastest, fixed.slowest), (Interval { num: 1, den: 30 }, Interval { num: 1, den: 30 }));
        let ntsc = Native::new(NV12, size(640, 480), rate(30000, 1001), None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(ntsc.fastest, Interval { num: 1001, den: 30000 });
        assert!(Native::new(NV12, size(0, 480), None, None, None).is_none(), "no size, no type");
        let unrated = Native::new(NV12, size(640, 480), None, None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(unrated.fastest.fps(), 30.0, "a type with no rate ranks as 30 fps");
    }

    #[test]
    fn rows_are_unpadded_whatever_the_cameras_pitch() {
        assert_eq!(native(NV12, 640, 480, 30).row_bytes(), 640);
        assert_eq!(native(YUY2, 640, 480, 30).row_bytes(), 1280, "YUY2 rows are two bytes a pixel");
        assert_eq!(native(MJPG, 640, 480, 30).row_bytes(), 0, "Motion JPEG has no rows");
    }

    #[test]
    fn the_type_nearest_the_asked_rate_is_picked_among_those_of_a_size() {
        let types = [native(NV12, 640, 480, 30), native(NV12, 1280, 720, 10), native(NV12, 1280, 720, 30), native(YUY2, 1280, 720, 60)];
        let at = |fps| Some(Interval { num: 1, den: fps });
        assert_eq!(pick(&types, convert::NV12, 1280, 720, None), Some(1));
        assert_eq!(pick(&types, convert::NV12, 1280, 720, at(30)), Some(2));
        assert_eq!(pick(&types, convert::NV12, 1280, 720, at(15)), Some(1), "10 fps is 5 away, 30 fps 15");
        assert_eq!(pick(&types, convert::YUYV, 1280, 720, at(30)), Some(3));
        assert_eq!(pick(&types, convert::MJPG, 1280, 720, None), None);
        let ranged = [
            Native::new(NV12, size(640, 480), None, rate(5, 1), rate(60, 1)).unwrap_or_else(|| panic!("no type")),
            native(NV12, 640, 480, 30),
        ];
        assert_eq!(pick(&ranged, convert::NV12, 640, 480, at(24)), Some(0), "inside the range is distance 0; the first of equals");
    }

    #[test]
    fn offers_and_formats_list_each_size_once_at_its_best_rate() {
        let types = [native(NV12, 640, 480, 15), native(NV12, 640, 480, 30), native(YUY2, 1280, 720, 10), native(MJPG, 1280, 720, 30)];
        let formats = formats(&types);
        let listed: Vec<_> = formats.iter().map(|f| (f.width, f.pixel_format.as_str(), f.max_fps)).collect();
        assert_eq!(listed, [(1280, "YUYV", Some(10.0)), (1280, "MJPG", Some(30.0)), (640, "NV12", Some(30.0))]);
        let offered = offers(&types);
        assert_eq!(offered.len(), 4);
        assert_eq!((offered[2].fourcc, offered[2].mode.width, offered[2].mode.rates.len()), (convert::YUYV, 1280, 1));
    }

    #[test]
    fn the_bus_comes_from_the_symbolic_link() {
        assert_eq!(transport(r"\\?\usb#vid_046d&pid_085c#6&1a2b#{e5323777}\global").as_deref(), Some("usb"));
        assert_eq!(transport(r"\\?\ROOT#IMAGE#0000#{x}").as_deref(), Some("root"));
        assert_eq!(transport("Integrated Camera"), None);
        assert_eq!(transport(r"\\?\nohash"), None);
    }

    /// A padded 2D buffer (rows 8 bytes apart for a 4-pixel-wide picture) comes out unpadded, and
    /// converts through the shared code.
    #[test]
    fn a_padded_nv12_buffer_is_unpadded_and_converts() {
        let t = native(NV12, 4, 2, 30);
        let pitch = 8;
        assert_eq!(pitched_len(convert::NV12, 4, 2, pitch), pitch * 3);
        let mut data = vec![0xEEu8; pitch * 3];
        for row in 0..2 {
            data[row * pitch..row * pitch + 4].fill(126);
        }
        data[2 * pitch..2 * pitch + 4].fill(128);
        let tight = unpad(&data, pitch, convert::NV12, 4, 2).unwrap_or_else(|| panic!("unpad"));
        assert_eq!(tight, [126, 126, 126, 126, 126, 126, 126, 126, 128, 128, 128, 128]);
        let (w, h, px) =
            convert::to_pixels(convert::Pixel::Nv12, t.width, t.height, t.row_bytes() as usize, &tight).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((w, h), (4, 2));
        let crate::frame::Pixels::Yuv(yuv) = px else { panic!("NV12 stays planar") };
        let bgra = yuv.bgra();
        assert_eq!(bgra.len(), 4 * 2 * 4);
        assert!(bgra.chunks(4).all(|p| p[3] == 255 && p[0].abs_diff(p[2]) < 4), "gray, opaque");
    }

    /// The locked extent counts the padding the picture's own bytes don't: a padded NV12 buffer
    /// (1080 rows in 1088, pitch 1984 for 1920 wide) fits its pitch-based need, and shorter doesn't.
    #[test]
    fn the_locked_extent_is_checked_at_the_pitch_not_the_pictures_size() {
        let need = pitched_len(convert::NV12, 1920, 1080, 1984);
        assert_eq!(need, 1984 * (1080 + 540));
        assert!(fits(0, need, need));
        assert!(fits(64, need + 64, need), "the first row may sit past the start of the memory");
        assert!(!fits(0, need - 1, need));
        assert!(!fits(64, need, need), "an offset counts against the length");
        assert!(!fits(usize::MAX, usize::MAX, 2), "no overflow");
        assert!(1920 * (1080 + 540) < need, "the picture's own bytes are fewer than the padded need");
    }

    #[test]
    fn other_layouts_unpad_plane_by_plane() {
        // YUY2: 2 pixels wide, 2 rows, rows 6 bytes apart (4 of picture).
        let yuy2 = [1, 2, 3, 4, 9, 9, 5, 6, 7, 8, 9, 9];
        assert_eq!(unpad(&yuy2, 6, convert::YUYV, 2, 2), Some(vec![1, 2, 3, 4, 5, 6, 7, 8]));
        // I420: 4x2, luma pitch 6, chroma pitch 3 (half), one chroma row per plane.
        let i420 = [1, 1, 1, 1, 0, 0, 2, 2, 2, 2, 0, 0, 3, 3, 0, 4, 4, 0];
        assert_eq!(unpad(&i420, 6, convert::YU12, 4, 2), Some(vec![1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 4, 4]));
        assert_eq!(unpad(&yuy2[..8], 6, convert::YUYV, 2, 2), None, "short buffer");
        assert_eq!(unpad(&yuy2, 3, convert::YUYV, 2, 2), None, "a pitch that can't hold a row");
        assert_eq!(unpad(&yuy2, 6, convert::MJPG, 2, 2), None, "compressed frames have no rows");
    }

    #[test]
    fn a_movies_rotation_attribute_is_counter_clockwise_content_turned_back_clockwise() {
        assert_eq!([0, 90, 180, 270, 360].map(turns_from_degrees), [0, 1, 2, 3, 0]);
    }

    #[test]
    fn rows_fit_checks_both_ends_of_a_top_down_or_bottom_up_buffer() {
        // 3 rows of 8 bytes at pitch 8 in 24 bytes, and one byte short.
        assert!(rows_fit(0, 8, 3, 8, 24));
        assert!(!rows_fit(0, 8, 3, 8, 23));
        // Bottom-up: the first row is the last in memory and the pitch is negative.
        assert!(rows_fit(16, -8, 3, 8, 24));
        assert!(!rows_fit(16, -8, 4, 8, 24), "a fourth row would start before the buffer");
        assert!(!rows_fit(-1, 8, 1, 8, 24));
        assert!(rows_fit(0, 8, 0, 8, 0), "no rows need no memory");
        assert!(!rows_fit(isize::MAX, isize::MAX, 3, 8, 24), "overflow is a refusal");
    }

    #[test]
    fn rgb32_frames_become_opaque_and_upright() {
        // 2x1: red and blue, the unused byte zero as the decoder leaves it.
        let rows = vec![0, 0, 255, 0, 255, 0, 0, 0];
        assert_eq!(finish_rgb32(rows.clone(), 2, 1, 0), Some((2, 1, vec![0, 0, 255, 255, 255, 0, 0, 255])));
        // A quarter turn clockwise stands it on end: the left pixel is the top one.
        assert_eq!(finish_rgb32(rows.clone(), 2, 1, 1), Some((1, 2, vec![0, 0, 255, 255, 255, 0, 0, 255])));
        assert_eq!(finish_rgb32(rows, 3, 1, 0), None, "rows that don't match the size");
    }

    #[test]
    fn a_movies_frame_interval_comes_from_its_rate() {
        assert_eq!(frame_interval(rate(30, 1)), std::time::Duration::from_secs_f64(1.0 / 30.0));
        assert_eq!(frame_interval(None), std::time::Duration::from_millis(33));
        assert_eq!(frame_interval(rate(0, 0)), std::time::Duration::from_millis(33));
    }
}
