//! What JavaScript calls: a scene on a canvas.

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
use crate::pace::{Answer, Pace};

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
  /** What this scene's textures and buffers take, reckoned from their sizes. */
  gpuBytes: number;
}
"#;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "DrawAt")]
    pub type DrawAt;
    #[wasm_bindgen(method, getter, structural, js_name = tNs)]
    fn t_ns(this: &DrawAt) -> f64;
    #[wasm_bindgen(method, getter, structural, js_name = nowMs)]
    fn now_ms(this: &DrawAt) -> f64;
    #[wasm_bindgen(method, getter, structural)]
    fn width(this: &DrawAt) -> f64;
    #[wasm_bindgen(method, getter, structural)]
    fn height(this: &DrawAt) -> f64;
    #[wasm_bindgen(method, getter, structural)]
    fn live(this: &DrawAt) -> Option<String>;
    #[wasm_bindgen(method, getter, structural)]
    fn hinge(this: &DrawAt) -> Option<f64>;
    #[wasm_bindgen(method, getter, structural)]
    fn on(this: &DrawAt) -> Option<bool>;
    #[wasm_bindgen(method, getter, structural)]
    fn playing(this: &DrawAt) -> bool;

    #[wasm_bindgen(typescript_type = "VideoFrame | ImageBitmap | OffscreenCanvas")]
    pub type Source;
    #[wasm_bindgen(typescript_type = "{ x: number; y: number; width: number; height: number }")]
    pub type Rect;
    #[wasm_bindgen(method, getter, structural)]
    fn x(this: &Rect) -> f64;
    #[wasm_bindgen(method, getter, structural)]
    fn y(this: &Rect) -> f64;
    #[wasm_bindgen(method, getter, structural, js_name = width)]
    fn rect_width(this: &Rect) -> f64;
    #[wasm_bindgen(method, getter, structural, js_name = height)]
    fn rect_height(this: &Rect) -> f64;

    #[wasm_bindgen(typescript_type = "\"auto\" | \"free\" | SceneScript")]
    pub type Camera;
    #[wasm_bindgen(typescript_type = "(tNs: number) => number | undefined")]
    pub type HingeAt;

    #[wasm_bindgen(thread_local_v2, js_namespace = globalThis, js_name = performance)]
    static PERFORMANCE: Performance;
    type Performance;
    #[wasm_bindgen(method)]
    fn now(this: &Performance) -> f64;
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

/// A device drawn in 3D on a canvas. `free()` gives back everything it holds.
#[wasm_bindgen]
pub struct Scene {
    canvas: web_sys::HtmlCanvasElement,
    on_flat: Function,
    stand: Stand,
    body: Arc<Body>,
    viewer: Viewer,
    names: [String; 2],
    /// The glasses: inner, outer.
    glasses: [Glass; 2],
    pub(crate) background: [f32; 3],
    pace: Pace<Look, Now>,
    /// What was last drawn: where a pick looks.
    pub(crate) last: Option<(Look, (u32, u32))>,
    draws: u32,
    /// Moved by hand since the last drawing, which then can't wait.
    touched: bool,
}

/// The scene's part on one device: gone with it.
struct Stand {
    shared: Rc<Shared>,
    listener: u32,
    view: Option<View>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

impl Stand {
    fn new(gpu: Gpu, canvas: &web_sys::HtmlCanvasElement, body: Arc<Body>, on_flat: &Function) -> Result<Stand, JsValue> {
        let shared = gpu.0;
        if let Some(e) = shared.failed() {
            return Err(e);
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
        // A processor that stands in for a graphics card draws the small parts too slowly.
        let software = shared.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        let detail = if software { Detail::Low } else { Detail::High };
        let view = View::new(shared.device.clone(), shared.queue.clone(), body, detail);
        let listener = shared.listen(on_flat.clone());
        Ok(Stand { shared, listener, view: Some(view), surface, config })
    }
}

impl Stand {
    /// Lets go of the canvas and frees what the scene has on the device.
    fn close(&mut self) {
        if let Some(v) = self.view.take() {
            self.shared.unlisten(self.listener);
            v.destroy();
            self.surface.unconfigure();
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
    pub async fn open(
        canvas: web_sys::HtmlCanvasElement,
        info: String,
        #[wasm_bindgen(js_name = onFlat, unchecked_param_type = "(e: SceneError) => void")] on_flat: Function,
        gpu: Option<Gpu>,
    ) -> Result<Scene, JsValue> {
        // Asked first: a device without a body needs no GPU.
        let device = Device::read(&info).unwrap_or_default();
        let body = device.body().ok_or_else(|| Reason::NoBody.error(&format!("There is no 3D model of {}.", device.name)))?;
        let gpu = match gpu {
            Some(gpu) => gpu,
            None => Gpu::open().await?,
        };
        // What the GPU refuses of the scene's shaders, pipelines and buffers is told here, before a first drawing.
        let scopes = Scopes::open(&gpu.0.device);
        let stand = Stand::new(gpu, &canvas, body.clone(), &on_flat);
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
            on_flat,
            stand,
            names: [device.id, device.name],
            glasses: Default::default(),
            background: [0.0; 3],
            pace: Pace::default(),
            last: None,
            draws: 0,
            touched: false,
        })
    }

    /// Goes on with another device, after the old one was lost: the camera and the color stay, and every glass is dark
    /// until it gets its picture again (`pictureOf` says none). Throws a `SceneError`, and the scene then draws nothing
    /// until a call with a working device.
    #[wasm_bindgen(js_name = useGpu)]
    pub fn use_gpu(&mut self, gpu: Gpu) -> Result<(), JsValue> {
        // First: the canvas has one context, and the old one's end would take the new one's settings.
        self.stand.close();
        self.stand = Stand::new(gpu, &self.canvas, self.body.clone(), &self.on_flat)?;
        for g in &mut self.glasses {
            g.t_ns = None;
        }
        self.pace.forget();
        Ok(())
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
    /// to the GPU before this returns, so the caller may close it then. Throws an `Error` for a frame that can't be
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
                let (x, y) = ((r.x() as u32).min(whole.0), (r.y() as u32).min(whole.1));
                ((x, y), ((r.rect_width() as u32).min(whole.0 - x), (r.rect_height() as u32).min(whole.1 - y)))
            }
            None => ((0, 0), whole),
        };
        let glass = usize::from(on == Display::Outer);
        self.glasses[glass] = Glass { number: self.glasses[glass].number.wrapping_add(1), t_ns: None };
        self.view_mut()?
            .write(on, size, |queue, texture| {
                queue.try_copy_external_image_to_texture(
                    &wgpu::CopyExternalImageSourceInfo { source, origin: wgpu::Origin2d { x: at.0, y: at.1 }, flip_y: false },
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
        let max = self.stand.shared.device.limits().max_texture_dimension_2d;
        let size = (at.width().round() as u32, at.height().round() as u32);
        if size.0 == 0 || size.1 == 0 {
            return Ok("same".into());
        }
        let size = (size.0.min(max), size.1.min(max));
        let (now_ms, now_s) = (at.now_ms(), at.now_ms() / 1000.0);
        let live = self.display(&at.live().unwrap_or_default())?;
        let held = Held { angle: at.hinge().filter(|h| h.is_finite()), on: at.on().unwrap_or(true) };
        let Stand { view, surface, config, shared, .. } = &mut self.stand;
        let view = view.as_mut().ok_or_else(|| wrong("the scene is closed"))?;
        let recorded = held.hinge(view.body(), None);
        let placed = view.placed(live, recorded).ok_or_else(|| wrong("the device has no screen"))?;
        let slot = (size.0 as f32, size.1 as f32);
        let pose = self.viewer.at(&At { time_s: at.t_ns() / 1e9, now_s, live: placed, recorded, size: slot });
        let look = Look { live, hinge: held.hinge(view.body(), pose.hinge), on: held.on, pose };
        let now: Now = (size, self.background, self.glasses.map(|g| g.number));
        let by_hand = self.touched || self.viewer.moving(now_s);
        match self.pace.ask(&look, &now, now_ms, by_hand || !at.playing()) {
            Answer::Same => return Ok("same".into()),
            Answer::Wait => return Ok("wait".into()),
            Answer::Drawn => {}
        }
        let clock = || millis(PERFORMANCE.with(Performance::now));
        let began = environment::frame_begin(clock());
        if (config.width, config.height) != size {
            (config.width, config.height) = size;
            surface.configure(&shared.device, config);
        }
        let refused = |m: &str| Reason::GpuError.error(m);
        let texture = match surface.get_current_texture() {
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
        self.last = Some((look, size));
        self.touched = false;
        self.draws = self.draws.wrapping_add(1);
        Ok("drawn".into())
    }

    /// Whether the camera is on its way by itself at `nowMs`: draw again in the next animation frame.
    pub fn moving(&self, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> bool {
        self.viewer.moving(now_ms / 1000.0)
    }

    /// The display drawn at a point of the canvas (device pixels from its top left) and where on its upright picture,
    /// 0 to 1 from its top left; undefined beside the screens and where another part hides them.
    #[wasm_bindgen(unchecked_return_type = "{ display: SceneDisplay; u: number; v: number } | undefined")]
    pub fn pick(&self, x: f32, y: f32) -> Result<JsValue, JsValue> {
        let hit = match &self.last {
            Some((look, size)) => self.view()?.pick(look, *size, [x, y]),
            None => None,
        };
        Ok(hit.map_or(JsValue::UNDEFINED, |(d, [u, v])| object(&[("display", device::name(d).into()), ("u", u.into()), ("v", v.into())])))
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
        let now_s = now_ms / 1000.0;
        match mode.as_string().as_deref() {
            Some("auto") => self.viewer.auto(now_s),
            Some("free") => self.viewer.free(now_s),
            Some(other) => return Err(wrong(&format!("the camera is `auto`, `free` or a script, not `{other}`"))),
            None => {
                let json = JSON::stringify(mode)?.as_string().unwrap_or_default();
                let script = serde_json::from_str(&json).map_err(|e| wrong(&format!("script: {e}")))?;
                let body = self.view()?.body().clone();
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
        self.viewer.camera().map_or(JsValue::UNDEFINED, |c| {
            let fields =
                [("yaw", c.yaw.to_degrees()), ("pitch", c.pitch.to_degrees()), ("zoom", c.zoom), ("panX", c.pan[0]), ("panY", c.pan[1])];
            object(&fields.map(|(k, v)| (k, v.into())))
        })
    }

    /// Turns the device with a drag of `dx`, `dy` CSS pixels. This and the three below make the camera `free`.
    pub fn orbit(&mut self, dx: f32, dy: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) {
        self.touched = true;
        self.viewer.orbit(dx, dy, now_ms / 1000.0);
    }

    /// Moves the device with a drag, on a canvas of `width` by `height` in the same unit.
    pub fn pan(&mut self, dx: f32, dy: f32, width: f32, height: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) {
        self.touched = true;
        self.viewer.pan(dx, dy, [width, height], now_ms / 1000.0);
    }

    /// Zooms in by `stops` (1 is twice as large), or out below 0.
    pub fn zoom(&mut self, stops: f32, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) {
        self.touched = true;
        self.viewer.zoom(stops, now_ms / 1000.0);
    }

    /// Turns to a saved view: `three_quarter`, `front`, `side`, `back` or `face`.
    pub fn look(&mut self, view: &str, #[wasm_bindgen(js_name = nowMs)] now_ms: f64) -> Result<(), JsValue> {
        let view = Preset::parse(view).ok_or_else(|| wrong(&format!("there is no view `{view}`")))?;
        self.touched = true;
        self.viewer.look(view, now_ms / 1000.0);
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
            ("gpuBytes", (self.view()?.gpu_bytes() as f64).into()),
        ]))
    }
}
