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
    /// `MF_MT_DEFAULT_STRIDE` when the type states a positive one: bytes per row of the Y plane.
    pub stride: Option<u32>,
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
    /// A type from its attributes: the subtype's first field, `MF_MT_FRAME_SIZE`, the stride
    /// (`MF_MT_DEFAULT_STRIDE`, an `i32` stored as a `u32`: negative means bottom-up and is
    /// ignored), and the packed rates (`MF_MT_FRAME_RATE`, and its `_RANGE_MIN` and `_RANGE_MAX`
    /// when the camera states a range). `None` without a size.
    pub(crate) fn new(
        subtype: u32,
        size: u64,
        stride: Option<u32>,
        rate: Option<u64>,
        min: Option<u64>,
        max: Option<u64>,
    ) -> Option<Native> {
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
            stride: stride.filter(|&s| (s as i32) > 0),
            fastest: fastest.or(slowest).unwrap_or(stand_in),
            slowest: slowest.or(fastest).unwrap_or(stand_in),
        })
    }

    /// Bytes per row of the Y plane (or of the packed rows) of a frame of this type: the stride it
    /// states if that holds a row, else the tightest row. 0 for Motion JPEG, which has none.
    pub(crate) fn row_bytes(&self) -> u32 {
        let tight = match self.fourcc {
            convert::YUYV => self.width * 2,
            convert::NV12 | convert::YU12 => self.width,
            _ => return 0,
        };
        self.stride.filter(|&s| s >= tight).unwrap_or(tight)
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

#[cfg(windows)]
pub(crate) use host::{authorization_status, cameras, open, watch};

#[cfg(windows)]
mod host {
    use std::ffi::c_void;
    use std::io;
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Duration;

    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0,
        CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
        MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_RATE_RANGE_MAX,
        MF_MT_FRAME_RATE_RANGE_MIN, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE, MF_VERSION, MFCreateAttributes, MFCreateDeviceSource,
        MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFSTARTUP_LITE, MFStartup,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};

    use super::{Native, formats, offers, pick, transport};
    use crate::catalog::{HostCamera, classify_windows};
    use crate::error::{Error, Result};
    use crate::frame::{CameraFrame, FrameSpec, Tick};
    use crate::hotplug::Signals;
    use crate::select::Interval;
    use crate::source::Source;
    use crate::stream::{self, Cause, Dequeued, Device, Negotiated, Offer, Stream};
    use crate::tcc::Authorization;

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

    // SAFETY: the objects wrapped here (source reader, media source, media types) are free-threaded
    // MTA objects; each is used by one thread at a time (the capture thread), except `Shutdown`,
    // which Media Foundation allows from any thread to end a blocked read.
    unsafe impl<T> Send for Com<T> {}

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

    /// Joins this thread to the MTA (once per thread; a thread already in another apartment keeps
    /// it, which Media Foundation tolerates) and starts Media Foundation (once per process).
    fn start() -> Result<()> {
        thread_local! {
            static COM: () = {
                // SAFETY: plain apartment initialization on this thread; the result (S_FALSE or
                // RPC_E_CHANGED_MODE when already initialized) needs no action.
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            };
        }
        COM.with(|()| ());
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
            // SAFETY: as above.
            let stride = unsafe { ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok();
            let native = subtype.ok().and_then(|sub| {
                Native::new(
                    sub,
                    attr(&MF_MT_FRAME_SIZE)?,
                    stride,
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
                stride: None,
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

    pub(crate) fn cameras() -> Result<Vec<HostCamera>> {
        start()?;
        let attrs = video_attributes().map_err(|e| fail("creating the device query", &e))?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: valid out parameters; on success `list` holds `count` activation objects in a
        // CoTaskMemAlloc'd array, which is freed below once each element is taken out.
        unsafe { MFEnumDeviceSources(&attrs, &mut list, &mut count) }.map_err(|e| fail("MFEnumDeviceSources", &e))?;
        let mut cameras = Vec::new();
        for i in 0..count as usize {
            // SAFETY: `i < count`, inside the array; `take` leaves None for the array's free.
            let Some(activate) = (unsafe { (*list.add(i)).take() }) else { continue };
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
        if !list.is_null() {
            // SAFETY: the array came from MFEnumDeviceSources, which allocates it with CoTaskMemAlloc.
            unsafe { CoTaskMemFree(Some(list as *const c_void)) };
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
            // SAFETY: the buffer is locked for the copy and unlocked after it; `Lock` gives a
            // pointer valid for `len` bytes until `Unlock`.
            unsafe {
                let buffer = sample.ConvertToContiguousBuffer().map_err(|e| io_error("ConvertToContiguousBuffer", &e))?;
                let (mut data, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
                buffer.Lock(&mut data, None, Some(&mut len)).map_err(|e| io_error("Lock", &e))?;
                self.frame.clear();
                if !data.is_null() {
                    self.frame.extend_from_slice(std::slice::from_raw_parts(data, len as usize));
                }
                let _ = buffer.Unlock();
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
        Native::new(subtype, size(w, h), None, rate(fps, 1), None, None).unwrap_or_else(|| panic!("no type"))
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
    fn a_type_states_its_size_stride_and_rates() {
        let t = Native::new(NV12, size(1280, 720), Some(1280), rate(30, 1), rate(5, 1), rate(60, 1)).unwrap_or_else(|| panic!("no type"));
        assert_eq!((t.fourcc, t.width, t.height, t.stride), (convert::NV12, 1280, 720, Some(1280)));
        assert_eq!((t.fastest.fps(), t.slowest.fps()), (60.0, 5.0));
        let fixed = native(YUY2, 640, 480, 30);
        assert_eq!((fixed.fastest, fixed.slowest), (Interval { num: 1, den: 30 }, Interval { num: 1, den: 30 }));
        let ntsc = Native::new(NV12, size(640, 480), None, rate(30000, 1001), None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(ntsc.fastest, Interval { num: 1001, den: 30000 });
        assert!(Native::new(NV12, size(0, 480), None, None, None, None).is_none(), "no size, no type");
        let unrated = Native::new(NV12, size(640, 480), None, None, None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(unrated.fastest.fps(), 30.0, "a type with no rate ranks as 30 fps");
    }

    #[test]
    fn a_negative_stride_is_ignored_and_a_short_one_is_widened() {
        let neg = Native::new(NV12, size(640, 480), Some((-640i32) as u32), rate(30, 1), None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!((neg.stride, neg.row_bytes()), (None, 640));
        let padded = Native::new(NV12, size(640, 480), Some(704), rate(30, 1), None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(padded.row_bytes(), 704);
        let short = Native::new(YUY2, size(640, 480), Some(640), rate(30, 1), None, None).unwrap_or_else(|| panic!("no type"));
        assert_eq!(short.row_bytes(), 1280, "YUY2 rows are two bytes a pixel");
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
            Native::new(NV12, size(640, 480), None, None, rate(5, 1), rate(60, 1)).unwrap_or_else(|| panic!("no type")),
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

    /// A planar frame from a Media Foundation NV12 type converts through the shared code at the
    /// stride the type states.
    #[test]
    fn a_frame_in_a_types_layout_converts() {
        let t = Native::new(NV12, size(4, 2), Some(8), rate(30, 1), None, None).unwrap_or_else(|| panic!("no type"));
        let stride = t.row_bytes() as usize;
        assert_eq!(stride, 8);
        // Two rows of Y, one row of U,V pairs, each row padded to the stride; gray at 4:2:0.
        let mut data = vec![0u8; stride * 3];
        for row in 0..2 {
            data[row * stride..row * stride + 4].fill(126);
        }
        data[2 * stride..2 * stride + 4].fill(128);
        let (w, h, px) = convert::to_pixels(convert::Pixel::Nv12, t.width, t.height, stride, &data).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((w, h), (4, 2));
        let crate::frame::Pixels::Yuv(yuv) = px else { panic!("NV12 stays planar") };
        let bgra = yuv.bgra();
        assert_eq!(bgra.len(), 4 * 2 * 4);
        assert!(bgra.chunks(4).all(|p| p[3] == 255 && p[0].abs_diff(p[2]) < 4), "gray, opaque");
    }
}
