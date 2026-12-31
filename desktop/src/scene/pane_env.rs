//! Environment effects per split pane (#1460, #1378): each 3D pane is lit by its own device's
//! environment, the one the API's `environment` saved for that device, not by the focused one's.
//! The main window's focused device's is the window's (`super::envfx`, which also keeps the
//! frame-time HUD); this module reads the saved settings of the devices in the other 3D panes (and
//! in every 3D pane of a pop-out, which has no window scene), as that one reads the focused
//! device's, and packs each pane's uniform at the quality the one governor holds. The main
//! window's governor is fed its whole frame's cost, every pane's pass summed (#1493,
//! `windows::metered`), so four lit panes step it down where one would not.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use rune::Tx;
use sim_api::EnvironmentStore as Store;
use sim_body::environment::{Resolved, Settings};

use super::envfx;
use super::environment::{self, Draw};
use crate::State;
use crate::split::{Pane, Tree};

/// How often the saved settings are looked at, as the window's own are.
const CHECK: f64 = 0.5;

/// The environments of the devices in the split view's unfocused 3D panes.
#[derive(Debug, Default)]
pub struct PaneEnvs {
    devices: Vec<Lit>,
    checked: f64,
    /// A headless scene's or a test's environments: no file is read and none is let go.
    fixed: bool,
    /// The window's reduced-motion setting as its view last read it (#1383).
    reduced: AtomicBool,
    /// Since when reduced motion has held every pane's motion still.
    held_at: Option<Instant>,
}

/// One device's environment as last read.
#[derive(Debug)]
struct Lit {
    device: String,
    stamp: Option<SystemTime>,
    resolved: Option<Resolved>,
    /// When its pose motion started (a hand's sway).
    started: Option<Instant>,
}

/// The main window's panes lit here: a 3D pane of a split stage whose device isn't the window's
/// selection (whose environment is the window's).
fn main_lit(s: &State) -> impl Fn(&Pane) -> bool + '_ {
    let on = s.split.tree.is_split() && s.scene.view3d.supported;
    move |p| on && p.view3d && p.device.is_some() && p.device != s.selected
}

/// The main window's poll: reads the saved environment of each device in an unfocused 3D pane
/// when its file changes, and asks for frames while one's pose moves. Returns whether the window
/// needs a redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut envs = std::mem::take(&mut s.split.envs);
    let changed = envs.poll(&s.split.tree, main_lit(s), t, tx);
    s.split.envs = envs;
    ask_while_moving(s);
    changed
}

/// The main window's frames are the governor's (`windows::metered`): while a lit pane's pose moves its
/// next frame is asked for at once, so the gap to it is a frame time however slow (#1520). Says
/// whether it asked. A pop-out's poll doesn't: its frames aren't metered.
fn ask_while_moving(s: &State) -> bool {
    let moves = s.split.envs.moves();
    if moves {
        environment::ask_frame();
    }
    moves
}

impl PaneEnvs {
    /// Reads the saved environment of each device in a pane `lit` says is lit when its file
    /// changes (a pop-out's: all its 3D panes), and asks for frames while one's pose moves.
    /// Returns whether the window needs a redraw.
    pub fn poll(&mut self, tree: &Tree, lit: impl Fn(&Pane) -> bool, t: f64, tx: &mut Tx) -> bool {
        let store = || crate::state_dir::get().map(|d| Store::at(d.join("environment")));
        let changed = self.poll_with(tree, lit, t, store, environment::reset_meter);
        self.hold_for_reduced_motion();
        if self.moves() {
            tx.wake_after(Duration::ZERO);
        }
        changed
    }

    /// Whether a lit pane's pose moves and reduced motion doesn't hold it (the window must keep
    /// drawing).
    fn moves(&self) -> bool {
        self.held_at.is_none() && self.devices.iter().any(|l| l.resolved.as_ref().is_some_and(|r| r.motion.moves()))
    }

    /// The view tells the panes whether the window asks for reduced motion.
    pub fn note_reduced_motion(&self, on: bool) {
        self.reduced.store(on, Ordering::Relaxed);
    }

    /// Reduced motion holds every pane's motion still where it is, as the window's own
    /// (`envfx::note_reduced_motion`), and lets it carry on from there when it goes off.
    fn hold_for_reduced_motion(&mut self) {
        match (self.reduced.load(Ordering::Relaxed), self.held_at) {
            (true, None) => self.held_at = Some(Instant::now()),
            (false, Some(at)) => {
                let held = at.elapsed();
                for l in &mut self.devices {
                    l.started = l.started.map(|s| s + held);
                }
                self.held_at = None;
            }
            _ => {}
        }
    }

    /// What `device`'s pane draws this frame, at the quality the governor holds (or its own pin).
    pub fn draw(&self, device: &str) -> Option<Draw> {
        let l = self.devices.iter().find(|l| l.device == device)?;
        let r = l.resolved.as_ref()?;
        let now = self.held_at.unwrap_or_else(Instant::now);
        let seconds = l.started.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        Some(environment::pack(r, environment::quality(r), seconds, super::background()))
    }

    /// The environment `device`'s pane is lit by, if any: what the pane's title names.
    pub fn resolved(&self, device: &str) -> Option<&Resolved> {
        self.devices.iter().find(|l| l.device == device)?.resolved.as_ref()
    }

    /// [`PaneEnvs::poll`] against the store `store` finds (a test's own folder), calling `reset`
    /// when an environment changes (the governor's process-wide meter, which a test leaves alone).
    /// The store is found only when a lit pane's file is due a look: polls run every frame while
    /// anything animates, and most frames have no lit pane or no check due.
    fn poll_with(
        &mut self,
        tree: &Tree,
        lit: impl Fn(&Pane) -> bool,
        t: f64,
        store: impl FnOnce() -> Option<Store>,
        reset: impl Fn(),
    ) -> bool {
        if self.fixed {
            return false;
        }
        let mut changed = false;
        // A device in no lit pane any more lets go of its environment.
        let shown = |d: &str| {
            let mut found = false;
            tree.each_pane(|p| found |= p.device.as_deref() == Some(d) && lit(p));
            found
        };
        let count = |d: &[Lit]| d.iter().filter(|l| l.resolved.is_some()).count();
        let before = count(&self.devices);
        self.devices.retain(|l| shown(&l.device));
        changed |= count(&self.devices) != before;
        // One that joined is read at once; the rest when their file's time moves.
        let mut fresh = false;
        tree.each_pane(|p| {
            if let Some(d) = p.device.as_deref().filter(|_| lit(p))
                && !self.devices.iter().any(|l| l.device == d)
            {
                self.devices.push(Lit { device: d.to_owned(), stamp: None, resolved: None, started: None });
                fresh = true;
            }
        });
        if self.devices.is_empty() || (!fresh && t - self.checked < CHECK) {
            return changed;
        }
        self.checked = t;
        let store = store();
        let store = store.as_ref();
        for l in &mut self.devices {
            let stamp = store.and_then(|st| st.modified(&l.device));
            if stamp == l.stamp && l.stamp.is_some() {
                continue;
            }
            l.stamp = stamp;
            let resolved = store.and_then(|st| st.read(&l.device).ok().flatten()).and_then(|v| v.resolve().ok().flatten());
            if resolved != l.resolved {
                // A new environment changes what the frame costs: the governor judges it afresh,
                // as it does when the window's own changes.
                reset();
                l.started = resolved.is_some().then(Instant::now);
                l.resolved = resolved;
                changed = true;
            }
        }
        changed
    }
}

/// What `device`'s scene in the main window draws this frame: the window's environment for the
/// window's selection, else its pane's own.
pub fn draw_for(s: &State, device: &str) -> Option<Draw> {
    if s.selected.as_deref() == Some(device) {
        return envfx::draw_of(s);
    }
    s.split.envs.draw(device)
}

/// The environment `device` is lit by in a main window pane, if any.
pub fn resolved_for<'a>(s: &'a State, device: &str) -> Option<&'a Resolved> {
    if s.selected.as_deref() == Some(device) {
        return s.scene.envfx.resolved();
    }
    s.split.envs.resolved(device)
}

/// Pins `device`'s environment for a headless scene: no file is read.
pub fn fix(s: &mut State, device: &str, settings: &Settings) {
    s.split.envs.fixed = true;
    s.split.envs.devices.retain(|l| l.device != device);
    let resolved = settings.resolve().ok().flatten();
    s.split.envs.devices.push(Lit { device: device.to_owned(), stamp: None, resolved, started: None });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split::Edge;

    /// A folder of its own under the system's temporary one.
    fn store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-pane-env-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    /// The iPhone focused and the Pixel beside it, the Pixel's pane in 3D.
    fn split() -> State {
        let mut s = crate::init();
        crate::demo(&mut s);
        s.scene.view3d = super::super::Toggle { on: false, supported: true, ..Default::default() };
        s.split.tree = Tree::new(Some("A1".into()));
        let pixel = s.split.tree.split(1, Edge::Right, Some("pixel_9".into()), true).unwrap();
        assert_eq!(pixel, 2);
        s
    }

    /// Reduced motion holds a pane's run still and lets it carry on from there (#1383).
    #[test]
    fn reduced_motion_holds_a_panes_motion_still() {
        let mut s = split();
        fix(&mut s, "pixel_9", &Settings { name: "jogging".into(), ..Settings::default() });
        s.split.envs.devices[0].started = Instant::now().checked_sub(Duration::from_secs(2));
        let tree = s.split.tree.clone();
        let mut tx = Tx::default();
        s.split.envs.note_reduced_motion(true);
        let _ = s.split.envs.poll(&tree, |_| true, 1.0, &mut tx);
        let first = s.split.envs.draw("pixel_9").expect("lit");
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(s.split.envs.draw("pixel_9").expect("lit"), first, "held");
        s.split.envs.note_reduced_motion(false);
        let _ = s.split.envs.poll(&tree, |_| true, 1.1, &mut tx);
        std::thread::sleep(Duration::from_millis(40));
        assert_ne!(s.split.envs.draw("pixel_9").expect("lit"), first, "running again");
    }

    /// The main window's poll against a test's store.
    fn poll_main(s: &mut State, t: f64, store: Option<&Store>, reset: impl Fn()) -> bool {
        let mut envs = std::mem::take(&mut s.split.envs);
        let changed = envs.poll_with(&s.split.tree, main_lit(s), t, || store.cloned(), reset);
        s.split.envs = envs;
        ask_while_moving(s);
        changed
    }

    fn daylight() -> Settings {
        Settings { name: "daylight".into(), ..Settings::default() }
    }

    #[test]
    fn each_unfocused_3d_pane_is_lit_by_its_own_devices_environment() {
        let st = store("own");
        st.write("pixel_9", &daylight()).unwrap();
        let mut s = split();
        let resets = std::cell::Cell::new(0);
        let count = || resets.set(resets.get() + 1);
        assert!(poll_main(&mut s, 0.0, Some(&st), count), "the Pixel's environment is read at once");
        assert_eq!(resets.get(), 1, "a new environment: the governor starts over");
        assert_eq!(resolved_for(&s, "pixel_9").map(|r| r.name), Some("daylight"));
        assert!(draw_for(&s, "pixel_9").is_some(), "its pane draws lit");
        assert!(draw_for(&s, "A1").is_none(), "the focused iPhone has none: the Pixel's isn't everyone's");
        // Its own changes are read on the next check, and only then.
        st.write("pixel_9", &Settings { name: "sunlight".into(), ..Settings::default() }).unwrap();
        assert!(!poll_main(&mut s, 0.1, Some(&st), || ()), "not looked at before the check is due");
        assert!(poll_main(&mut s, 0.7, Some(&st), || ()));
        assert_eq!(resolved_for(&s, "pixel_9").map(|r| r.name), Some("sunlight"));
        let _ = std::fs::remove_dir_all(st.dir());
    }

    /// #1520: a lit pane's sway makes the main window's frames continuous, so on a software
    /// renderer its slow frames feed the governor; a held pose, or no lit pane, asks for nothing.
    #[test]
    fn a_swaying_lit_pane_asks_for_continuous_frames() {
        let st = store("sway");
        st.write("pixel_9", &daylight()).unwrap();
        let mut s = split();
        poll_main(&mut s, 0.0, Some(&st), || ());
        assert!(ask_while_moving(&s), "daylight's hand sways");
        st.write("pixel_9", &Settings { name: "sunlight".into(), ..Settings::default() }).unwrap();
        poll_main(&mut s, 0.7, Some(&st), || ());
        assert!(!ask_while_moving(&s), "sunlight holds the device still");
        s.split.tree.pane_mut(2).unwrap().view3d = false;
        poll_main(&mut s, 1.4, Some(&st), || ());
        assert!(!ask_while_moving(&s), "no lit pane");
        let _ = std::fs::remove_dir_all(st.dir());
    }

    #[test]
    fn a_pane_that_goes_flat_or_takes_focus_lets_go_of_its_environment() {
        let st = store("flat");
        st.write("pixel_9", &daylight()).unwrap();
        let mut s = split();
        poll_main(&mut s, 0.0, Some(&st), || ());
        s.split.tree.pane_mut(2).unwrap().view3d = false;
        assert!(poll_main(&mut s, 0.1, Some(&st), || ()), "the lit pane went flat: a redraw");
        assert!(draw_for(&s, "pixel_9").is_none());
        // Back in 3D it is read again; once the Pixel is the window's selection, the window's
        // own environment (`State::scene.envfx`) is what lights it.
        s.split.tree.pane_mut(2).unwrap().view3d = true;
        poll_main(&mut s, 0.2, Some(&st), || ());
        assert!(draw_for(&s, "pixel_9").is_some());
        s.selected = Some("pixel_9".into());
        poll_main(&mut s, 0.3, Some(&st), || ());
        assert!(s.split.envs.devices.is_empty(), "the selection's environment is the window's");
        assert_eq!(draw_for(&s, "pixel_9"), envfx::draw_of(&s));
        let _ = std::fs::remove_dir_all(st.dir());
    }

    #[test]
    fn nothing_is_read_unsplit_or_flat() {
        let st = store("none");
        st.write("A1", &daylight()).unwrap();
        st.write("pixel_9", &daylight()).unwrap();
        let mut s = split();
        s.split.tree.pane_mut(2).unwrap().view3d = false;
        assert!(!poll_main(&mut s, 0.0, Some(&st), || ()));
        s.split.tree = Tree::new(Some("pixel_9".into()));
        s.selected = Some("A1".into());
        assert!(!poll_main(&mut s, 1.0, Some(&st), || ()), "one pane is the window's stage");
        assert!(s.split.envs.devices.is_empty());
        let _ = std::fs::remove_dir_all(st.dir());
    }

    #[test]
    fn a_poll_with_no_lit_pane_or_no_check_due_finds_no_store() {
        let st = store("lazy");
        st.write("pixel_9", &daylight()).unwrap();
        let looked = std::cell::Cell::new(0);
        let find = || {
            looked.set(looked.get() + 1);
            Some(st.clone())
        };
        // Unsplit: the window's stage is the window's environment; no pane is lit here.
        let mut s = split();
        s.split.tree = Tree::new(Some("A1".into()));
        let mut envs = std::mem::take(&mut s.split.envs);
        for t in [0.0, 1.0, 2.0] {
            assert!(!envs.poll_with(&s.split.tree, main_lit(&s), t, find, || ()));
        }
        assert_eq!(looked.get(), 0, "an unsplit poll does no store work");
        // Split with a lit pane: read once at once, then not again until the check is due.
        let s = split();
        assert!(envs.poll_with(&s.split.tree, main_lit(&s), 3.0, find, || ()));
        assert!(!envs.poll_with(&s.split.tree, main_lit(&s), 3.1, find, || ()));
        assert_eq!(looked.get(), 1, "between checks the store isn't found");
        envs.poll_with(&s.split.tree, main_lit(&s), 3.6, find, || ());
        assert_eq!(looked.get(), 2);
        let _ = std::fs::remove_dir_all(st.dir());
    }

    #[test]
    fn a_fixed_environment_is_never_read_or_dropped() {
        let mut s = split();
        fix(&mut s, "pixel_9", &daylight());
        assert!(!poll_main(&mut s, 5.0, None, || ()));
        assert!(draw_for(&s, "pixel_9").is_some());
    }
}
