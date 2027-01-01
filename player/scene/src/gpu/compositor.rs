//! The compositor: with the 3D view off it draws Rune's default frame (`Frame::draw_ui`), so the
//! window is what it is without one. With it on it draws the frame through
//! `Renderer::draw_with_backdrop`; at the scene's slot, while the pass is closed, it renders the
//! body into its own MSAA targets (Rune's passes have neither MSAA nor depth), sampling the
//! flat screen's rect of the backdrop copy for the live screen, then draws the resolved picture
//! into the slot. The window draws only when something changed (a device frame, input, a resize), so
//! a still scene costs nothing.
//!
//! It knows Rune and nothing of the app: a window it draws in is a [`Target`] (#1766), which says
//! what its frame's scenes are. The one render loop that draws them is `Scene::render_jobs`, and
//! `Compositor` is implemented once over that trait, so a new kind of window adds an impl and leaves
//! the loop alone.

use std::time::Duration;

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::{EffectPhase, EffectSite};

use super::super::environment::{self, Draw, Metering};
use super::played::{self, Played};
use super::{COLOR, Gpu, Job, Slot, Stage, is_software};

/// The effect mark of the slot a window's own 3D view is drawn in; a pane's is its own.
pub const MARK: u32 = 152;

/// One frame's scenes, read from a window's state before Rune's passes borrow it.
pub struct Scenes {
    /// The stage's own 3D view (only the main window has one) and the environment lighting it.
    pub job: Option<Job>,
    pub env: Option<Draw>,
    /// Each 3D pane's scene, by its slot's effect mark, each lit by its own device's environment.
    pub panes: Vec<Lit>,
    /// A recording's device ([`played::MARK`]), which comes with its own pictures.
    pub played: Option<Played>,
    /// Whether every scene's pass is timed, and what the governor is told of the frame.
    pub metered: bool,
    pub metering: Metering,
    /// The stage's color, linear, where no environment tints it.
    pub bg: [f32; 3],
}

/// A window the 3D view is drawn in.
pub trait Target: Sized + 'static {
    /// The frames are drawn on an adapter that is a CPU (`software`) or a GPU: told once a device,
    /// before its first frame's scenes are asked for, since they mesh and shade by it (#1551).
    fn adapter(software: bool);

    /// This frame's scenes.
    fn scenes(f: &Frame<'_, Self>) -> Scenes;

    /// The time on the window's clock, from any fixed start: what a metered frame is timed by.
    fn now() -> Duration;
}

/// The 3D view's compositor (see the module docs). What it holds was made for `device` and goes with it.
#[derive(Default)]
pub struct Scene {
    gpu: Option<Gpu>,
    /// A split view's other 3D panes (#1457), by their slot's mark: each its own targets, camera
    /// and draw, at the same time as the focused one's.
    panes: Vec<(u32, Gpu)>,
    /// A recording's device: there while a frame has one ([`Scenes::played`]).
    played: Option<played::Screen>,
    drew: bool,
    /// The Rune device last drawn on ([`Scene::note_adapter`]).
    device: Option<DeviceKey>,
}

/// The one compositor for every window the 3D view is drawn in (#1766): each window's own part,
/// what its frame's scenes are, is its [`Target`] impl; the loop is `Scene::render_jobs`.
impl<S: Target> Compositor<S> for Scene {
    fn render(&mut self, f: &mut Frame<'_, S>) {
        self.note_adapter(f);
        let scenes = S::scenes(f);
        self.render_jobs(f, scenes);
    }

    fn draws_own(&self) -> bool {
        self.drew
    }

    fn release_gpu(&mut self) {
        self.gpu = None;
        self.panes.clear();
        self.played = None;
        self.drew = false;
        self.device = None;
    }
}

/// A pane's scene to draw: its slot's effect mark, its job and the environment lighting it.
pub type Lit = (u32, Job, Option<Draw>);

/// Where Rune's effect slot is on the frame.
fn slot_of(site: &EffectSite<'_>) -> Slot {
    Slot { rect: site.instance.rect, scale: site.scale, data: site.data, origin: site.origin, srgb: site.srgb_blend }
}

impl Scene {
    /// Notes whether `f`'s device draws in software, once a device and before the frame builds
    /// its jobs: they mesh and shade by it, so a CPU adapter's first frame of a cabin is Low like
    /// its later ones, not the 140k-triangle High mesh at full quality (#1551). Another device than
    /// the last one's drops what was made for that.
    fn note_adapter<S: Target>(&mut self, f: &Frame<'_, S>) {
        let key = f.device_key();
        if self.device != Some(key) {
            self.device = Some(key);
            self.gpu = None;
            self.panes.clear();
            self.played = None;
            S::adapter(is_software(f.device.adapter_info().device_type));
        }
    }

    /// Draws the window's scene (`job`, the stage's own 3D view, lit by `env`) and each pane's
    /// (`panes`, by effect mark, each lit by its own) behind the UI, every scene's pass timed for
    /// the governor when the frame is `metered`.
    fn render_jobs<S: Target>(&mut self, f: &mut Frame<'_, S>, scenes: Scenes) {
        let Scenes { job, env, panes, played, metered, metering, bg } = scenes;
        // A pane that left 3D lets go of its targets.
        self.panes.retain(|(mark, _)| panes.iter().any(|(m, ..)| m == mark));
        if job.is_none() {
            // 3D is off (or nothing is selected): the MSAA, depth and resolve targets (~107 MB at
            // 2x) and the displays' last frames go until it is on again.
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.targets = None;
                gpu.cache.clear();
            }
        }
        if played.is_none() {
            // The player closed, or went flat: its pictures and targets go.
            self.played = None;
        }
        if job.is_none() && panes.is_empty() && played.is_none() {
            self.drew = false;
            f.draw_ui();
            return;
        }
        let gpu = self.gpu.get_or_insert_with(|| Gpu::new(f.device, COLOR, false));
        for (mark, ..) in &panes {
            if !self.panes.iter().any(|(m, _)| m == mark) {
                self.panes.push((*mark, Gpu::new(f.device, COLOR, false)));
            }
        }
        let (device, queue) = (f.device, f.queue);
        let mut recorded = played.as_ref().map(|p| (p, self.played.get_or_insert_with(|| played::Screen::new(device, queue))));
        if let Some((_, screen)) = &mut recorded {
            screen.gpu.ready = false;
        }
        let clear = f.rt.clear_color();
        f.prepare_ui();
        gpu.ready = false;
        let side = &mut self.panes;
        side.iter_mut().for_each(|(_, g)| g.ready = false);
        let began = metered.then(|| environment::frame_begin(S::now()));
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, site| {
            if site.mark == played::MARK {
                let Some((played, screen)) = &mut recorded else { return };
                match phase {
                    EffectPhase::Backdrop(encoder) => screen.draw_slot((device, queue), encoder, &slot_of(site), played, bg),
                    EffectPhase::Draw(pass) => screen.gpu.blit(device, queue, pass, &slot_of(site), (site.size, site.format)),
                }
                return;
            }
            let (gpu, job, lit) = match (site.mark == MARK, &job) {
                (true, Some(job)) => (&mut *gpu, job, env.as_ref()),
                (true, None) => return,
                (false, _) => {
                    let Some((_, job, lit)) = panes.iter().find(|(m, ..)| *m == site.mark) else { return };
                    let Some((_, gpu)) = side.iter_mut().find(|(m, _)| *m == site.mark) else { return };
                    (gpu, job, lit.as_ref())
                }
            };
            match phase {
                // The screen is sampled from the frame up to the slot, the flat screen included.
                EffectPhase::Backdrop(encoder) => {
                    let Some(backdrop) = site.backdrop else { return };
                    let stage = Stage::slot(&slot_of(site), backdrop, job, bg);
                    gpu.draw(device, queue, encoder, &stage, job, (lit, metered));
                }
                EffectPhase::Draw(pass) => gpu.blit(device, queue, pass, &slot_of(site), (site.size, site.format)),
            }
        });
        self.drew = gpu.ready || recorded.is_some_and(|(_, s)| s.gpu.ready) || side.iter().any(|(_, g)| g.ready);
        if let Some(began) = began {
            environment::frame_end(began, S::now(), metering);
        }
    }
}
