//! A guest's GLES connection over the goldfish `opengles` pipe (images of API 29 to 32), on hosts other than macOS:
//! the fork's `stream_renderer_gl_channel_*` functions (#6013), over the same render channel `channel.rs` builds by
//! hand on macOS. A renderer without them has no such connections, and says which name it lacks.
use std::ffi::{c_int, c_void};
use std::time::Duration;

use super::{ChannelRead, ChannelWrite, Error, Renderer, Result};

/// What one read takes at most; a longer reply comes in several.
const READ: usize = 16 * 1024;

/// `EAGAIN`, what a write to a full queue returns negated: 11 on Linux and in Windows's C runtime, where this crate has no `libc`.
const EAGAIN: c_int = 11;

type Create = unsafe extern "C" fn() -> *mut c_void;
type Call = unsafe extern "C" fn(*mut c_void);
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> c_int;
type Read = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, u64) -> i64;
type Process = unsafe extern "C" fn(u64, c_int) -> c_int;

#[derive(Clone, Copy)]
struct ChannelApi {
    create: Create,
    destroy: Call,
    stop: Call,
    wait_writable: Call,
    write: Write,
    read: Read,
}

/// One guest GLES connection and its render thread on the host. Calls may come from any thread, but only one
/// thread may [`RenderChannel::read`]. Dropping it stops the connection; the render thread ends by itself.
pub struct RenderChannel {
    obj: *mut c_void,
    api: ChannelApi,
    /// One reader at a time, which the renderer's reply buffer asks for.
    reading: std::sync::Mutex<()>,
}

// SAFETY: the renderer's channel takes its own lock in every call; its reply buffer is only touched under `reading`.
unsafe impl Send for RenderChannel {}
// SAFETY: as above.
unsafe impl Sync for RenderChannel {}

impl RenderChannel {
    /// Sends guest bytes to the render thread if its queue has room. Never waits.
    pub fn try_write(&self, data: &[u8]) -> ChannelWrite {
        // SAFETY: a live channel, and `data` is readable for its length; the renderer copies it.
        match unsafe { (self.api.write)(self.obj, data.as_ptr().cast(), data.len()) } {
            0 => ChannelWrite::Done,
            e if e == -EAGAIN => ChannelWrite::Full,
            _ => ChannelWrite::Stopped,
        }
    }

    /// Waits until the queue has room or the channel stops.
    pub fn wait_writable(&self) {
        // SAFETY: a live channel; returns when there's room or the channel stops.
        unsafe { (self.api.wait_writable)(self.obj) }
    }

    /// Appends what the render thread sent the guest next to `out`, waiting up to `timeout`.
    pub fn read(&self, timeout: Duration, out: &mut Vec<u8>) -> ChannelRead {
        let _one = self.reading.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut buf = [0u8; READ];
        let wait = u64::try_from(timeout.as_micros()).unwrap_or(u64::MAX);
        // SAFETY: a live channel read by this thread alone (`reading`), and `buf` is writable for its length.
        let n = unsafe { (self.api.read)(self.obj, buf.as_mut_ptr().cast(), buf.len(), wait) };
        match usize::try_from(n) {
            Ok(0) => ChannelRead::Timeout,
            Ok(n) => {
                let got = buf.get(..n).unwrap_or(&buf);
                out.extend_from_slice(got);
                ChannelRead::Data(got.len())
            }
            Err(_) => ChannelRead::Closed,
        }
    }

    /// Stops the connection: later writes fail, a blocked reader returns, and the render thread exits.
    pub fn stop(&self) {
        // SAFETY: a live channel.
        unsafe { (self.api.stop)(self.obj) }
    }
}

impl Drop for RenderChannel {
    fn drop(&mut self) {
        // SAFETY: made by `create`, and nothing uses it after this. The renderer keeps what its render thread needs.
        unsafe { (self.api.destroy)(self.obj) }
    }
}

impl Renderer {
    /// Whether this renderer serves the `opengles` pipe: `Err` names the function it lacks.
    pub fn serves_gl_pipes(&self) -> Result<()> {
        self.channel_api().and_then(|_| self.process_api()).map(|_| ())
    }

    fn channel_api(&self) -> Result<ChannelApi> {
        let h = self.handle;
        Ok(ChannelApi {
            create: sym!(h, "stream_renderer_gl_channel_create"),
            destroy: sym!(h, "stream_renderer_gl_channel_destroy"),
            stop: sym!(h, "stream_renderer_gl_channel_stop"),
            wait_writable: sym!(h, "stream_renderer_gl_channel_wait_writable"),
            write: sym!(h, "stream_renderer_gl_channel_write"),
            read: sym!(h, "stream_renderer_gl_channel_read"),
        })
    }

    fn process_api(&self) -> Result<Process> {
        let h = self.handle;
        Ok(sym!(h, "stream_renderer_gl_process"))
    }

    /// A new GLES connection with its own render thread. Needs an initialized renderer.
    pub fn open_channel(&self) -> Result<RenderChannel> {
        let api = self.channel_api()?;
        // SAFETY: no arguments; null when the renderer isn't initialized or is stopping.
        let obj = unsafe { (api.create)() };
        if obj.is_null() {
            return Err(Error::Call("stream_renderer_gl_channel_create", 0));
        }
        Ok(RenderChannel { obj, api, reading: std::sync::Mutex::new(()) })
    }

    fn process(&self, puid: u64, alive: bool) -> Result<()> {
        let call = self.process_api()?;
        // SAFETY: plain values; it answers an error when the renderer isn't initialized.
        match unsafe { call(puid, c_int::from(alive)) } {
            0 => Ok(()),
            e => Err(Error::Call("stream_renderer_gl_process", e)),
        }
    }

    /// A guest process opened its `GLProcessPipe` and got `puid`.
    pub fn graphics_process_created(&self, puid: u64) -> Result<()> {
        self.process(puid, true)
    }

    /// The guest process `puid` is gone: frees the GL objects it left. May take a while.
    pub fn graphics_process_dead(&self, puid: u64) -> Result<()> {
        self.process(puid, false)
    }
}
