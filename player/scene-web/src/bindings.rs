//! What JavaScript calls: a scene on a canvas.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use js_sys::{Array, Function, JSON, Object, Reflect};
use sim_body::body::{Body, Detail, Display};
use sim_body::scene::View as Preset;
use sim_body::scene::glasses::Held;
use sim_body::scene::viewer::{At, Mode, Script, Viewer};
use simee_scene::environment::{self, Metering};
use simee_scene::gpu::offscreen::Scopes;
use simee_scene::gpu::view::{Look, View};
use simee_scene::wgpu;
use wasm_bindgen::prelude::*;

use crate::device::{self, Device};
use crate::gpu::{Gpu, Reason, Shared, wrong};
use crate::pace::{Answer, Pace, fit};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
/** Why there is no scene, or none any more. */
export type FlatReason = "no-webgpu" | "device-lost" | "no-body" | "gpu-error";
/** What `Gpu.open` and `Scene.open` reject with, what `onFlat` hears, and what `draw` throws once the device failed. */
export interface SceneError extends Error { name: "SceneError"; reason: FlatReason }
/** A foldable's screens; a device with one screen has `inner`. */
export type SceneDisplay = "inner" | "outer";
/** Degrees; `zoom` in stops; the pans in canvas heights. */
export interface SceneCamera { yaw: number; pitch: number; zoom: number; panX: number; panY: number }
/** A camera by `scene_set`'s fields: degrees, stops, canvas heights and millimeters. */
export interface ScenePlace {
  view?: string; yaw?: number; pitch?: number; zoom?: number; pan_x?: number; pan_y?: number; lens_mm?: number;
  focus?: "screen" | "device"; focus_mm?: number; f_number?: number; duration_ms?: number;
}
/** `scene_record`'s script: `{steps: [{view, yaw, pitch, zoom, pan_x, hinge, at_ms, duration_ms, ease, …}]}` or the steps
 *  alone. Its time 0 is the recording's start. */
export type SceneScript = { name?: string; device?: string; steps: Record<string, unknown>[] } | Record<string, unknown>[];
export interface DrawAt {
  /** The recording's time, which a script runs on. */
  tNs: number;
  /** The page's clock: `performance.now()` or the animation frame's time. */
  nowMs: number;
  /** The canvas's size in device pixels. */
  width: number;
  height: number;
  /** The display in use. */
  live: SceneDisplay;
  /** The recording's hinge angle in degrees; undefined or NaN when it doesn't say. */
  hinge?: number;
  /** `false` when the recording says the screen is off: both glasses are dark. */
  on?: boolean;
  /** While the recording plays, a drawing may answer `wait`. At rest it never does. */
  playing: boolean;
}
/** `drawn`; `same`: the canvas shows it already; `wait`: call again in the next animation frame. */
export type Drew = "drawn" | "same" | "wait";
export interface SceneStats {
  /** Drawings since the scene was opened. */
  draws: number;
  /** The CPU's time for a drawing on average, and the time between two of a run (average, 95th percentile):
   *  milliseconds, of every scene on the page. */
  cpuMs?: number;
  frameMs?: number;
  frameP95Ms?: number;
  /** How video frames reach the GPU: straight, or by a 2D canvas on a device where the browser refused that. */
  copies: "direct" | "canvas";
  /** What this scene's textures and buffers take, reckoned from their sizes. */
  gpuBytes: number;
}
"#;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "DrawAt")]
    pub type DrawAt;
    #[wasm_bindgen(typescript_type = "VideoFrame | ImageBitmap | OffscreenCanvas")]
    pub type Source;
    #[wasm_bindgen(typescript_type = "{ x: number; y: number; width: number; height: number }")]
    pub type Rect;

    #[wasm_bindgen(typescript_type = "\"auto\" | \"free\" | SceneScript")]
    pub type Camera;
    #[wasm_bindgen(typescript_type = "(tNs: number) => number | undefined")]
    pub type HingeAt;

    /// An `OffscreenCanvasRenderingContext2D`.
    type Paint;
    #[wasm_bindgen(method, setter, structural, js_name = globalCompositeOperation)]
    fn set_composite(this: &Paint, how: &str);
    #[wasm_bindgen(method, catch, js_name = drawImage)]
    #[allow(clippy::too_many_arguments, reason = "the browser's own signature")]
    fn draw_image(
        this: &Paint,
        of: &JsValue,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        to_x: f64,
        to_y: f64,
        to_w: f64,
        to_h: f64,
    ) -> Result<(), JsValue>;

    #[wasm_bindgen(thread_local_v2, js_namespace = globalThis, js_name = performance)]
    static PERFORMANCE: Performance;
    type Performance;
    #[wasm_bindgen(method)]
    fn now(this: &Performance) -> f64;
}

/// A field of an object the page made. The page's code may run here and throw, and wasm-bindgen gives a scene that was
/// borrowed while JavaScript threw through it back to nobody: every read is caught, and none converts.
fn field(of: &JsValue, key: &str) -> Result<JsValue, JsValue> {
    Reflect::get(of, &key.into())
}

/// A page's object as JSON.
fn json(of: &JsValue) -> Result<serde_json::Value, JsValue> {
    let text = JSON::stringify(of)?.as_string().unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| wrong(&format!("no JSON: {e}")))
}

fn number(of: &JsValue, key: &str) -> Result<f64, JsValue> {
    let v = field(of, key)?.as_f64().filter(|v| v.is_finite());
    v.ok_or_else(|| wrong(&format!("`{key}` must be a number")))
}

/// The page's clock in seconds.
fn seconds(now_ms: f64) -> Result<f64, JsValue> {
    if now_ms.is_finite() { Ok(now_ms / 1000.0) } else { Err(wrong("`nowMs` must be a number")) }
}

fn object(fields: &[(&str, JsValue)]) -> JsValue {
    let o = Object::new();
    for (key, value) in fields {
        // Setting a property of a new object can't fail.
        let _ = Reflect::set(&o, &(*key).into(), value);
    }
    o.into()
}

fn millis(ms: f64) -> Duration {
    Duration::try_from_secs_f64(ms / 1000.0).unwrap_or_default()
}

/// What can't wait for its turn: the canvas's size and color, and the picture on each glass by its number.
type Now = ((u32, u32), [f32; 3], [u32; 2]);

/// A picture on a glass: its number, which grows with every picture, and its frame's time.
#[derive(Clone, Copy, Default)]
struct Glass {
    number: u32,
    t_ns: Option<f64>,
}

/// The canvas a video frame goes by where the browser can't copy it to the GPU itself: one for each scene, kept at the
/// size of its last picture.
struct Relay {
    canvas: web_sys::OffscreenCanvas,
    paint: Paint,
}

impl Relay {
    fn new() -> Result<Relay, JsValue> {
        let canvas = web_sys::OffscreenCanvas::new(1, 1)?;
        // In main memory: a canvas on the graphics card can't be read by a WebGPU device that draws in software, and that
        // failure is only told later, with a black picture.
        let memory = object(&[("willReadFrequently", true.into())]);
        let paint: Paint =
            canvas.get_context_with_context_options("2d", &memory)?.ok_or_else(|| wrong("the browser has no 2D canvas"))?.unchecked_into();
        // Pixels are replaced, not laid over the last picture's.
        paint.set_composite("copy");
        Ok(Relay { canvas, paint })
    }

    /// The canvas with the part of `frame` at `x`, `y` on it, one pixel to one.
    fn draw(&self, frame: &web_sys::VideoFrame, (x, y): (u32, u32), (w, h): (u32, u32)) -> Result<web_sys::OffscreenCanvas, JsValue> {
        if (self.canvas.width(), self.canvas.height()) != (w, h) {
            self.canvas.set_width(w);
            self.canvas.set_height(h);
            // A new size resets it.
            self.paint.set_composite("copy");
        }
        let (x, y, w, h) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
        self.paint.draw_image(frame, x, y, w, h, 0.0, 0.0, w, h)?;
        Ok(self.canvas.clone())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        // Its pixels go now, not at a garbage collection.
        self.canvas.set_width(0);
        self.canvas.set_height(0);
    }
}

/// What a page's error says.
fn said(e: &JsValue) -> String {
    e.dyn_ref::<js_sys::Error>().map_or_else(|| format!("{e:?}"), |e| String::from(e.to_string()))
}

thread_local! {
    /// Which scene draws on a canvas, by the number of its `open`: a canvas has one WebGPU context, whose settings the
    /// next scene takes over and the earlier one must then leave alone.
    static CANVASES: RefCell<Vec<(web_sys::HtmlCanvasElement, u32)>> = const { RefCell::new(Vec::new()) };
    static OPENS: Cell<u32> = const { Cell::new(0) };
}

/// Whether scene `number` draws on `canvas`.
fn owns(canvas: &web_sys::HtmlCanvasElement, number: u32) -> bool {
    CANVASES.with_borrow(|all| all.iter().any(|(c, n)| c == canvas && *n == number))
}

fn taken() -> JsValue {
    wrong("another scene was opened on this canvas")
}

/// The last drawing.
#[derive(Clone, Copy)]
pub(crate) struct Drawn {
    pub look: Look,
    #[cfg(feature = "checks")]
    pub size: (u32, u32),
    /// Its pixels to one of the size that was asked for: below 1 past the largest texture.
    scale: f64,
}

/// A device drawn in 3D on a canvas. `free()` gives back everything it holds.
#[wasm_bindgen]
pub struct Scene {
    canvas: web_sys::HtmlCanvasElement,
    /// The number of its `open`.
    number: u32,
    on_flat: Function,
    stand: Stand,
    body: Arc<Body>,
    viewer: Viewer,
    names: [String; 2],
    /// The glasses: inner, outer.
    glasses: [Glass; 2],
    pub(crate) background: [f32; 3],
    pace: Pace<Look, Now>,
    relay: Option<Relay>,
    pub(crate) last: Option<Drawn>,
    draws: u32,
    /// Moved by hand since the last drawing, which then can't wait.
    touched: bool,
}

/// The scene's part on one device: gone with it.
struct Stand {
    shared: Rc<Shared>,
    listener: u32,
    view: Option<View>,
    canvas: web_sys::HtmlCanvasElement,
    number: u32,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

impl Stand {
    fn new(gpu: Gpu, (canvas, number): (&web_sys::HtmlCanvasElement, u32), body: Arc<Body>, on_flat: &Function) -> Result<Stand, JsValue> {
        let shared = gpu.0;
        if let Some(e) = shared.failed() {
            return Err(e);
        }
        // The scene asked for last has the canvas, whichever got its device first.
        if CANVASES.with_borrow(|all| all.iter().any(|(c, n)| c == canvas && *n > number)) {
            return Err(taken());
        }
        let refused = |m: String| Reason::GpuError.error(&m);
        let surface =
            shared.instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone())).map_err(|e| refused(format!("the canvas: {e}")))?;
        let format = surface.get_capabilities(&shared.adapter).formats.into_iter().find(|f| !f.is_srgb());
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: format.ok_or_else(|| refused("the canvas has no format".into()))?,
            color_space: Default::default(),
            // The first drawing brings the size.
            width: canvas.width().max(1),
            height: canvas.height().max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
        };
        surface.configure(&shared.device, &config);
        CANVASES.with_borrow_mut(|all| {
            all.retain(|(c, _)| c != canvas);
            all.push((canvas.clone(), number));
        });
        // A processor that stands in for a graphics card draws the small parts too slowly.
        let detail = if shared.software { Detail::Low } else { Detail::High };
        let view = View::new(shared.device.clone(), shared.queue.clone(), body, detail);
        let listener = shared.listen(on_flat.clone());
        Ok(Stand { shared, listener, view: Some(view), canvas: canvas.clone(), number, surface, config })
    }
}

impl Stand {
    /// Lets go of the canvas and frees what the scene has on the device.
    fn close(&mut self) {
        if let Some(v) = self.view.take() {
            self.shared.unlisten(self.listener);
            v.destroy();
            if owns(&self.canvas, self.number) {
                self.surface.unconfigure();
                CANVASES.with_borrow_mut(|all| all.retain(|(c, _)| *c != self.canvas));
            }
        }
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.close();
    }
}

#[wasm_bindgen]
impl Scene {
    /// The scene of the device that `info` describes (`core-web`'s `Recording.info()`) on `canvas`, every glass dark.
    /// Rejects with a `SceneError`. `onFlat` hears once that the device was lost or refused something later: free the
    /// scene, or give it another device with `useGpu`. Without `gpu` the scene has a device of its own; with it, it
    /// takes that handle (`gpu.share()` keeps one).
    ///
    /// A canvas shows one scene: the one opened last takes it over, and an earlier one, which is still to be freed,
    /// throws an `Error` when it draws. Where the earlier `open` is the one still under way, that rejects with it.
    pub async fn open(
        canvas: web_sys::HtmlCanvasElement,
        info: String,
        #[wasm_bindgen(js_name = onFlat, unchecked_param_type = "(e: SceneError) => void")] on_flat: Function,
        gpu: Option<Gpu>,
    ) -> Result<Scene, JsValue> {
        let number = OPENS.get().wrapping_add(1);
        OPENS.set(number);
        // Asked first: a device without a body needs no GPU.
        let device = Device::read(&info).unwrap_or_default();
        let body = device.body().ok_or_else(|| Reason::NoBody.error(&format!("There is no 3D model of {}.", device.name)))?;
        let gpu = match gpu {
            Some(gpu) => gpu,
            None => Gpu::open().await?,
        };
        // What the GPU refuses of the scene's shaders, pipelines and buffers is told here, before a first drawing.
        let scopes = Scopes::open(&gpu.0.device);
        let stand = Stand::new(gpu, (&canvas, number), body.clone(), &on_flat);
        let refused = scopes.close().await;
        let stand = stand?;
        if let Some(e) = stand.shared.failed() {
            return Err(e);
        }
        refused.map_err(|e| Reason::GpuError.error(&format!("the scene: {e}")))?;
        let mesh = stand.view.as_ref().map(|v| v.mesh().clone()).ok_or_else(|| wrong("the scene is closed"))?;
        Ok(Scene {
            viewer: Viewer::new(body.clone(), mesh),
            body,
            canvas,
            number,
            on_flat,
            stand,
            names: [device.id, device.name],
            glasses: Default::default(),
            background: [0.0; 3],
            pace: Pace::default(),
            relay: None,
            last: None,
            draws: 0,
            touched: false,
        })
    }

    /// Goes on after `rest`, or with another device after the old one was lost: the camera and the color stay, and every glass is dark
    /// until it gets its picture again (`pictureOf` says none). Throws a `SceneError`, and the scene then draws nothing
    /// until a call with a working device.
    #[wasm_bindgen(js_name = useGpu)]
    pub fn use_gpu(&mut self, gpu: Gpu) -> Result<(), JsValue> {
        // First: the canvas has one context, and the old one's end would take the new one's settings.
        self.stand.close();
        self.stand = Stand::new(gpu, (&self.canvas, self.number), self.body.clone(), &self.on_flat)?;
        for g in &mut self.glasses {
            g.t_ns = None;
        }
        self.pace.forget();
        self.last = None;
        Ok(())
    }

    /// Gives back what the scene has on the GPU, for a page that doesn't show it now. The camera and the color stay, and
    /// `useGpu` goes on with them; until then the scene draws nothing. Of the device it keeps a handle.
    pub fn rest(&mut self) {
        self.stand.close();
        self.last = None;
    }

    pub(crate) fn view(&self) -> Result<&View, JsValue> {
        self.stand.view.as_ref().ok_or_else(|| wrong("the scene is closed"))
    }

    fn view_mut(&mut self) -> Result<&mut View, JsValue> {
        self.stand.view.as_mut().ok_or_else(|| wrong("the scene is closed"))
    }

    fn display(&self, called: &str) -> Result<Display, JsValue> {
        let body = self.view()?.body();
        device::display(body, called).ok_or_else(|| wrong(&format!("{} has no `{called}` display", body.name)))
    }

    /// The id of the body drawn: a row of simee's table, or one made for the screen.
    #[wasm_bindgen(getter)]
    pub fn body(&self) -> Result<String, JsValue> {
        Ok(self.view()?.body().id.clone())
    }

    #[wasm_bindgen(getter, unchecked_return_type = "SceneDisplay[]")]
    pub fn displays(&self) -> Result<Array, JsValue> {
        Ok(self.view()?.body().screens.iter().map(|s| JsValue::from(device::name(s.display))).collect())
    }

    // ----- the glasses

    /// Puts the frame of time `tNs` on `display`'s glass, or `rect` of it in the frame's pixels. The browser copies it
    /// to the GPU before this returns, so the caller may close it then; where it can't copy a `VideoFrame`, the frame goes
    /// by a 2D canvas (`stats().copies` says so). Throws an `Error` for a frame that can't be
    /// read (it is closed), and the glass is then dark.
    #[wasm_bindgen(js_name = setPicture)]
    pub fn set_picture(
        &mut self,
        #[wasm_bindgen(unchecked_param_type = "SceneDisplay")] display: &str,
        source: &Source,
        #[wasm_bindgen(js_name = tNs)] t_ns: f64,
        rect: Option<Rect>,
    ) -> Result<(), JsValue> {
        if let Some(e) = self.stand.shared.failed() {
            return Err(e);
        }
        if !t_ns.is_finite() {
            return Err(wrong("`tNs` must be a number"));
        }
        let on = self.display(display)?;
        let (source, whole) = if let Some(v) = source.dyn_ref::<web_sys::VideoFrame>() {
            (wgpu::ExternalImageSource::VideoFrame(Clone::clone(v)), (v.display_width(), v.display_height()))
        } else if let Some(b) = source.dyn_ref::<web_sys::ImageBitmap>() {
            (wgpu::ExternalImageSource::ImageBitmap(b.clone()), (b.width(), b.height()))
        } else if let Some(c) = source.dyn_ref::<web_sys::OffscreenCanvas>() {
            (wgpu::ExternalImageSource::OffscreenCanvas(c.clone()), (c.width(), c.height()))
        } else {
            return Err(wrong("a picture is a VideoFrame, an ImageBitmap or an OffscreenCanvas"));
        };
        let (at, size) = match rect {
            // Within the frame: the browser refuses a copy past its edge.
            Some(r) => {
                let side = |key| number(&r, key).map(|v| v as u32);
                let (x, y) = (side("x")?.min(whole.0), side("y")?.min(whole.1));
                ((x, y), (side("width")?.min(whole.0 - x), side("height")?.min(whole.1 - y)))
            }
            None => ((0, 0), whole),
        };
        let glass = usize::from(on == Display::Outer);
        self.glasses[glass] = Glass { number: self.glasses[glass].number.wrapping_add(1), t_ns: None };
        let Stand { view, shared, .. } = &mut self.stand;
        let relay = &mut self.relay;
        let copy = |queue: &wgpu::Queue, texture: &wgpu::Texture, source, (x, y): (u32, u32)| {
            queue.try_copy_external_image_to_texture(
                &wgpu::CopyExternalImageSourceInfo { source, origin: wgpu::Origin2d { x, y }, flip_y: false },
                wgpu::CopyExternalImageDestInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                    color_space: wgpu::PredefinedColorSpace::Srgb,
                    premultiplied_alpha: false,
                },
                wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            )
        };
        view.as_mut()
            .ok_or_else(|| wrong("the scene is closed"))?
            .write(on, size, |queue, texture| {
                let wgpu::ExternalImageSource::VideoFrame(frame) = &source else { return copy(queue, texture, source, at) };
                // A decoder's frame may lie on the graphics card. A device that draws in software then takes the copy and
                // fails at it later, when nobody can try another way.
                let decoded = || {
                    let format = field(frame, "format").ok().and_then(|f| f.as_string());
                    // RGBA, RGBX, BGRA or BGRX is a page's own.
                    !format.is_some_and(|f| f.starts_with(['R', 'B']))
                };
                let refused = if shared.by_canvas.get() || (shared.software && decoded()) {
                    None
                } else {
                    match copy(queue, texture, wgpu::ExternalImageSource::VideoFrame(Clone::clone(frame)), at) {
                        Ok(()) => return Ok(()),
                        Err(e) => Some(e),
                    }
                };
                // Chrome without a graphics card, for one, can't copy a video frame, but can draw it on a 2D canvas.
                let drawn = match relay {
                    Some(r) => r.draw(frame, at, size),
                    None => Relay::new().and_then(|r| relay.insert(r).draw(frame, at, size)),
                };
                let copied =
                    drawn.map_err(|e| said(&e)).and_then(|c| copy(queue, texture, wgpu::ExternalImageSource::OffscreenCanvas(c), (0, 0)));
                match (copied, refused) {
                    // Remembered, so the next picture doesn't fail first. A frame that goes neither way says nothing of the device.
                    (Ok(()), _) => {
                        shared.by_canvas.set(true);
                        Ok(())
                    }
                    (Err(_), Some(first)) => Err(first),
                    (Err(e), None) => Err(e),
                }
            })
            .map_err(|e| wrong(&format!("the picture can't be shown: {e}")))?;
        self.glasses[glass].t_ns = Some(t_ns);
        Ok(())
    }

    /// Takes the picture off a glass: the display has shown nothing yet at this time.
    pub fn darken(&mut self, #[wasm_bindgen(unchecked_param_type = "SceneDisplay")] display: &str) -> Result<(), JsValue> {
        let on = self.display(display)?;
        self.view_mut()?.darken(on);
        let glass = &mut self.glasses[usize::from(on == Display::Outer)];
        *glass = Glass { number: glass.number.wrapping_add(1), t_ns: None };
        Ok(())
    }

    /// The time of the frame on a glass, as `setPicture` was given it; undefined when it is dark. Compare it with the
    /// frame the recording has there at the playhead, and set that one where they differ: a frame dropped while playing
    /// otherwise stays missing on the glass that went out of use.
    #[wasm_bindgen(js_name = pictureOf)]
    pub fn picture_of(&self, #[wasm_bindgen(unchecked_param_type = "SceneDisplay")] display: &str) -> Result<Option<f64>, JsValue> {
        Ok(self.glasses[usize::from(self.display(display)? == Display::Outer)].t_ns)
    }

    /// The color behind the device: red, green and blue, 0 to 255.
    #[wasm_bindgen(js_name = setBackground)]
    pub fn set_background(&mut self, red: u8, green: u8, blue: u8) -> Result<(), JsValue> {
        self.background = [red, green, blue].map(|v| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        });
        Ok(())
    }

    // ----- drawing

    /// Draws the device as it is at a time, if the canvas doesn't show that already. Throws a `SceneError` when the
    /// GPU can't draw any more.
    #[wasm_bindgen(unchecked_return_type = "Drew")]
    pub fn draw(&mut self, at: &DrawAt) -> Result<String, JsValue> {
        if let Some(e) = self.stand.shared.failed() {
            return Err(e);
        }
        if !owns(&self.canvas, self.number) {
            return Err(taken());
        }
        let (width, height) = (number(at, "width")?, number(at, "height")?);
        let (t_ns, now_ms) = (number(at, "tNs")?, number(at, "nowMs")?);
        let now_s = now_ms / 1000.0;
        let live = self.display(&field(at, "live")?.as_string().unwrap_or_default())?;
        let angle = field(at, "hinge")?.as_f64().filter(|h| h.is_finite());
        let held = Held { angle, on: field(at, "on")?.as_bool().unwrap_or(true) };
        let playing = field(at, "playing")?.is_truthy();
        let Some((size, scale)) = fit(width, height, self.stand.shared.device.limits().max_texture_dimension_2d) else {
            return Ok("same".into());
        };
        // A page that sets the canvas's own size clears it.
        if self.last.is_some() && (self.canvas.width(), self.canvas.height()) != (self.stand.config.width, self.stand.config.height) {
            self.pace.forget();
        }
        let Stand { view, surface, config, shared, .. } = &mut self.stand;
        let view = view.as_mut().ok_or_else(|| wrong("the scene is closed"))?;
        let recorded = held.hinge(view.body(), None);
        let placed = view.placed(live, recorded).ok_or_else(|| wrong("the device has no screen"))?;
        let slot = (size.0 as f32, size.1 as f32);
        let pose = self.viewer.at(&At { time_ns: t_ns.max(0.0).round() as u64, now_s, live: placed, recorded, size: slot });
        let look = Look { live, hinge: held.hinge(view.body(), pose.hinge), on: held.on, pose };
        let now: Now = (size, self.background, self.glasses.map(|g| g.number));
        let by_hand = self.touched || self.viewer.moving(now_s);
        match self.pace.ask(&look, &now, now_ms, by_hand || !playing) {
            Answer::Same => return Ok("same".into()),
            Answer::Wait => return Ok("wait".into()),
            Answer::Drawn => {}
        }
        let clock = || millis(PERFORMANCE.with(Performance::now));
        let began = environment::frame_begin(clock());
        (config.width, config.height) = size;
        // It only sets the canvas's size where that is all that changed, and nothing where nothing did.
        surface.configure(&shared.device, config);
        let refused = |m: &str| Reason::GpuError.error(m);
        let mut texture = surface.get_current_texture();
        if matches!(texture, wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated) {
            // Someone else took the canvas's settings away.
            surface.configure(&shared.device, config);
            texture = surface.get_current_texture();
        }
        let texture = match texture {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => return Err(refused(&format!("the canvas gives no texture: {other:?}"))),
        };
        view.background = self.background;
        let target = texture.texture.create_view(&Default::default());
        view.draw(&target, config.format, size, &look).map_err(|e| refused(&e))?;
        texture.present();
        // The governor hears the cost and changes nothing: a drawing depends on its inputs, not on how fast it was.
        environment::frame_end(began, clock(), Metering { govern: false, drawn: None });
        self.pace.drew(look, now, now_ms);
        self.last = Some(Drawn {
            look,
            #[cfg(feature = "checks")]
            size,
            scale,
        });
        self.touched = false;
        self.draws = self.draws.wrapping_add(1);
        Ok("drawn".into())
    }

    /// Whether the camera is on its way by itself at `nowMs`: draw again in the next animation frame.
    pub fn moving(&self, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> bool {
        self.viewer.moving(now_ms / 1000.0)
    }

    /// The display that the last drawing has at a point of the canvas (device pixels from its top left, in the size
    /// `draw` was given) and where on its upright picture, 0 to 1 from its top left; undefined beside the screens and where another part hides them.
    #[wasm_bindgen(unchecked_return_type = "{ display: SceneDisplay; u: number; v: number } | undefined")]
    pub fn pick(&self, x: f64, y: f64) -> Result<JsValue, JsValue> {
        let scale = self.last.map_or(1.0, |d| d.scale);
        let hit = self.view()?.pick([x, y].map(|v| (v * scale) as f32));
        Ok(hit.map_or(JsValue::UNDEFINED, |(d, [u, v])| object(&[("display", device::name(d).into()), ("u", u.into()), ("v", v.into())])))
    }

    /// The way back from `pick`: `uvs` is `u` and `v` of one place after another on `display`'s picture, and the answer `x`
    /// and `y` for each, on the canvas as `pick` takes them; NaN for one that isn't in sight in the last drawing.
    pub fn places(&self, #[wasm_bindgen(unchecked_param_type = "SceneDisplay")] display: &str, uvs: &[f32]) -> Result<Vec<f32>, JsValue> {
        let on = self.display(display)?;
        let scale = self.last.map_or(1.0, |d| d.scale) as f32;
        let places = self.view()?.places(on, uvs.as_chunks().0);
        Ok(places.into_iter().flat_map(|p| p.map_or([f32::NAN; 2], |p| p.map(|c| c / scale))).collect())
    }

    // ----- the camera

    /// `auto`, `free`, or a script. A script's hinge steps set off from the recording's angle, which `hingeAt` gives:
    /// it is called now, once for each step. Returns what of the script isn't drawn (`step 3: …`), and throws an
    /// `Error` that says what is wrong with it.
    #[wasm_bindgen(js_name = setCamera)]
    pub fn set_camera(
        &mut self,
        mode: &Camera,
        #[wasm_bindgen(js_name = nowMs)] now_ms: f64,
        #[wasm_bindgen(js_name = hingeAt)] hinge_at: Option<HingeAt>,
    ) -> Result<Vec<String>, JsValue> {
        let now_s = seconds(now_ms)?;
        match mode.as_string().as_deref() {
            Some("auto") => self.viewer.auto(now_s),
            Some("free") => self.viewer.free(now_s),
            Some(other) => return Err(wrong(&format!("the camera is `auto`, `free` or a script, not `{other}`"))),
            None => {
                let script = json(mode)?;
                let body = self.body.clone();
                let hinge_at: Option<Function> = hinge_at.map(|f| f.unchecked_into());
                let recorded = |ms: u64| {
                    let angle = hinge_at.as_ref()?.call1(&JsValue::NULL, &(ms as f64 * 1e6).into()).ok()?.as_f64()?;
                    Held { angle: Some(angle), on: true }.hinge(&body, None)
                };
                let names = self.names.each_ref().map(String::as_str);
                let script = Script::read(&script, &body, &names, recorded).map_err(|e| wrong(&e))?;
                let skipped = script.skipped().to_vec();
                self.viewer.script(script, now_s);
                return Ok(skipped);
            }
        }
        Ok(Vec::new())
    }

    /// Turns to a camera by its fields, as `scene_set` names them. `zoom` and the pans are what `camera` says once it is
    /// there; what is left out stays. Throws an `Error` that says what is wrong.
    pub fn place(
        &mut self,
        #[wasm_bindgen(unchecked_param_type = "ScenePlace")] to: &JsValue,
        #[wasm_bindgen(js_name = nowMs)] now_ms: f64,
    ) -> Result<(), JsValue> {
        let now_s = seconds(now_ms)?;
        self.viewer.set(&json(to)?, now_s).map_err(|e| wrong(&format!("the camera: {e}")))?;
        self.touched = true;
        Ok(())
    }

    /// Less motion: see `prefers-reduced-motion`.
    #[wasm_bindgen(js_name = setReducedMotion)]
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.viewer.set_still(reduced);
    }

    #[wasm_bindgen(getter, unchecked_return_type = "\"auto\" | \"free\" | \"script\"")]
    pub fn mode(&self) -> String {
        let mode = match self.viewer.mode() {
            Mode::Auto => "auto",
            Mode::Free => "free",
            Mode::Script => "script",
        };
        mode.into()
    }

    /// Where the camera was in the last drawing; undefined before the first.
    #[wasm_bindgen(getter, unchecked_return_type = "SceneCamera | undefined")]
    pub fn camera(&self) -> JsValue {
        self.last.map(|d| d.look.pose.camera).map_or(JsValue::UNDEFINED, |c| {
            let fields =
                [("yaw", c.yaw.to_degrees()), ("pitch", c.pitch.to_degrees()), ("zoom", c.zoom), ("panX", c.pan[0]), ("panY", c.pan[1])];
            object(&fields.map(|(k, v)| (k, v.into())))
        })
    }

    /// Turns the device with a drag of `dx`, `dy` CSS pixels. This and the three below make the camera `free`.
    pub fn orbit(&mut self, dx: f32, dy: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> Result<(), JsValue> {
        self.viewer.orbit(dx, dy, seconds(now_ms)?);
        self.touched = true;
        Ok(())
    }

    /// Moves the device with a drag, on a canvas of `width` by `height` in the same unit.
    pub fn pan(&mut self, dx: f32, dy: f32, width: f32, height: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> Result<(), JsValue> {
        self.viewer.pan(dx, dy, [width, height], seconds(now_ms)?);
        self.touched = true;
        Ok(())
    }

    /// Zooms in by `stops` (1 is twice as large), or out below 0.
    pub fn zoom(&mut self, stops: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> Result<(), JsValue> {
        self.viewer.zoom(stops, seconds(now_ms)?);
        self.touched = true;
        Ok(())
    }

    /// Turns to a saved view: `three_quarter`, `front`, `side`, `back` or `face`.
    pub fn look(&mut self, view: &str, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> Result<(), JsValue> {
        let view = Preset::parse(view).ok_or_else(|| wrong(&format!("there is no view `{view}`")))?;
        self.viewer.look(view, seconds(now_ms)?);
        self.touched = true;
        Ok(())
    }

    #[wasm_bindgen(unchecked_return_type = "SceneStats")]
    pub fn stats(&self) -> Result<JsValue, JsValue> {
        let c = environment::costs();
        let ms = |v: Option<f32>| v.map_or(JsValue::UNDEFINED, JsValue::from);
        Ok(object(&[
            ("draws", self.draws.into()),
            ("cpuMs", ms(c.cpu.map(|r| r.avg_ms))),
            ("frameMs", ms(c.frames.map(|r| r.avg_ms))),
            ("frameP95Ms", ms(c.frames.map(|r| r.p95_ms))),
            ("copies", if self.stand.shared.by_canvas.get() { "canvas" } else { "direct" }.into()),
            ("gpuBytes", (self.view()?.gpu_bytes() as f64).into()),
        ]))
    }
}
