//! The `highlight` method's shapes over the main window's screen (#2525, #3494). The method keeps a
//! device's shapes in a file ([`sim_core::highlight_store`]); [`poll`] reads the selected device's,
//! drops them at their end and draws them with the rasterizer screenshots and streams use
//! ([`sim_core::highlight`]), so a shape looks the same in all of them. [`layer`] lays that picture
//! over the screen, inert: it is never in the device's frames.
//!
//! The boxes are in the pixels of the upright screen, as `observe` and `screenshot` give them, so a
//! turned device's need no turning here. A still screen polls nothing, so a thread looks at the
//! folder's modification time while the window is visible and wakes the window when it changed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use rune::{El, Pixels, SurfaceFit, Tx, Waker, el};
use sim_core::highlight::{self, Bounds, Canvas, Order, Shape};
use sim_core::highlight_store::{RECHECK_MS, Store, Watcher, now_ms};

use crate::State;

/// The layer's key.
pub const KEY: &str = "highlights";
/// How often the thread looks at the folder: a new shape shows within it on a still screen.
const LOOK: Duration = Duration::from_millis(250);
/// Drawn pixels per point of the screen's view, up to the device's own size.
const SCALE: f32 = 2.0;

/// What the picture shows: the shapes, the screen they are measured on, and its own size.
#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    shapes: Vec<Shape>,
    screen: (u32, u32),
    size: (u32, u32),
}

/// The selected device's shapes and their picture.
#[derive(Default)]
pub struct Highlights {
    watcher: Option<(String, Watcher)>,
    /// A headless scene's shapes, in the file's place.
    scene: Option<Vec<Shape>>,
    drawn: Option<(Drawn, Pixels)>,
    /// Set by the thread when the folder changed.
    changed: Arc<AtomicBool>,
    hidden: Arc<AtomicBool>,
}

impl Highlights {
    /// Starts the thread that wakes the window for a new, changed or cleared highlight.
    pub fn start(&self, waker: Waker) {
        let Some(dir) = store().map(|s| s.dir().to_path_buf()) else { return };
        let (changed, hidden) = (self.changed.clone(), self.hidden.clone());
        let look = move || {
            let mut last: Option<SystemTime> = None;
            loop {
                std::thread::sleep(LOOK);
                if hidden.load(Ordering::Relaxed) {
                    continue;
                }
                // Each write renames a file into the folder and each end removes one.
                let now = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
                if now != last {
                    last = now;
                    changed.store(true, Ordering::Release);
                    waker();
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("simee-highlights".into()).spawn(look) {
            dlog!("simee-desktop: highlights: {e}");
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.hidden.store(!visible, Ordering::Relaxed);
    }

    /// Reads `device`'s shapes at `now_ms` and draws them for a view of `points` on a screen of
    /// `screen` pixels, when either changed. Returns whether the picture changed, and the
    /// milliseconds until the shapes end.
    fn update(&mut self, device: Option<&str>, now_ms: u64, screen: (u32, u32), points: (f32, f32)) -> (bool, Option<u64>) {
        if self.watcher.as_ref().map(|(d, _)| d.as_str()) != device {
            self.watcher = device.and_then(|d| Some((d.to_owned(), Watcher::new(store()?, d))));
        }
        let (shapes, ends) = match (&self.scene, &mut self.watcher) {
            (Some(shapes), _) => (shapes.clone(), None),
            (None, Some((_, w))) => (w.shapes(now_ms).to_vec(), w.expires_in_ms(now_ms)),
            (None, None) => (Vec::new(), None),
        };
        let want = (!shapes.is_empty() && screen.0 > 0 && screen.1 > 0).then(|| Drawn { shapes, screen, size: size(screen, points) });
        if self.drawn.as_ref().map(|(d, _)| d) == want.as_ref() {
            return (false, ends);
        }
        self.drawn = want.and_then(|d| picture(&d).map(|p| (d, p)));
        (true, ends)
    }
}

fn store() -> Option<Store> {
    crate::state_dir::get().map(|dir| Store::at(dir.join("highlight")))
}

/// The picture's size: the view's at [`SCALE`], never above the screen's own; the screen's until
/// the view is laid out.
fn size(screen: (u32, u32), points: (f32, f32)) -> (u32, u32) {
    let side = |own: u32, points: f32| if points > 0.0 { ((points * SCALE).round() as u32).clamp(1, own) } else { own };
    (side(screen.0, points.0), side(screen.1, points.1))
}

/// The shapes on a clear picture; `None` when they can't be drawn.
fn picture(d: &Drawn) -> Option<Pixels> {
    let (width, height) = d.size;
    let mut pixels = vec![0; highlight::canvas_len(width, height).ok()?];
    let mut canvas = Canvas { width, height, pixels: &mut pixels, order: Order::Rgba };
    highlight::draw_on_device(&mut canvas, &d.shapes, 1.0, d.screen).ok()?;
    // Blending over clear pixels leaves the colors multiplied by their alpha; Rune takes them straight.
    for px in pixels.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Pixels::from_rgba(width, height, pixels))
}

/// Every poll: the selected device's shapes, and a wake for their end. Returns whether what is
/// drawn changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if s.highlights.changed.swap(false, Ordering::Acquire) {
        // The watcher may have looked a moment before the change and not look again this soon.
        tx.wake_after(Duration::from_millis(RECHECK_MS + 5));
    }
    // A head unit in the screen's place is another screen: the phone's shapes don't lie over it.
    let on_screen = s.live.is_some() || s.screen.is_some() || s.offline_screen;
    let device = s.selected.clone().filter(|_| on_screen && s.car_view().is_none());
    let (screen, points) = (s.screen_size(), s.screen_points);
    let (changed, ends) = s.highlights.update(device.as_deref(), now_ms(), screen, points);
    if let Some(ms) = ends {
        tx.wake_after(Duration::from_millis(ms + 1));
    }
    changed
}

/// The shapes over the screen element.
pub fn layer(device: El, s: &State) -> El {
    match &s.highlights.drawn {
        Some((_, pixels)) => device.child(
            el().key(KEY).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).pixels_fit(pixels, SurfaceFit::Fill).instant_changes().inert(),
        ),
        None => device,
    }
}

/// `--scene highlights`: one of each shape over the iPhone, in the pixels of its screenshot.
pub fn scene(s: &mut State) {
    crate::demo(s);
    let at = |x, y, width, height| Bounds { x, y, width, height, source_width: Some(1206), source_height: Some(2622) };
    s.highlights.scene = Some(vec![
        Shape::Rect { bounds: at(90, 420, 1026, 300), color: None, stroke_width: Some(3.0) },
        Shape::Circle { bounds: at(120, 900, 360, 360), color: Some(highlight::Color([0, 122, 255, 160])), stroke_width: Some(4.0) },
        Shape::HandDrawnCircle { bounds: at(660, 900, 420, 300), color: None, stroke_width: Some(3.0), seed: 7 },
        Shape::Label { bounds: at(90, 1500, 700, 120), text: "Sign in".into(), color: None },
    ]);
}

pub static SCENES: &[crate::Scene] = &[("highlights", scene)];

#[cfg(test)]
mod tests;
