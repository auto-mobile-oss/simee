//! What the windows the 3D view is drawn in show (#1766): the main window and a pop-out, each a
//! [`Target`] of the one compositor. This is where the app's state becomes the plain data the renderer
//! draws: a [`Shot`] of the selected device or of a pane's, the environment lighting it, and whether
//! the frame feeds the quality governor.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use rune::compose::Frame;
#[cfg(test)]
use sim_body::body::Mesh;
use sim_body::body::{self, Body, Detail};
use sim_body::environment::Quality;

use super::envfx;
use super::environment::{self, Draw, Metering};
use super::gpu::compositor::{Lit, Scenes, Target};
use super::gpu::{Job, Shot};
use super::pick::Pick;
use super::screen_hold::Hold;
use crate::State;
use crate::split_view::PaneScene;

/// The selected device's scene as `s` draws it now; none with the 3D view off.
fn job(s: &State) -> Option<Job> {
    let body = crate::look::styled(s, super::active(s)?);
    let placement = super::place(&body, s.screen_size(), s.screen_rotation())?;
    let detail = super::detail(s, &body);
    let view = &s.scene.view3d.view;
    Some(Job::new(Shot {
        mesh: body::cached_mesh_at(&body, detail),
        placement,
        hinge: super::hinge_angle(s),
        device: s.selected.clone().unwrap_or_default(),
        camera: view.camera_now(),
        turn: view.turn_now(),
        studio: view.studio_now(),
        mate: super::mate(s),
        hold: s.scene.hinge.hold.clone(),
        quality: super::quality(s, &body, detail),
        body,
    }))
}

/// A split view's 3D pane (#1457): its device's body under its own camera, or the window's
/// own scene while it is the focused pane mid-gesture.
fn pane_job(s: &State, p: &PaneScene) -> Option<Job> {
    if p.focused {
        return job(s);
    }
    // Its own device's case color, not the focused device's.
    let body = crate::look::styled_for(s, &p.device, p.body.clone());
    let detail = super::detail(s, &p.body);
    let shot = pane_shot(p, detail, super::quality(s, &p.body, detail), body)?;
    // The device's pair stands beside it here as in the window's scene (#1460).
    Some(Job::new(Shot { mate: super::mate_for(s, &p.device), ..shot }))
}

/// A 3D pane's own shot: its device's body under its own camera, meshed at `detail` and drawn as
/// `body`, the same one in its finish (a pop-out's panes all draw this way, #1459).
fn pane_shot(p: &PaneScene, detail: Detail, quality: Option<Quality>, body: Arc<Body>) -> Option<Shot> {
    Some(Shot {
        body,
        placement: super::place(&p.body, p.size, p.turn)?,
        mesh: body::cached_mesh_at(&p.body, detail),
        hinge: None,
        device: p.device.clone(),
        camera: p.view.camera_now(),
        turn: p.view.turn_now(),
        studio: p.view.studio_now(),
        mate: None,
        hold: Hold::default(),
        quality,
    })
}

/// The scene as `s` draws it now, for a slot of `size` points (`None` with the 3D view off).
pub fn pick(s: &State, size: [f32; 2]) -> Option<Pick> {
    job(s)?.pick((size[0], size[1]), crate::view::slot_data(s))
}

/// Where the point `uv` of `target`'s upright frame is drawn in `s`'s 3D slot of `size` points
/// (for tests: the forward path [`pick`] inverts).
#[cfg(test)]
pub fn project(s: &State, size: [f32; 2], target: super::Target, uv: [f32; 2]) -> Option<[f32; 2]> {
    Some(job(s)?.project((size[0], size[1]), crate::view::slot_data(s), target, uv))
}

/// What the scene draws for the state, for tests: the body and mesh (by address), the framing
/// placement, the drawn hinge and whether the camera looks from behind.
#[cfg(test)]
pub fn drawn(s: &State) -> Option<(*const Body, *const Mesh, super::Placement, f32, bool)> {
    let j = job(s)?;
    Some((Arc::as_ptr(&j.body), Arc::as_ptr(&j.mesh), j.placement, j.hinge, j.back))
}

/// Whether a frame's passes are timed for the governor: in the main window, while any scene on it
/// is lit (`stage_lit`, the window's own 3D view; `panes_lit`, each split pane's), every scene's
/// pass with it. Each lit scene draws at the governor's one quality, so the governor is fed what
/// the whole frame cost (#1493: the panes' GPU times are summed). A pop-out's frames never are:
/// the governor's meter times the main window's frames, and a second window's between them would
/// read as its own.
fn metered(main_window: bool, stage_lit: bool, mut panes_lit: impl Iterator<Item = bool>) -> bool {
    main_window && (stage_lit || panes_lit.any(|lit| lit))
}

/// Whether this frame is metered: an environment lit it, or the frame log is on and there is a 3D
/// view. `logging` always runs, first: it opens `SIMEE_FRAME_LOG`, which an environment being on
/// must not skip (#1384).
fn frame_metered(lit: bool, has_job: bool, logging: impl FnOnce() -> bool) -> bool {
    let logging = logging();
    lit || (logging && has_job)
}

/// Whether a metered frame's lit scenes (`lit`) all pin their quality: then none draws the
/// governor's choice, and it isn't fed (#1520). One scene at `auto` draws it, so the frame counts.
fn pinned<'a>(mut lit: impl Iterator<Item = &'a Draw>) -> bool {
    lit.all(|d| d.pinned)
}

/// The clock metered frames are timed by: the time since the first one asked.
fn clock() -> Duration {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed()
}

/// The main window: its stage's 3D view and its split view's 3D panes, metered for the governor.
impl Target for State {
    fn adapter(software: bool) {
        super::set_software(software);
    }

    fn now() -> Duration {
        clock()
    }

    fn scenes(f: &Frame<'_, State>) -> Scenes {
        // While a recording shows, its own device is the stage's (#6297) and the live one's targets go.
        let played = crate::player::scene_of(&f.rt.state);
        let job = job(&f.rt.state).filter(|_| !f.rt.state.player.showing());
        // An environment lights the glass (#1378): the window's device's for its scene, and each
        // split pane's own device's for that pane's (#1460).
        let env = envfx::draw_of(&f.rt.state);
        let panes: Vec<Lit> = crate::split_view::scenes(&f.rt.state)
            .iter()
            .filter_map(|p| {
                let lit = if p.focused { env.clone() } else { super::pane_env::draw_for(&f.rt.state, &p.device) };
                pane_job(&f.rt.state, p).map(|j| (p.mark, j, lit))
            })
            .collect();
        // With the frame log on (#1384), the window's 3D view is metered with no environment too:
        // the baseline. A pop-out's never is, so its frames don't mix into the window's.
        let lit = metered(true, job.is_some() && env.is_some(), panes.iter().map(|(.., e)| e.is_some()));
        let pinned = pinned(job.as_ref().and(env.as_ref()).into_iter().chain(panes.iter().filter_map(|(.., e)| e.as_ref())));
        let metering = Metering { govern: lit && !pinned, drawn: envfx::drawn(&f.rt.state) };
        let metered = frame_metered(lit, job.is_some(), envfx::logging);
        if !metered {
            environment::unmetered();
        }
        Scenes { job, env, panes, played, metered, metering, bg: super::background() }
    }
}

/// A pop-out (#1459): every 3D pane is a scene of its own; there is no window scene.
impl Target for crate::popout::Window {
    fn adapter(software: bool) {
        super::set_software(software);
    }

    fn now() -> Duration {
        clock()
    }

    fn scenes(f: &Frame<'_, crate::popout::Window>) -> Scenes {
        // Each pane lit by its own device's environment (#1460), at the quality the main window's
        // governor holds; never metered (`metered`).
        let w = &f.rt.state;
        let panes: Vec<Lit> = crate::popout::scenes(w)
            .iter()
            // Each pane's own device's case color (#1515).
            .filter_map(|p| {
                let body = crate::popout::drawn(w, p);
                let detail = super::default_detail(&p.body);
                pane_shot(p, detail, super::default_quality(&p.body, detail), body)
                    .map(|shot| (p.mark, Job::new(shot), w.split.envs.draw(&p.device)))
            })
            .collect();
        let metered = metered(false, false, panes.iter().map(|(.., e)| e.is_some()));
        Scenes {
            job: None,
            env: None,
            panes,
            played: None,
            metered,
            metering: Metering { govern: false, drawn: None },
            bg: super::background(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_log_is_asked_even_when_an_environment_is_lit() {
        for lit in [false, true] {
            let mut asked = false;
            let m = frame_metered(lit, true, || {
                asked = true;
                true
            });
            assert!(asked, "lit={lit}: the log must be opened");
            assert!(m);
        }
        assert!(!frame_metered(false, true, || false));
        assert!(!frame_metered(false, false, || true));
    }

    #[test]
    fn a_main_window_frame_is_metered_while_any_scene_on_it_is_lit() {
        let none = || [false, false, false].into_iter();
        assert!(!metered(true, false, none()), "nothing lit: no timer runs");
        assert!(metered(true, true, none()), "the window's own 3D view lit");
        assert!(metered(true, false, [false, true, false].into_iter()), "one pane lit meters every pass");
        assert!(!metered(true, false, std::iter::empty()), "unsplit, unlit");
        // A pop-out's frames would read as the main window's to the governor's meter.
        assert!(!metered(false, false, [true, true].into_iter()));
        assert!(!metered(false, true, none()));
    }

    /// #1520: the governor is fed unless every lit scene pins its quality.
    #[test]
    fn a_frame_feeds_the_governor_unless_every_lit_scene_pins_its_quality() {
        let draw = |pinned| Draw { uniform: [0.0; environment::VEC4 * 4], stage: [0.0; 3], pinned };
        let (pin, auto) = (draw(true), draw(false));
        assert!(pinned([&pin, &pin].into_iter()));
        assert!(!pinned([&pin, &auto].into_iter()), "a pane at auto draws the governor's quality");
        assert!(!pinned([&auto].into_iter()));
    }
}
