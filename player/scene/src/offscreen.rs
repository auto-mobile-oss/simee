//! The 3D scene drawn into a target the app owns (#3887, slice 1 of #2158): a device in a pose, at
//! any size, its screen showing a picture it is given (or dark glass), under an environment or
//! none, read back as pixels. The window's compositor draws as it did; this is a second way into
//! the same pass and shader (`Gpu::draw`), not a second renderer.
//!
//! An [`Offscreen`] owns a device and a `Gpu` of its own, never the window's. It draws in
//! `Rgba16Float`, linear, so a 16-bit PNG or a master has real levels and a later pass has an
//! HDR input. The picture is uploaded with a mip chain ([`sim_core::frame::mip_chain`]): a device
//! frame is far larger than the rect it is drawn in a wide shot, and a texture sampled without
//! mips shimmers as the camera moves. Nothing here reads the clock or the governor: the quality,
//! the detail and the environment's seconds are arguments, and no pass is timed. [`Offscreen::new`]
//! and [`Offscreen::draw`] wait for the GPU on the calling thread; a browser's may not wait, so wasm
//! has [`Offscreen::request`] and `Offscreen::draw_async` alone.
//!
//! The device is framed as the software renderer frames it (`sim_body::scene::describe::solve_with`):
//! `frame::stage` lays the flat screen in the target and `Job::solve` fits the camera to it, so
//! both renderers put the device in the same place.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use sim_body::body::{Body, Detail, Face};
use sim_body::environment::Quality;
use sim_body::scene::frame::{self, Subject};
use sim_body::scene::glasses::Glasses;
use sim_body::scene::raster;
use sim_body::scene::record::Pose;
use sim_core::frame::{Frame, mip_chain};
use sim_core::rotation::Rotation;

use super::super::environment::Draw;
use super::super::wgpu;
use super::{Gpu, Job, Other, Placement, Shot, Stage};

/// What an offscreen take is drawn in: half floats, linear light.
pub(crate) const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// One device to draw: which body, its pose, how finely it is meshed and shaded, what its screen
/// shows and what lights it.
pub struct Take<'a> {
    pub body: Arc<Body>,
    pub pose: &'a Pose,
    /// The target's size, pixels.
    pub size: (u32, u32),
    pub detail: Detail,
    /// The quality its materials draw at when no environment lights it; `None` follows the
    /// environment, high without one.
    pub quality: Option<Quality>,
    /// The frame on the live screen, upright; `None` is dark glass.
    pub frame: Option<&'a Frame>,
    /// Both screens of a foldable (#6295): which is live and shows `frame`, the hinge's angle (the
    /// pose's isn't read) and the other screen's last picture, dark glass without one. `None` takes
    /// the live screen from the frame's shape and draws the picture on both.
    pub glasses: Option<(&'a Glasses, Option<&'a Frame>)>,
    /// The environment's pack at the take's quality and seconds (`environment::pack`).
    pub env: Option<&'a Draw>,
    /// The stage's color, linear, where no environment tints it.
    pub bg: [f32; 3],
}

/// A drawn take: linear RGBA floats and the 8-bit sRGB picture they make.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub size: (u32, u32),
    /// `size.0 * size.1 * 4` linear values, top row first. Alpha is 1 under an opaque stage.
    pub linear: Vec<f32>,
    /// The same pixels as 8-bit sRGB (`raster::to_srgb`'s curve), alpha 255.
    pub srgb: Vec<u8>,
}

/// A device of its own and the scene's pass on it.
pub struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    gpu: Gpu,
    /// The largest side a target may have on this device.
    max_side: u32,
    /// The largest buffer it can make: a readback is one.
    max_buffer: u64,
    /// The other screen's last picture as uploaded: it stays the same through a stretch of a
    /// recording, whose other screen it is.
    second: Option<(Frame, wgpu::TextureView)>,
    /// How many of them were uploaded.
    #[cfg(test)]
    seconds: usize,
}

impl Offscreen {
    /// A device and a scene pass for it, or why there is none ("no GPU adapter: ..." on a host
    /// without one).
    #[cfg(not(target_family = "wasm"))]
    pub fn new() -> Result<Offscreen, String> {
        block_on(Offscreen::request())
    }

    /// `Offscreen::new` without a wait: the device comes when the future is done.
    pub async fn request() -> Result<Offscreen, String> {
        // The scene's shaders are WGSL. `App::compositor` registers Rune's compiler for them; a device
        // of our own does it here. A browser compiles WGSL itself.
        #[cfg(not(target_family = "wasm"))]
        rune_wgsl_gpu::install();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("simee scene offscreen"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                experimental_features: Default::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: Default::default(),
            })
            .await
            .map_err(|e| format!("no GPU device: {e}"))?;
        let max_side = device.limits().max_texture_dimension_2d;
        let gpu = Gpu::new(&device, COLOR, true);
        let max_buffer = device.limits().max_buffer_size;
        Ok(Offscreen {
            device,
            queue,
            gpu,
            max_side,
            max_buffer,
            second: None,
            #[cfg(test)]
            seconds: 0,
        })
    }

    /// The largest side a take may have on this device.
    pub fn max_side(&self) -> u32 {
        self.max_side
    }

    /// Draws `take` and reads it back.
    #[cfg(not(target_family = "wasm"))]
    pub fn draw(&mut self, take: &Take<'_>) -> Result<Picture, String> {
        let scopes = Scopes::open(&self.device);
        let submitted = self.submit(take);
        let errors = block_on(scopes.close());
        let readback = self.settle(submitted, errors)?;
        Ok(Picture::of_halves(take.size, &readback.rows(&self.device)?))
    }

    /// Draws `take` and reads it back without a wait: the browser's event loop finishes the future.
    #[cfg(target_family = "wasm")]
    pub async fn draw_async(&mut self, take: &Take<'_>) -> Result<Picture, String> {
        let scopes = Scopes::open(&self.device);
        let submitted = self.submit(take);
        let errors = scopes.close().await;
        let readback = self.settle(submitted, errors)?;
        let mapped = readback.map();
        Ok(Picture::of_halves(take.size, &readback.read(mapped).await?))
    }

    /// The readback of a take that was `submitted`, unless the GPU refused part of it (`errors`). Then what the scene
    /// keeps from take to take may be broken (a target or an upload that was never allocated), so the next one starts over.
    fn settle(&mut self, submitted: Result<Readback, String>, errors: Result<(), String>) -> Result<Readback, String> {
        if errors.is_err() {
            self.gpu = Gpu::new(&self.device, COLOR, true);
            self.second = None;
        }
        let readback = submitted?;
        errors.map(|()| readback).map_err(|e| format!("the GPU couldn't draw the take: {e}"))
    }

    /// Draws `take` and submits it, with its copy into a readback.
    fn submit(&mut self, take: &Take<'_>) -> Result<Readback, String> {
        let job = job_of(take)?;
        let glass = dark();
        let frame = take.frame.unwrap_or(&glass);
        let (picture, view) = upload(&self.device, &self.queue, frame, self.max_side)?;
        let second = match take.glasses.and_then(|(g, picture)| Some((g.other?, picture))) {
            Some((side, picture)) => Some((side, self.second_view(picture.filter(|_| side.light > 0.0), &glass)?)),
            None => None,
        };
        let shown = take.glasses.and_then(|(g, _)| g.shown(&take.body)).unwrap_or((frame.width, frame.height));
        let stage = Stage {
            size: take.size,
            screen: &view,
            rect: [0.0, 0.0, picture.width() as f32, picture.height() as f32],
            mate_rect: None,
            flat: flat_center(flat_screen(&job, take.size, shown), take.size),
            // The texture's own format decodes: the sampler hands the shader linear values.
            srgb: false,
            bg: take.bg,
            other: second.as_ref().map(|(glass, view)| Other { screen: view, glass: *glass }),
        };
        self.submit_stage(&stage, &job, take.env)
    }

    /// The other screen's `picture` as a texture, the one it has while the picture is the same, or
    /// `glass` without one.
    fn second_view(&mut self, picture: Option<&Frame>, glass: &Frame) -> Result<wgpu::TextureView, String> {
        let Some(picture) = picture else { return Ok(upload(&self.device, &self.queue, glass, self.max_side)?.1) };
        if let Some((_, view)) = self.second.as_ref().filter(|(f, _)| f == picture) {
            return Ok(view.clone());
        }
        let view = upload(&self.device, &self.queue, picture, self.max_side)?.1;
        self.second = Some((picture.clone(), view.clone()));
        #[cfg(test)]
        {
            self.seconds += 1;
        }
        Ok(view)
    }

    /// A texture of `size` holding `frame` with its top-left at `at` and black elsewhere, as the
    /// window's backdrop holds the flat screen: sRGB-encoded values in a plain texture when `srgb`
    /// (the shader decodes them), else an sRGB texture.
    #[cfg(test)]
    fn backdrop(&self, frame: &Frame, size: (u32, u32), at: [u32; 2], srgb: bool) -> wgpu::TextureView {
        let format = if srgb { wgpu::TextureFormat::Rgba8Unorm } else { wgpu::TextureFormat::Rgba8UnormSrgb };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("simee scene offscreen backdrop"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut rgba = vec![0u8; size.0 as usize * size.1 as usize * 4];
        for y in 0..frame.height.min(size.1.saturating_sub(at[1])) {
            for x in 0..frame.width.min(size.0.saturating_sub(at[0])) {
                let (src, dst) = ((y * frame.width + x) as usize * 4, ((y + at[1]) * size.0 + x + at[0]) as usize * 4);
                rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
            }
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 4), rows_per_image: Some(size.1) },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        texture.create_view(&Default::default())
    }

    /// `draw_stage` on the window's own `Gpu` (its 8-bit sRGB target, as the window draws): the
    /// picture's RGBA bytes.
    #[cfg(test)]
    fn draw_window(&self, window: &mut Gpu, stage: &Stage<'_>, job: &Job, env: Option<&Draw>) -> Result<Vec<u8>, String> {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("simee scene window") });
        window.draw(&self.device, &self.queue, &mut encoder, stage, job, (env, false));
        let Some(targets) = &window.targets else { return Err("the scene drew nothing".into()) };
        let readback = Readback::copy(&self.device, &mut encoder, targets.resolve.texture(), stage.size, 4);
        self.queue.submit([encoder.finish()]);
        readback.rows(&self.device)
    }

    /// Draws `job` into a target `stage` describes and submits it, with its copy into a readback.
    fn submit_stage(&mut self, stage: &Stage<'_>, job: &Job, env: Option<&Draw>) -> Result<Readback, String> {
        check_size(stage.size, self.max_side)?;
        check_readback(stage.size, RGBA16F_BYTES, self.max_buffer)?;
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("simee scene offscreen") });
        self.gpu.draw(&self.device, &self.queue, &mut encoder, stage, job, (env, false));
        let Some(targets) = &self.gpu.targets else { return Err("the scene drew nothing".into()) };
        let readback = Readback::copy(&self.device, &mut encoder, targets.resolve.texture(), stage.size, RGBA16F_BYTES);
        self.queue.submit([encoder.finish()]);
        Ok(readback)
    }
}

/// A target no larger than the device allows, with the limit in the message. Tiling a larger one is
/// #3004's.
pub(super) fn check_size((w, h): (u32, u32), max_side: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err(format!("a {w}x{h} target has no pixels"));
    }
    if w > max_side || h > max_side {
        return Err(format!("a {w}x{h} target is over this device's {max_side} pixel limit (max_texture_dimension_2d)"));
    }
    Ok(())
}

/// Bytes a pixel of the target takes: four half floats.
const RGBA16F_BYTES: u32 = 8;

/// A readback of `size` at `bytes` a pixel fits the device's largest buffer, with the limit in the
/// message: its rows are padded to 256 bytes, so 8192x8192 half floats are over the 256 MiB default.
fn check_readback((w, h): (u32, u32), bytes: u32, max_buffer: u64) -> Result<(), String> {
    let needed = u64::from((w * bytes).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)) * u64::from(h);
    if needed > max_buffer {
        return Err(format!(
            "reading a {w}x{h} target back takes {needed} bytes, over this device's {max_buffer} byte buffer limit (max_buffer_size)"
        ));
    }
    Ok(())
}

/// Where the flat screen `rect` (`[x, y, w, h]`) lies in a target of `size`, as the camera frames
/// it: its center off the target's center, and its height.
pub(super) fn flat_center([x, y, w, h]: [f32; 4], size: (u32, u32)) -> [f32; 3] {
    [x + w / 2.0 - size.0 as f32 / 2.0, y + h / 2.0 - size.1 as f32 / 2.0, h]
}

/// The picture dark glass shows: one black texel.
fn dark() -> Frame {
    Frame { width: 1, height: 1, rgba: vec![0, 0, 0, 255] }
}

/// The job for `take`: its body placed on the screen of the frame's shape, under the pose's
/// camera, turn, studio and hinge (what a window reads from its state, for a pose).
fn job_of(take: &Take<'_>) -> Result<Job, String> {
    let body = &take.body;
    let raw = match take.glasses {
        Some((g, _)) => g.live,
        None => {
            let shown = shown(body, take.frame)?;
            frame::place(body, shown, Rotation::Deg0).ok_or_else(|| format!("{} has no screen to show a frame on", body.name))?
        }
    };
    Ok(Job::new(Shot {
        body: body.clone(),
        mesh: sim_body::body::cached_mesh_at(body, take.detail),
        placement: raw,
        hinge: take.glasses.map_or(take.pose.hinge, |(g, _)| Some(g.hinge)),
        device: String::new(),
        camera: take.pose.camera,
        turn: take.pose.turn,
        studio: take.pose.studio,
        mate: None,
        hold: Default::default(),
        quality: take.quality,
    }))
}

/// The size of the upright picture the screen shows: the frame's, else the body's first front
/// screen's (as `describe::solve_with` names it).
fn shown(body: &Body, frame: Option<&Frame>) -> Result<(u32, u32), String> {
    match frame {
        Some(f) if f.width > 0 && f.height > 0 => Ok((f.width, f.height)),
        Some(_) => Err("the frame has no pixels".into()),
        None => body
            .screens
            .iter()
            .find(|s| s.face == Face::Front)
            .or(body.screens.first())
            .map(|s| s.px)
            .ok_or_else(|| "the body has no screen".into()),
    }
}

/// Where the stage lays the flat screen in a target of `size`: `[x, y, w, h]`, as
/// `frame::stage` does for the software renderer.
fn flat_screen(job: &Job, size: (u32, u32), picture: (u32, u32)) -> [f32; 4] {
    let subject = Subject { body: &job.body, mesh: &job.mesh, placement: Placement { hinge: job.rest, ..job.placement }, hinge: job.hinge };
    frame::stage(&subject, (size.0 as f32, size.1 as f32), picture.0 as f32 / picture.1.max(1) as f32)
}

/// The picture as a texture with its mip chain, in sRGB so the sampler decodes and filters it in
/// linear light, and a view of it.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, frame: &Frame, max_side: u32) -> Result<(wgpu::Texture, wgpu::TextureView), String> {
    check_size((frame.width, frame.height), max_side).map_err(|e| format!("the frame: {e}"))?;
    if frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return Err(format!(
            "the {}x{} frame holds {} bytes, not {}",
            frame.width,
            frame.height,
            frame.rgba.len(),
            frame.width as usize * frame.height as usize * 4
        ));
    }
    let chain = mip_chain(frame);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("simee scene offscreen screen"),
        size: wgpu::Extent3d { width: frame.width, height: frame.height, depth_or_array_layers: 1 },
        mip_level_count: chain.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        // A foldable's kept frame is copied out of it (`Gpu::cache_live`).
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    for (level, mip) in chain.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &mip.rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(mip.width * 4), rows_per_image: Some(mip.height) },
            wgpu::Extent3d { width: mip.width, height: mip.height, depth_or_array_layers: 1 },
        );
    }
    let view = texture.create_view(&Default::default());
    Ok((texture, view))
}

/// A device's error scopes around some work, a take or the making of a view. An allocation, a pipeline or a submit
/// that fails says so only here: its calls return as if it had worked, and a readback then maps and holds zeros, a
/// black picture.
pub struct Scopes([wgpu::ErrorScopeGuard; 3]);

impl Scopes {
    pub fn open(device: &wgpu::Device) -> Scopes {
        use wgpu::ErrorFilter::{Internal, OutOfMemory, Validation};
        Scopes([Validation, OutOfMemory, Internal].map(|filter| device.push_error_scope(filter)))
    }

    /// Closes all three at once, the last opened first; the future says what they caught, memory before what
    /// follows from it.
    pub fn close(self) -> impl Future<Output = Result<(), String>> + use<> {
        let [validation, memory, internal] = self.0;
        let (internal, memory, validation) = (internal.pop(), memory.pop(), validation.pop());
        async move {
            let caught = [memory.await, internal.await, validation.await];
            caught.into_iter().flatten().next().map_or(Ok(()), |e| Err(e.to_string()))
        }
    }
}

/// The resolved target copied into a buffer a row at a time (a copy's rows are 256-byte aligned).
struct Readback {
    buffer: wgpu::Buffer,
    size: (u32, u32),
    /// Bytes a pixel, and a row with its padding.
    bytes: usize,
    row: usize,
}

impl Readback {
    fn copy(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, size: (u32, u32), bytes: u32) -> Readback {
        let row = (size.0 * bytes).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("simee scene offscreen readback"),
            size: u64::from(row) * u64::from(size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size.1) },
            },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        Readback { buffer, size, bytes: bytes as usize, row: row as usize }
    }

    /// Waits for the copy and returns the pixels' bytes, rows tightly packed, top row first.
    #[cfg(not(target_family = "wasm"))]
    fn rows(self, device: &wgpu::Device) -> Result<Vec<u8>, String> {
        let mapped = self.map();
        device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("the GPU didn't finish: {e}"))?;
        block_on(self.read(mapped))
    }

    /// Asks for the buffer once its copy is done; [`Readback::read`] takes what comes.
    fn map(&self) -> Mapped {
        let answer = Arc::new(Mutex::new(Answer::default()));
        let teller = Teller(answer.clone());
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| teller.tell(r.map_err(|e| format!("the readback failed: {e}"))));
        Mapped(answer)
    }

    /// The pixels' bytes once `mapped` is done, rows tightly packed, top row first.
    async fn read(self, mapped: Mapped) -> Result<Vec<u8>, String> {
        mapped.await?;
        let mapped = self.buffer.slice(..).get_mapped_range().map_err(|e| format!("the readback can't be read: {e}"))?;
        let across = self.size.0 as usize * self.bytes;
        let mut out = Vec::with_capacity(across * self.size.1 as usize);
        for y in 0..self.size.1 as usize {
            out.extend_from_slice(&mapped[y * self.row..][..across]);
        }
        drop(mapped);
        self.buffer.unmap();
        Ok(out)
    }
}

/// What became of a buffer's mapping, and who waits to hear it.
#[derive(Default)]
struct Answer {
    told: Option<Result<(), String>>,
    waker: Option<Waker>,
}

/// The mapping callback's end of an [`Answer`]. A callback dropped without a call says so, so nothing waits for ever.
struct Teller(Arc<Mutex<Answer>>);

impl Teller {
    fn tell(&self, result: Result<(), String>) {
        let waker = {
            let mut answer = self.0.lock().unwrap_or_else(|e| e.into_inner());
            answer.told.get_or_insert(result);
            answer.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for Teller {
    fn drop(&mut self) {
        self.tell(Err("the readback was dropped".into()));
    }
}

/// Done when the buffer is mapped, or can't be.
struct Mapped(Arc<Mutex<Answer>>);

impl Future for Mapped {
    type Output = Result<(), String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut answer = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match answer.told.clone() {
            Some(result) => Poll::Ready(result),
            None => {
                answer.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl Picture {
    /// The picture of `size` whose pixels are four little-endian half floats each, in `bytes`:
    /// linear floats, and sRGB bytes by `raster::to_srgb`.
    fn of_halves(size: (u32, u32), bytes: &[u8]) -> Picture {
        let mut linear = Vec::with_capacity(bytes.len() / 2);
        let mut srgb = Vec::with_capacity(bytes.len() / 2);
        for px in bytes.as_chunks::<8>().0 {
            let c: [f32; 4] = std::array::from_fn(|k| f16_to_f32(u16::from_le_bytes([px[2 * k], px[2 * k + 1]])));
            linear.extend(c);
            srgb.extend(raster::to_srgb([c[0], c[1], c[2]]));
            srgb.push(255);
        }
        Picture { size, linear, srgb }
    }
}

/// An IEEE half as a float.
fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exp, frac) = (i32::from((bits >> 10) & 0x1f), f32::from(bits & 0x3ff));
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        0x1f if frac == 0.0 => sign * f32::INFINITY,
        0x1f => f32::NAN,
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// Runs a future to its end on this thread: the device requests and nothing else wait on anything
/// but the GPU, so a parked thread woken by the waker is all it takes.
#[cfg(not(target_family = "wasm"))]
fn block_on<F: Future>(future: F) -> F::Output {
    struct Wake(std::thread::Thread);
    impl std::task::Wake for Wake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(Wake(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::environment::{DARK, pack_on_dark};
    use super::super::Slot;
    use super::super::view::{Look, View};
    use super::*;
    use sim_body::body::Display;
    use sim_body::environment::Settings;
    use sim_body::scene::camera::{Camera, Turn};
    use sim_body::scene::describe::{self, Ask};
    use sim_body::scene::{CameraPose, Studio, Turn as SceneTurn, View as Preset};

    #[test]
    fn a_half_float_converts_to_its_value() {
        for (bits, value) in [(0x0000, 0.0), (0x3c00, 1.0), (0xc000, -2.0), (0x3800, 0.5), (0x7bff, 65504.0), (0x0001, 2f32.powi(-24))] {
            assert_eq!(f16_to_f32(bits), value, "{bits:#06x}");
        }
        assert!(f16_to_f32(0x7c00).is_infinite() && f16_to_f32(0x7e00).is_nan());
    }

    /// A mapping that is told late wakes who waits, and one whose callback is dropped is an error, not a wait
    /// for ever.
    #[test]
    fn a_mapping_ends_when_it_is_told_or_dropped() {
        for (tell, want) in [(true, Ok(())), (false, Err("the readback was dropped".to_owned()))] {
            let answer = Arc::new(Mutex::new(Answer::default()));
            let teller = Teller(answer.clone());
            let late = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                if tell {
                    teller.tell(Ok(()));
                }
            });
            assert_eq!(block_on(Mapped(answer)), want);
            late.join().expect("told");
        }
    }

    #[test]
    fn a_readback_over_the_devices_buffer_limit_is_refused_with_the_limit() {
        let default = 256 << 20;
        assert!(check_readback((4096, 4096), 8, default).is_ok(), "128 MiB fits");
        // 8192x8192 half floats are 512 MiB: under the texture limit, over the buffer's.
        assert!(check_size((8192, 8192), 8192).is_ok());
        let e = check_readback((8192, 8192), 8, default).unwrap_err();
        assert!(e.contains(&default.to_string()) && e.contains("8192x8192"), "{e}");
        // The padding of a row counts: 1 pixel is a 256-byte row.
        assert!(check_readback((1, 1000), 8, 255_999).is_err() && check_readback((1, 1000), 8, 256_000).is_ok());
    }

    #[test]
    fn a_target_over_the_devices_limit_is_refused_with_the_limit() {
        assert!(check_size((8192, 8192), 8192).is_ok());
        let e = check_size((8193, 100), 8192).unwrap_err();
        assert!(e.contains("8192") && e.contains("8193x100"), "{e}");
        assert!(check_size((0, 10), 8192).is_err());
    }

    /// One test at a time holds a device. Mesa's lavapipe is not safe to make, use and drop several
    /// Vulkan instances at once in one process: `cargo test`'s parallel tests that each opened one
    /// crashed with SIGSEGV in about half of main's CI runs (#3919).
    static DEVICE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// An [`Offscreen`] and the hold on the process's one device turn. The device drops before the
    /// lock is released (fields drop in order).
    struct Held {
        gpu: Offscreen,
        _turn: std::sync::MutexGuard<'static, ()>,
    }

    impl std::ops::Deref for Held {
        type Target = Offscreen;
        fn deref(&self) -> &Offscreen {
            &self.gpu
        }
    }

    impl std::ops::DerefMut for Held {
        fn deref_mut(&mut self) -> &mut Offscreen {
            &mut self.gpu
        }
    }

    /// The offscreen device, or None where the host has no adapter: CI's lavapipe job sets
    /// `SIMEE_REQUIRE_GPU`, and there a missing adapter fails the test rather than skipping it.
    fn gpu() -> Option<Held> {
        // A test that failed while holding the turn poisons it; the next one may still go.
        let turn = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
        match Offscreen::new() {
            Ok(gpu) => Some(Held { gpu, _turn: turn }),
            Err(e) => {
                assert!(e.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(), "{e}");
                eprintln!("SKIP: {e}");
                None
            }
        }
    }

    fn pose(camera: Camera, hinge: Option<f32>) -> Pose {
        Pose { camera, turn: Turn::default(), hinge, studio: Studio::default() }
    }

    /// A picture with a gradient and a few blocks of text-like stripes: smooth enough that two
    /// samplings agree, with enough detail to show if the screen lands wrong.
    fn picture((width, height): (u32, u32)) -> Frame {
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let stripes = y % 40 < 6 && (x / 24) % 3 != 2;
                let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
                let c =
                    if stripes { [235, 235, 245] } else { [(30.0 + 150.0 * u) as u8, (40.0 + 90.0 * v) as u8, (200.0 - 120.0 * u) as u8] };
                rgba.extend([c[0], c[1], c[2], 255]);
            }
        }
        Frame { width, height, rgba }
    }

    fn night_city() -> Draw {
        let r = Settings { name: "night_city".into(), quality: Some(Quality::High), ..Settings::default() }.resolve().unwrap().unwrap();
        pack_on_dark(&r, Quality::High, 0.0)
    }

    fn take<'a>(id: &str, pose: &'a Pose, size: (u32, u32), frame: Option<&'a Frame>, env: Option<&'a Draw>) -> Take<'a> {
        Take {
            body: sim_body::body::get(id).unwrap_or_else(|| panic!("{id}")),
            pose,
            size,
            detail: Detail::High,
            quality: Some(Quality::High),
            frame,
            glasses: None,
            env,
            bg: DARK,
        }
    }

    /// Issue #3887: a phone, a foldable part open and a phone under the night city are each drawn
    /// twice and come out as the same bytes, with something drawn on them.
    /// What the GPU refuses while a take is drawn is an error, not a black picture, and the take after it draws as before.
    #[test]
    fn a_take_the_gpu_refuses_is_an_error_and_the_next_one_draws() {
        let Some(mut gpu) = gpu() else { return };
        let three_quarter = pose(Camera::preset(Preset::ThreeQuarter), None);
        let phone = picture((300, 650));
        let good = take("iPhone-17", &three_quarter, (320, 360), Some(&phone), None);
        let before = gpu.draw(&good).expect("drawn");
        let scopes = Scopes::open(&gpu.device);
        let submitted = gpu.submit(&good);
        // A buffer over the device's limit stands for an allocation that fails: Metal ends the process at a texture's.
        let _refused = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("simee scene refused"),
            size: gpu.device.limits().max_buffer_size + 4,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let errors = block_on(scopes.close());
        assert!(submitted.is_ok(), "the calls themselves say nothing");
        let e = gpu.settle(submitted, errors).err().expect("refused");
        assert!(e.starts_with("the GPU couldn't draw the take: "), "{e}");
        assert!(gpu.gpu.gpu.targets.is_none(), "nothing of the failed take is kept");
        assert_eq!(gpu.draw(&good).expect("drawn again"), before);
    }

    #[test]
    fn a_take_drawn_twice_is_the_same_bytes() {
        let Some(mut gpu) = gpu() else { return };
        let city = night_city();
        let three_quarter = pose(Camera::preset(Preset::ThreeQuarter), None);
        let fold = sim_body::body::get("pixel_fold").expect("a foldable");
        let (lo, hi) = fold.fold.as_ref().expect("it folds").hinge.range;
        let part_open = pose(Camera::preset(Preset::ThreeQuarter), Some((lo + hi) / 2.0));
        let phone = picture((300, 650));
        let inner = picture((640, 500));
        let takes = [
            take("iPhone-17", &three_quarter, (320, 360), Some(&phone), None),
            take("pixel_fold", &part_open, (360, 320), Some(&inner), None),
            take("iPhone-17", &three_quarter, (320, 360), Some(&phone), Some(&city)),
            // Dark glass has no frame.
            take("iPhone-17", &three_quarter, (320, 360), None, None),
        ];
        for t in &takes {
            let (a, b) = (gpu.draw(t).expect("first"), gpu.draw(t).expect("second"));
            assert_eq!(a, b, "{}: two draws differ", t.body.id);
            assert!(a.srgb.chunks(4).any(|p| p[..3] != a.srgb[..3]), "{}: nothing is drawn", t.body.id);
            assert!(a.linear.chunks(4).all(|p| (p[3] - 1.0).abs() < 1e-3), "{}: the stage is opaque", t.body.id);
        }
        // The environment lights it differently from none, and a screen from dark glass.
        let plain = gpu.draw(&takes[0]).unwrap();
        assert_ne!(plain.srgb, gpu.draw(&takes[2]).unwrap().srgb);
        assert_ne!(plain.srgb, gpu.draw(&takes[3]).unwrap().srgb);
        // A fresh device draws the same bytes as the first one did.
        let mut again = Offscreen::new().expect("a second device");
        assert_eq!(again.draw(&takes[0]).unwrap(), plain);
    }

    fn plain((width, height): (u32, u32), c: [u8; 4]) -> Frame {
        Frame { width, height, rgba: c.repeat((width * height) as usize) }
    }

    /// #6295: a foldable half open, drawn with both pictures: each glass shows its own, whichever is
    /// live, where the software renderer draws it, and the other one is dark glass without a picture
    /// (never the live one's, as the window's placeholder is).
    #[test]
    fn both_glasses_of_a_foldable_show_their_own_picture() {
        let Some(mut gpu) = gpu() else { return };
        const OUTER: [u8; 4] = [220, 30, 30, 255];
        const INNER: [u8; 4] = [30, 60, 220, 255];
        // Pixels that are the picture's color but for the glass's sheen over it.
        let near = |p: &[u8], c: [u8; 4]| (0..3).all(|k| p[k].abs_diff(c[k]) < 40);
        let count = |p: &[u8], c| p.chunks(4).filter(|p| near(p, c)).count();
        let size = (320, 260);
        for (id, outer, inner) in [("iPhone-Duo", (328, 480), (480, 336)), ("pixel_fold", (246, 480), (480, 400))] {
            let (red, blue) = (plain(outer, OUTER), plain(inner, INNER));
            for live in [Display::Outer, Display::Inner] {
                let (first, second) = if live == Display::Outer { (&red, &blue) } else { (&blue, &red) };
                let body = sim_body::body::get(id).unwrap();
                let g = Glasses::new(&body, (live, (first.width, first.height)), Some((second.width, second.height)), Some(90.0), true);
                let g = g.expect("two glasses");
                for (yaw, own, not) in [(-60.0f32, OUTER, INNER), (50.0, INNER, OUTER)] {
                    let camera = Camera { yaw: yaw.to_radians(), pitch: 0.14, ..Camera::preset(Preset::Front) };
                    let p = pose(camera, None);
                    let t = Take { glasses: Some((&g, Some(second))), ..take(id, &p, size, Some(first), None) };
                    let drawn = gpu.draw(&t).expect("drawn");
                    let what = format!("{id}, {live:?} live, from {yaw}");
                    let (a, b) = (count(&drawn.srgb, own), count(&drawn.srgb, not));
                    assert!(a > 2000 && a > b, "{what}: {a} of its own and {b} of the other");
                    let ask = Ask {
                        finish: body.finish,
                        body: body.clone(),
                        pose: CameraPose::default(),
                        turn: SceneTurn::default(),
                        size,
                        shown: None,
                        hinge: None,
                        angles: None,
                    };
                    let solved = describe::solve_glasses(&ask, &g, camera, Turn::default()).expect("solves");
                    let software = describe::render_glasses(&ask, &solved, &g, Some(first), Some(second), false, None);
                    let c = count(&software.rgba, own);
                    assert!(a.abs_diff(c) * 20 < c, "{what}: {a} pixels here and {c} in software");
                    let alone = gpu.draw(&Take { glasses: Some((&g, None)), ..take(id, &p, size, Some(first), None) }).expect("drawn");
                    let theirs = if live == Display::Outer { INNER } else { OUTER };
                    assert_eq!(count(&alone.srgb, theirs), 0, "{what}: no picture, dark glass");
                    let mine = if live == Display::Outer { OUTER } else { INNER };
                    assert!(
                        count(&alone.srgb, mine) <= count(&drawn.srgb, mine) + 200,
                        "{what}: the live picture is on its own glass only"
                    );
                }
            }
        }
    }

    /// The other glass half faded, its picture lying a quarter turned, is the software renderer's
    /// too: the same colors in the same places.
    #[test]
    fn a_faded_and_turned_second_picture_is_the_software_renderers() {
        let Some(mut gpu) = gpu() else { return };
        // The cover's last picture was landscape: red over green.
        let (w, h) = (480, 246);
        let rgba = (0..w * h).flat_map(|i| if i < w * h / 2 { [230, 20, 20, 255] } else { [20, 200, 20, 255] }).collect();
        let cover = Frame { width: w, height: h, rgba };
        let inner = plain((480, 400), [30, 60, 220, 255]);
        let body = sim_body::body::get("pixel_fold").unwrap();
        // The cover fades over the last 27 degrees: half lit here, and seen from behind.
        let g = Glasses::new(&body, (Display::Inner, (480, 400)), Some((w, h)), Some(166.5), true).expect("two glasses");
        let other = g.other.expect("the cover");
        assert!((other.light - 0.5).abs() < 1e-3 && other.quarters == 3, "{other:?}");
        let camera = Camera { yaw: 170f32.to_radians(), ..Camera::preset(Preset::Front) };
        let p = pose(camera, None);
        let size = (320, 260);
        let drawn =
            gpu.draw(&Take { glasses: Some((&g, Some(&cover))), ..take("pixel_fold", &p, size, Some(&inner), None) }).expect("drawn");
        let ask = Ask {
            finish: body.finish,
            body: body.clone(),
            pose: CameraPose::default(),
            turn: SceneTurn::default(),
            size,
            shown: None,
            hinge: None,
            angles: None,
        };
        let solved = describe::solve_glasses(&ask, &g, camera, Turn::default()).expect("solves");
        let software = describe::render_glasses(&ask, &solved, &g, Some(&inner), Some(&cover), false, None);
        // Half of 230's and of 200's light.
        for lit in [[169u8, 12, 12], [12, 146, 12]] {
            let near = |p: &[u8], by| (0..3).all(|k| p[k].abs_diff(lit[k]) <= by);
            let (mut there, mut same) = (0, 0);
            for (_, b) in software.rgba.chunks(4).zip(drawn.srgb.chunks(4)).filter(|(a, _)| near(a, 4)) {
                there += 1;
                // The glass's sheen lies over it on the GPU alone.
                same += usize::from(near(b, 45));
            }
            assert!(there > 1000 && same * 100 >= there * 95, "{lit:?}: {same} of {there} pixels");
        }
    }

    #[test]
    fn a_second_picture_is_uploaded_once_and_never_in_the_dark() {
        let Some(mut gpu) = gpu() else { return };
        let (cover, inner) = (plain((246, 480), [220, 30, 30, 255]), plain((480, 400), [30, 60, 220, 255]));
        let body = sim_body::body::get("pixel_fold").unwrap();
        let p = pose(Camera::preset(Preset::Front), None);
        let draw = |gpu: &mut Offscreen, hinge, cover: &Frame| {
            let g = Glasses::new(&body, (Display::Inner, (480, 400)), Some((246, 480)), Some(hinge), true).expect("two glasses");
            gpu.draw(&Take { glasses: Some((&g, Some(cover))), ..take("pixel_fold", &p, (64, 64), Some(&inner), None) }).expect("drawn");
            gpu.seconds
        };
        assert_eq!(draw(&mut gpu, 180.0, &cover), 0, "open flat the cover is dark");
        assert_eq!([90.0, 100.0, 180.0, 90.0].map(|h| draw(&mut gpu, h, &cover)), [1; 4]);
        assert_eq!(draw(&mut gpu, 90.0, &plain((246, 480), [0, 200, 0, 255])), 2, "another picture is another upload");
    }

    #[test]
    fn a_target_over_the_limit_is_not_drawn() {
        let Some(mut gpu) = gpu() else { return };
        let p = pose(Camera::default(), None);
        let big = gpu.max_side() + 1;
        let e = gpu.draw(&take("iPhone-17", &p, (big, 64), None, None)).unwrap_err();
        assert!(e.contains(&gpu.max_side().to_string()), "{e}");
    }

    /// The window's renderer (a `Gpu` of the window's 8-bit sRGB target, drawing a `Stage::slot`)
    /// and the offscreen one's: the same picture, stage size, pose and
    /// environment, the window's stage laid out as its slot does (`Stage::slot`, on a backdrop
    /// that holds the picture at the flat screen's rect) and the take's from the frame itself.
    /// Outside the screen's edge pixels (a window's backdrop has other pixels past the rect, which
    /// a bilinear tap at the edge reads) they differ by at most 1 of 255 per channel.
    #[test]
    fn the_window_and_a_take_draw_the_same_picture_from_the_same_screen() {
        let Some(mut gpu) = gpu() else { return };
        let mut window = Gpu::new(&gpu.device, super::super::COLOR, true);
        let size = (400, 640);
        let frame = picture((220, 478));
        let city = night_city();
        for env in [None, Some(&city)] {
            for srgb in [false, true] {
                let p = pose(Camera::preset(Preset::Face), None);
                let t = take("iPhone-17", &p, size, Some(&frame), env);
                let job = job_of(&t).unwrap();
                let from_frame = gpu.draw(&t).unwrap();
                // The window's slot: no inset, the margins the body's reach asks for.
                let [across, _, up] = job.bleed();
                let data = [0.0, frame.width as f32 / frame.height as f32, across, up];
                let (w, h) = (size.0 as f32, size.1 as f32);
                let slot = Slot { rect: [0.0, 0.0, w, h], scale: 1.0, data, origin: [0.0, 0.0], srgb };
                let probe = gpu.backdrop(&Frame { width: 1, height: 1, rgba: vec![0; 4] }, size, [0, 0], srgb);
                let [fx, fy, ..] = Stage::slot(&slot, &probe, &job, DARK).rect;
                // Rune scales the frame into the rect; here it is the rect's own size.
                let at = [fx.round() as u32, fy.round() as u32];
                let backdrop = gpu.backdrop(&frame, size, at, srgb);
                let mut stage = Stage::slot(&slot, &backdrop, &job, DARK);
                stage.rect = [at[0] as f32, at[1] as f32, frame.width as f32, frame.height as f32];
                let from_window = gpu.draw_window(&mut window, &stage, &job, env).unwrap();
                let corners = job.solve(size, stage.flat).screen.expect("the screen faces the camera");
                let (mut worst, mut compared, mut total, mut apart_n) = (0u8, 0usize, 0u64, 0usize);
                for (i, (a, b)) in from_frame.srgb.chunks(4).zip(from_window.chunks(4)).enumerate() {
                    let at = [(i % size.0 as usize) as f32 + 0.5, (i / size.0 as usize) as f32 + 0.5];
                    if near_edge(at, &corners, 3.0) {
                        continue;
                    }
                    let apart = (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap_or(0);
                    compared += 1;
                    worst = worst.max(apart);
                    apart_n += usize::from(apart > 1);
                    total += (0..3).map(|k| u64::from(a[k].abs_diff(b[k]))).sum::<u64>();
                }
                assert!(compared > 100_000, "most of the picture is compared: {compared}");
                let mean = total as f64 / (3.0 * compared as f64);
                // The window's target is 8-bit sRGB and the take's half floats, so a pixel where
                // geometry meets the stage (mostly the body's silhouette) resolves its MSAA samples
                // a little differently, most where a highlight brighter than white is one of them:
                // 314 of 245,180 pixels differ by more than 1 of 255, by 40 at the worst, 0.10 on
                // average (Metal, 2026-12-30). Everywhere else they agree.
                // A backdrop that holds encoded values is also filtered in the encoded space, where
                // a stripe's edge mixes differently: 6,737 pixels, 47 at the worst, 0.44 on average.
                let (worst_max, mean_max, apart_max) = if srgb { (64, 1.0, 0.04) } else { (44, 0.2, 0.002) };
                assert!(
                    worst <= worst_max && mean <= mean_max && apart_n as f64 <= apart_max * compared as f64,
                    "env {} srgb {srgb}: worst {worst} mean {mean:.4}, {apart_n} of {compared} pixels differ by more than 1",
                    env.is_some()
                );
            }
        }
    }

    /// `view` drawn at `look` into a texture of a browser canvas's format: its RGBA bytes.
    fn draw_view(gpu: &Offscreen, view: &mut View, size: (u32, u32), look: &Look) -> Vec<u8> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("simee scene canvas"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let scopes = Scopes::open(&gpu.device);
        view.draw(&target.create_view(&Default::default()), format, size, look).expect("drawn");
        block_on(scopes.close()).expect("the GPU takes it");
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("simee scene canvas") });
        let readback = Readback::copy(&gpu.device, &mut encoder, &target, size, 4);
        gpu.queue.submit([encoder.finish()]);
        readback.rows(&gpu.device).expect("read back")
    }

    /// Puts `frame` on `display` as a decoder's frame is.
    fn show(view: &mut View, display: Display, frame: &Frame) {
        let size = (frame.width, frame.height);
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 4), rows_per_image: Some(size.1) };
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
        view.write(display, size, |queue, texture| {
            queue.write_texture(texture.as_image_copy(), &frame.rgba, layout, extent);
            Ok(())
        })
        .expect("uploaded");
    }

    /// The player's view of a foldable shut, half open and open is the take of the same pose with the same pictures
    /// (#6293), and depends only on the pictures on the glasses: one that played through others draws the same bytes.
    #[test]
    fn a_players_view_is_the_take_and_a_pause_is_the_seek() {
        let Some(mut gpu) = gpu() else { return };
        let size = (420, 360);
        let (outer, inner) = (picture((328, 480)), picture((480, 336)));
        let body = sim_body::body::get("iPhone-Duo").expect("a foldable");
        let new = |gpu: &Offscreen| {
            let mut v = View::new(gpu.device.clone(), gpu.queue.clone(), body.clone(), Detail::High);
            v.background = DARK;
            v
        };
        let mut played = new(&gpu);
        for (live, hinge, yaw) in
            [(Display::Outer, 0.0, -24.0f32), (Display::Outer, 80.0, -40.0), (Display::Inner, 90.0, 10.0), (Display::Inner, 180.0, 20.0)]
        {
            let camera = Camera { yaw: yaw.to_radians(), pitch: 0.17, ..Camera::default() };
            let look = Look { live, hinge: Some(hinge), on: true, pose: pose(camera, None) };
            // Other pictures, other sizes and the dark on the way here.
            show(&mut played, Display::Inner, &plain((64, 48), [9, 200, 9, 255]));
            played.darken(Display::Outer);
            draw_view(&gpu, &mut played, (200, 100), &look);
            let mut sought = new(&gpu);
            for v in [&mut played, &mut sought] {
                show(v, Display::Outer, &outer);
                show(v, Display::Inner, &inner);
            }
            let drawn = draw_view(&gpu, &mut played, size, &look);
            assert_eq!(drawn, draw_view(&gpu, &mut sought, size, &look), "{live:?} at {hinge}: a pause and a seek");
            sought.destroy();

            let (first, second) = if live == Display::Outer { (&outer, &inner) } else { (&inner, &outer) };
            let g = Glasses::new(&body, (live, (first.width, first.height)), Some((second.width, second.height)), Some(hinge), true)
                .expect("two glasses");
            let take = Take { quality: None, glasses: Some((&g, Some(second))), ..take("iPhone-Duo", &look.pose, size, Some(first), None) };
            let want = gpu.draw(&take).expect("a take").srgb;
            let apart = |k: usize| (0..3).map(|c| want[k * 4 + c].abs_diff(drawn[k * 4 + c])).max().unwrap_or(0);
            let pixels = (size.0 * size.1) as usize;
            let (off, total) =
                (0..pixels).fold((0, 0u64), |(off, total), k| (off + usize::from(apart(k) > 4), total + u64::from(apart(k))));
            // Eight bits against half floats at the body's outline, and the GPU's mips against the CPU's.
            let mean = total as f64 / pixels as f64;
            assert!(
                off * 100 < pixels * 3 && mean < 0.7,
                "{live:?} at {hinge}: {off} of {pixels} pixels differ by more than 4, {mean:.3} on average"
            );
        }
        let before = played.gpu_bytes();
        assert!(before > 420 * 360 * 36, "{before}");
        played.destroy();
    }

    /// With the screen off both glasses are dark, whatever pictures they keep, and a glass without a picture is dark.
    #[test]
    fn a_players_view_is_dark_when_the_screen_is() {
        let Some(gpu) = gpu() else { return };
        let body = sim_body::body::get("iPhone-Duo").expect("a foldable");
        let mut view = View::new(gpu.device.clone(), gpu.queue.clone(), body, Detail::Low);
        let look = |on| Look { live: Display::Inner, hinge: Some(120.0), on, pose: pose(Camera::preset(Preset::Front), None) };
        let red = |p: &[u8]| p.chunks(4).filter(|p| p[0] > 150 && p[1] < 90).count();
        let size = (200, 160);
        assert_eq!(red(&draw_view(&gpu, &mut view, size, &look(true))), 0, "no picture yet");
        show(&mut view, Display::Inner, &plain((480, 336), [220, 30, 30, 255]));
        assert!(red(&draw_view(&gpu, &mut view, size, &look(true))) > 2000);
        assert_eq!(red(&draw_view(&gpu, &mut view, size, &look(false))), 0, "the screen is off");
        view.darken(Display::Inner);
        assert_eq!(red(&draw_view(&gpu, &mut view, size, &look(true))), 0, "the picture was taken off");
        show(&mut view, Display::Inner, &plain((480, 336), [220, 30, 30, 255]));
        assert!(view.write(Display::Main, (8, 8), |_, _| Ok(())).is_err(), "it has no such display");
        assert!(view.write(Display::Inner, (0, 8), |_, _| Ok(())).is_err(), "a picture with no pixels");
        assert_eq!(red(&draw_view(&gpu, &mut view, size, &look(true))), 0, "it isn't shown, and the one before isn't either");
        view.write(Display::Inner, (8, 8), |_, _| Err("closed".into())).expect_err("the upload's own error");
        assert_eq!(red(&draw_view(&gpu, &mut view, size, &look(true))), 0, "a failed one leaves it dark");
    }

    /// A point of either glass picks that display and its place on it, where the picture is drawn there.
    #[test]
    fn a_point_picks_the_display_and_the_place_drawn_there() {
        let Some(gpu) = gpu() else { return };
        let body = sim_body::body::get("iPhone-Duo").expect("a foldable");
        let mut view = View::new(gpu.device.clone(), gpu.queue.clone(), body, Detail::High);
        view.background = DARK;
        // Red alternates across and green down, an even number of cells each way: a shift by a cell, a mirrored picture
        // and one upside down all show other colors at a place, and the light on the glass doesn't change on from off.
        let cell = |uv: [f32; 2]| [uv[0] * 8.0, uv[1] * 6.0];
        let checks = |(w, h): (u32, u32), blue: u8| Frame {
            width: w,
            height: h,
            rgba: (0..w * h)
                .flat_map(|i| {
                    let on = cell([((i % w) as f32 + 0.5) / w as f32, ((i / w) as f32 + 0.5) / h as f32]).map(|c| c as u32 % 2 == 1);
                    [u8::from(on[0]) * 255, u8::from(on[1]) * 255, blue, 255]
                })
                .collect(),
        };
        show(&mut view, Display::Outer, &checks((328, 480), 0));
        show(&mut view, Display::Inner, &checks((480, 336), 255));
        let size = (400, 320);
        for (live, yaw, want) in [
            (Display::Inner, 30.0f32, Display::Inner),
            (Display::Outer, 30.0, Display::Inner),
            (Display::Inner, -60.0, Display::Outer),
            (Display::Outer, -60.0, Display::Outer),
        ] {
            let camera = Camera { yaw: yaw.to_radians(), pitch: 0.1, ..Camera::default() };
            let look = Look { live, hinge: Some(90.0), on: true, pose: pose(camera, None) };
            let drawn = draw_view(&gpu, &mut view, size, &look);
            let (mut hits, mut wrong) = (0, Vec::new());
            for y in (4..size.1).step_by(4) {
                for x in (4..size.0).step_by(4) {
                    let Some((display, uv)) = view.pick([x as f32 + 0.5, y as f32 + 0.5]) else { continue };
                    assert!(uv.iter().all(|c| (0.0..=1.0).contains(c)), "{uv:?}");
                    // A cell's edge is a mix of both colors.
                    let at = cell(uv);
                    if display == want && (x + y) % 40 == 0 {
                        let back = view.places(display, &[uv])[0].unwrap_or_else(|| panic!("{uv:?} is in sight"));
                        assert!((back[0] - x as f32 - 0.5).abs() < 0.1 && (back[1] - y as f32 - 0.5).abs() < 0.1, "{back:?} for {x}, {y}");
                    }
                    if display != want || at.iter().any(|c| !(0.2..=0.8).contains(&c.fract())) {
                        continue;
                    }
                    hits += 1;
                    let p = &drawn[((y * size.0 + x) * 4) as usize..][..3];
                    let on = [at[0] as u32 % 2 == 1, at[1] as u32 % 2 == 1, want == Display::Inner];
                    if (0..3).any(|k| (p[k] > 110) != on[k]) {
                        wrong.push(((x, y), uv, p.to_vec()));
                    }
                }
            }
            let few = &wrong[..wrong.len().min(8)];
            assert!(
                hits > 60 && wrong.len() * 100 <= hits * 3,
                "{live:?} live from {yaw}: {} of {hits} points of {want:?} are wrong: {few:?}",
                wrong.len()
            );
        }
        let front = Look { live: Display::Inner, hinge: Some(180.0), on: true, pose: pose(Camera::default(), None) };
        draw_view(&gpu, &mut view, size, &front);
        assert_eq!(view.pick([1.0, 1.0]), None, "beside the body");
        let middle = view.pick([200.0, 160.0]);
        assert_eq!(middle.map(|(d, _)| d), Some(Display::Inner));
        // Another picture lies otherwise, and is only drawn later.
        show(&mut view, Display::Inner, &plain((336, 480), [1, 2, 3, 255]));
        assert_eq!(view.pick([200.0, 160.0]), middle, "a pick is of what is drawn");
    }

    /// Whether `p` is within `reach` pixels of an edge of the quad `corners`.
    fn near_edge(p: [f32; 2], corners: &[[f32; 2]; 4], reach: f32) -> bool {
        (0..4).any(|i| {
            let (a, b) = (corners[i], corners[(i + 1) % 4]);
            let ab = [b[0] - a[0], b[1] - a[1]];
            let t = (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / (ab[0] * ab[0] + ab[1] * ab[1]).max(1e-6)).clamp(0.0, 1.0);
            let (dx, dy) = (p[0] - (a[0] + t * ab[0]), p[1] - (a[1] + t * ab[1]));
            dx.hypot(dy) <= reach
        })
    }

    /// Where the screen's corners land: the take's solve and `describe::solve_with`'s, the one the
    /// software renderer frames with, agree within a pixel (a phone and a foldable part open).
    #[test]
    fn the_screens_corners_land_where_the_software_renderer_puts_them() {
        let three_quarter = pose(Camera::preset(Preset::ThreeQuarter), None);
        let fold = sim_body::body::get("pixel_fold").expect("a foldable");
        let (lo, hi) = fold.fold.as_ref().expect("it folds").hinge.range;
        let open = pose(Camera::preset(Preset::ThreeQuarter), Some((lo + hi) / 2.0));
        let phone = picture((300, 650));
        let inner = picture((640, 500));
        for (t, size) in [
            (take("iPhone-17", &three_quarter, (800, 600), Some(&phone), None), (800, 600)),
            (take("iPhone-17", &pose(Camera::preset(Preset::Face), None), (500, 900), Some(&phone), None), (500, 900)),
            (take("pixel_fold", &open, (900, 700), Some(&inner), None), (900, 700)),
        ] {
            let job = job_of(&t).unwrap();
            let frame = t.frame.unwrap();
            let ours = job.solve(size, flat_center(flat_screen(&job, size, (frame.width, frame.height)), size)).screen;
            let ask = Ask {
                body: t.body.clone(),
                finish: t.body.finish,
                pose: CameraPose::default(),
                turn: SceneTurn::default(),
                size,
                shown: Some((frame.width, frame.height)),
                hinge: t.pose.hinge,
                angles: None,
            };
            let theirs = describe::solve_with(&ask, t.pose.camera, t.pose.turn).expect("solves").shot.screen;
            let (ours, theirs) = (ours.expect("faces the camera"), theirs.expect("faces the camera"));
            for (a, b) in ours.iter().zip(&theirs) {
                assert!((a[0] - b[0]).abs() <= 1.0 && (a[1] - b[1]).abs() <= 1.0, "{}: {ours:?} against {theirs:?}", t.body.id);
            }
        }
    }
}
