//! The windows the 3D compositor draws in (#1766): the main window and a pop-out. Each says what
//! its frame's scenes are; the one render loop that draws them is `Scene::render_jobs`, and
//! `Compositor` is implemented once over this trait. A new kind of window adds an impl here and
//! leaves the loop alone.

use rune::compose::Frame;

use super::super::environment::{self, Draw, Metering};
use super::{Job, Lit, frame_metered, metered, pinned};
use crate::State;

/// One frame's scenes, read from a window's state before Rune's passes borrow it.
pub(super) struct Scenes {
    /// The stage's own 3D view (only the main window has one) and the environment lighting it.
    pub job: Option<Job>,
    pub env: Option<Draw>,
    /// Each 3D pane's scene, by its slot's effect mark, each lit by its own device's environment.
    pub panes: Vec<Lit>,
    /// Whether every scene's pass is timed, and what the governor is told of the frame.
    pub metered: bool,
    pub metering: Metering,
}

/// A window the 3D view is drawn in.
pub(super) trait Target: Sized + 'static {
    /// This frame's scenes. Runs after the adapter is noted (`Scene::note_adapter`): the jobs
    /// mesh and shade by whether it draws in software (#1551).
    fn scenes(f: &Frame<'_, Self>) -> Scenes;
}

/// The main window: its stage's 3D view and its split view's 3D panes, metered for the governor.
impl Target for State {
    fn scenes(f: &Frame<'_, State>) -> Scenes {
        let job = Job::from_state(&f.rt.state);
        // An environment lights the glass (#1378): the window's device's for its scene, and each
        // split pane's own device's for that pane's (#1460).
        let env = environment::draw_of(&f.rt.state);
        let panes: Vec<Lit> = crate::split_view::scenes(&f.rt.state)
            .iter()
            .filter_map(|p| {
                let lit = if p.focused { env.clone() } else { super::super::pane_env::draw_for(&f.rt.state, &p.device) };
                Job::for_pane(&f.rt.state, p).map(|j| (p.mark, j, lit))
            })
            .collect();
        // With the frame log on (#1384), the window's 3D view is metered with no environment too:
        // the baseline. A pop-out's never is, so its frames don't mix into the window's.
        let lit = metered(true, job.is_some() && env.is_some(), panes.iter().map(|(.., e)| e.is_some()));
        let pinned = pinned(job.as_ref().and(env.as_ref()).into_iter().chain(panes.iter().filter_map(|(.., e)| e.as_ref())));
        let metering = Metering { govern: lit && !pinned, drawn: environment::drawn(&f.rt.state) };
        let metered = frame_metered(lit, job.is_some(), environment::logging);
        if !metered {
            environment::unmetered();
        }
        Scenes { job, env, panes, metered, metering }
    }
}

/// A pop-out (#1459): every 3D pane is a scene of its own; there is no window scene.
impl Target for crate::popout::Window {
    fn scenes(f: &Frame<'_, crate::popout::Window>) -> Scenes {
        // Each pane lit by its own device's environment (#1460), at the quality the main window's
        // governor holds; never metered (`metered`).
        let w = &f.rt.state;
        let panes: Vec<Lit> = crate::popout::scenes(w)
            .iter()
            // Each pane's own device's case color (#1515).
            .filter_map(|p| {
                let body = crate::popout::drawn(w, p);
                let detail = super::super::default_detail(&p.body);
                Job::for_scene(p, detail, super::super::default_quality(&p.body, detail), body)
                    .map(|j| (p.mark, j, w.split.envs.draw(&p.device)))
            })
            .collect();
        let metered = metered(false, false, panes.iter().map(|(.., e)| e.is_some()));
        Scenes { job: None, env: None, panes, metered, metering: Metering { govern: false, drawn: None } }
    }
}
