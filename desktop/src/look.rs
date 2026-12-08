//! The 3D view's look (#1471): the case color of the device on the stage and the environment it is
//! lit by, picked from a panel over the stage's bottom-right corner while the 3D view shows.
//!
//! - **Case:** a swatch for each finish the body is sold in (`sim_body::finish`), the body's own
//!   (`Default`) and a `#rrggbb` field. The choice is the API's `device_finish`, saved per device
//!   under `<state dir>/finish/`, so the CLI, an agent and this panel set the same thing, and it
//!   survives a relaunch. [`styled`] is the one call the scene's job makes: the body with that
//!   finish, the body itself when nothing is chosen.
//! - **Environment:** off, daylight, direct sunlight, the night city or a highway drive, and the knobs that matter for each: time of
//!   day, sun angle (the heading), cloud cover and render quality. It is the API's `environment`,
//!   saved per device under `<state dir>/environment/`; the 3D view reads it from there
//!   (`scene::environment`).
//!
//! The panel lives apart from the scene and the toolbar: [`Look`] in the window's state, [`poll`]
//! beside the environment's, [`overlay`] in the stage and [`styled`] in the scene's job are its
//! whole wiring. A headless scene or a test pins its choices in memory ([`Look::fix`]) and never
//! touches the disk.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rune::tok::{self, radius, type_};
use rune::{Color, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use sim_api::{EnvironmentStore, FinishStore};
use sim_body::body::Body;
use sim_body::environment::{self, Quality, Settings};
use sim_body::finish::{self, Choice};
use sim_core::form_factor::FormFactor;

use crate::{Scene, State};

/// How often the saved choices are looked at.
const CHECK: f64 = 0.5;
/// The panel's inset from the stage's corner.
const INSET: f32 = 8.0;
/// A swatch's size.
const SWATCH: f32 = 22.0;
/// The button that opens the panel.
pub const BUTTON_KEY: &str = "look-button";
/// The panel.
pub const PANEL_KEY: &str = "look-panel";
/// The custom color's field.
pub const HEX_KEY: &str = "finish-hex";

/// A device's saved finish as this window last read it.
#[derive(Debug, Default)]
struct Entry {
    /// None: the body's own.
    choice: Option<Choice>,
    stamp: Option<SystemTime>,
    /// The body (by id) drawn in `choice`, built once: `None` inside when the body can't take it.
    dressed: Mutex<Option<(String, Option<Arc<Body>>)>>,
}

impl Entry {
    fn new(choice: Choice, stamp: Option<SystemTime>) -> Entry {
        Entry { choice: (choice != Choice::Default).then_some(choice), stamp, dressed: Mutex::new(None) }
    }
}

/// Each device's saved finish as a window last read it: the main window's devices on show, or a
/// pop-out's 3D panes' (#1515), each window keeping its own.
#[derive(Debug, Default)]
pub struct Finishes {
    entries: HashMap<String, Entry>,
    /// When a pop-out last looked at the files ([`poll_finishes`]).
    checked: f64,
}

impl Finishes {
    fn choice(&self, device: &str) -> Option<&Choice> {
        self.entries.get(device).and_then(|e| e.choice.as_ref())
    }

    /// Sets `device`'s choice as read now (the next poll reads its file again).
    pub fn set(&mut self, device: String, choice: Choice) {
        self.entries.insert(device, Entry::new(choice, None));
    }

    /// `device`'s body in its chosen finish: the body itself with none chosen, when the body isn't
    /// offered the choice (a saved name that belongs to another device type) or for a car head
    /// unit, whose colors are the car's. Built once per body and choice, then a lookup.
    pub fn styled(&self, device: &str, body: Arc<Body>) -> Arc<Body> {
        let Some(entry) = self.entries.get(device) else { return body };
        let Some(choice) = &entry.choice else { return body };
        let mut slot = entry.dressed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, dressed)) = slot.as_ref().filter(|(id, _)| *id == body.id) {
            return dressed.clone().unwrap_or(body);
        }
        let dressed = dress(&body, choice);
        *slot = Some((body.id.clone(), dressed.clone()));
        dressed.unwrap_or(body)
    }

    /// Reads the saved choices of `devices` whose files changed since last read, and forgets every
    /// other device's. Returns whether a choice changed.
    fn refresh(&mut self, devices: &[String], store: Option<&FinishStore>) -> bool {
        let mut changed = false;
        for d in devices {
            let stamp = store.and_then(|st| st.modified(d));
            if self.entries.get(d).is_some_and(|e| e.stamp == stamp) {
                continue;
            }
            let choice = store.and_then(|st| st.read(d).ok()).unwrap_or(Choice::Default);
            let was = self.entries.get(d).and_then(|e| e.choice.clone());
            let entry = Entry::new(choice, stamp);
            changed |= entry.choice != was;
            self.entries.insert(d.clone(), entry);
        }
        // A device that left the window keeps nothing.
        self.entries.retain(|d, _| devices.contains(d));
        changed
    }
}

/// A pop-out's finishes (#1515): those of `devices`, its 3D panes' devices, read when their files
/// change, at most every [`CHECK`]. Returns whether the window needs a redraw.
pub fn poll_finishes(f: &mut Finishes, devices: &[String], t: f64) -> bool {
    if (devices.is_empty() && f.entries.is_empty()) || t - f.checked < CHECK {
        return false;
    }
    f.checked = t;
    f.refresh(devices, finish_store().as_ref())
}

/// The window's look state.
#[derive(Debug, Default)]
pub struct Look {
    open: bool,
    /// Each device on show: its saved finish. Read by [`poll`], looked up by [`styled_for`] (a
    /// split view's panes each draw their own device's).
    finishes: Finishes,
    /// The saved environment of the selected device (none: off), the device it was read for and
    /// when its file last changed.
    env: Option<Settings>,
    env_device: Option<String>,
    env_stamp: Option<SystemTime>,
    checked: f64,
    /// A headless scene's or test's choices: the disk is never read or written.
    fixed: bool,
    hex: TextEdit,
    error: Option<String>,
}

impl Look {
    /// Pins `device`'s finish and the environment for a headless scene.
    pub fn fix(&mut self, device: &str, finish: Choice, env: Option<Settings>, open: bool) {
        self.fixed = true;
        self.finishes.set(device.to_owned(), finish);
        self.env = env;
        self.open = open;
    }
}

/// The selected device's finish choice.
fn chosen(s: &State) -> Choice {
    s.selected.as_deref().and_then(|d| s.look.finishes.choice(d)).cloned().unwrap_or(Choice::Default)
}

fn finish_store() -> Option<FinishStore> {
    crate::state_dir::get().map(|d| FinishStore::at(d.join("finish")))
}

fn env_store() -> Option<EnvironmentStore> {
    crate::state_dir::get().map(|d| EnvironmentStore::at(d.join("environment")))
}

/// The selected device's body in its chosen finish.
pub fn styled(s: &State, body: Arc<Body>) -> Arc<Body> {
    match s.selected.as_deref() {
        Some(device) => styled_for(s, device, body),
        None => body,
    }
}

/// `device`'s body in its chosen finish ([`Finishes::styled`]).
pub fn styled_for(s: &State, device: &str, body: Arc<Body>) -> Arc<Body> {
    s.look.finishes.styled(device, body)
}

fn dress(body: &Arc<Body>, choice: &Choice) -> Option<Arc<Body>> {
    if body.form_factor == FormFactor::Auto {
        return None;
    }
    let finish = finish::resolve(body, choice).ok()?;
    Some(Arc::new(Body { finish, ..(**body).clone() }))
}

/// Whether any 3D view is on: the window's, or a split view's pane.
fn showing(s: &State) -> bool {
    s.scene.view3d.on || s.split.tree.panes().iter().any(|p| p.view3d)
}

/// Reads the saved choices of the devices on show when their files change (nothing while no 3D
/// view shows). Returns whether the window needs a redraw.
pub fn poll(s: &mut State, t: f64) -> bool {
    let mut changed = false;
    if s.look.fixed || t - s.look.checked < CHECK || !showing(s) {
        return false;
    }
    s.look.checked = t;
    let (fs, es) = (finish_store(), env_store());
    let mut devices: Vec<String> = s.selected.iter().cloned().collect();
    for p in s.split.tree.panes() {
        if let Some(d) = p.device.as_ref().filter(|d| !devices.contains(d)) {
            devices.push(d.clone());
        }
    }
    changed |= s.look.finishes.refresh(&devices, fs.as_ref());
    let device = s.selected.clone();
    let estamp = device.as_deref().zip(es.as_ref()).and_then(|(d, st)| st.modified(d));
    if device != s.look.env_device || estamp != s.look.env_stamp {
        let env = device.as_deref().zip(es.as_ref()).and_then(|(d, st)| st.read(d).ok().flatten()).filter(|e| !e.is_off());
        changed |= env != s.look.env;
        s.look.env = env;
        s.look.error = None;
        (s.look.env_device, s.look.env_stamp) = (device, estamp);
    }
    changed
}

/// Sets the selected device's finish: saved (unless pinned) and drawn from the next frame.
fn set_finish(s: &mut State, choice: Choice) {
    s.look.error = None;
    let Some(device) = s.selected.clone() else { return };
    if !s.look.fixed {
        let saved = finish_store().map(|st| st.write(&device, &choice));
        match saved {
            Some(Ok(())) => {}
            Some(Err(e)) => return s.look.error = Some(e),
            None => return s.look.error = Some("no state directory: set HOME or SIMEE_STATE_DIR".into()),
        }
    }
    s.look.finishes.set(device, choice);
}

/// Sets the selected device's environment (none: off).
fn set_env(s: &mut State, env: Option<Settings>) {
    s.look.error = None;
    let settings = env.clone().unwrap_or(Settings { name: environment::OFF.into(), ..Settings::default() });
    if s.look.fixed {
        s.scene.envfx.fix(&settings);
    } else {
        let saved = s.selected.as_deref().zip(env_store()).map(|(d, st)| st.write(d, &settings));
        match saved {
            Some(Ok(())) => {}
            Some(Err(e)) => return s.look.error = Some(e),
            None => return s.look.error = Some("no state directory: set HOME or SIMEE_STATE_DIR".into()),
        }
    }
    s.look.env = env;
}

/// One of the environment's knobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    /// Hours of the day: the sun's height.
    Time,
    /// Which way the user faces: the sun's place round the sky.
    Sun,
    /// Cloud over the sun.
    Cloud,
    /// The render quality's pin.
    Quality,
    /// A runner's steps a minute (`jogging`, #1383).
    Cadence,
}

/// Hours a press of the time knob moves.
const TIME_STEP: f32 = 1.0;
/// Degrees a press of the sun angle moves.
const SUN_STEP: f32 = 15.0;
/// What a press of the cloud knob moves, 0..1.
const CLOUD_STEP: f32 = 0.25;
/// Steps a minute a press of the cadence knob moves.
const CADENCE_STEP: f32 = 10.0;

/// The hour an environment's sun is at: its own, else its preset's.
pub fn time_of_day(e: &Settings) -> f32 {
    e.time_of_day.or_else(|| environment::preset(&e.name).map(|p| p.time_of_day)).unwrap_or(12.0)
}

/// `e` with `knob` moved one step `dir` (-1 or 1). The result always passes [`Settings::check`].
pub fn nudge(e: &Settings, knob: Knob, dir: i32) -> Settings {
    let d = dir.signum() as f32;
    let mut n = e.clone();
    match knob {
        Knob::Time => n.time_of_day = Some((time_of_day(e) + d * TIME_STEP).rem_euclid(24.0)),
        Knob::Sun => n.heading = Some((e.heading.unwrap_or(0.0) + d * SUN_STEP).clamp(-180.0, 180.0)),
        Knob::Cloud => n.cloud_cover = Some((e.cloud_cover.unwrap_or(0.0) + d * CLOUD_STEP).clamp(0.0, 1.0)),
        Knob::Cadence => {
            let (lo, hi) = environment::jog::CADENCE_RANGE;
            n.cadence = Some((e.cadence.unwrap_or(environment::jog::DEFAULT_CADENCE) + d * CADENCE_STEP).clamp(lo, hi));
        }
        Knob::Quality => {
            n.quality = match (e.quality, dir.signum()) {
                (None, 1) => Some(Quality::Low),
                (Some(q), 1) => q.higher(),
                (None, _) => Some(Quality::High),
                (Some(q), _) => q.lower(),
            }
        }
    }
    n
}

fn nudge_env(s: &mut State, knob: Knob, dir: i32) {
    if let Some(e) = s.look.env.clone() {
        let n = nudge(&e, knob, dir);
        if n.check().is_ok() {
            set_env(s, Some(n));
        }
    }
}

/// Whether the environment's motion stands still.
fn paused(e: &Settings) -> bool {
    e.frozen_at().is_some()
}

/// Pauses the motion where the 3D view shows it now, or runs it again from there.
fn toggle_pause(s: &mut State) {
    let Some(mut e) = s.look.env.clone() else { return };
    if paused(&e) {
        (e.paused, e.motion_time) = (Some(false), None);
    } else {
        let now = crate::scene::environment::elapsed(s).clamp(0.0, environment::MAX_MOTION_TIME);
        (e.paused, e.motion_time) = (Some(true), Some((now * 100.0).round() / 100.0));
    }
    set_env(s, Some(e));
}

fn pick_env(s: &mut State, name: &'static str) {
    set_env(s, (name != environment::OFF).then(|| Settings { name: name.into(), ..Settings::default() }));
}

/// A color the panel paints from an sRGB byte triple.
fn paint([r, g, b]: [u8; 3]) -> Color {
    let [r, g, b] = finish::linear_rgb([r, g, b]);
    Color { r, g, b, a: 1.0 }
}

fn commit_hex(s: &mut State) {
    let typed = s.look.hex.text.trim().to_owned();
    let typed = if typed.starts_with('#') { typed } else { format!("#{typed}") };
    match Choice::parse(&typed) {
        Ok(c @ Choice::Custom(_)) => set_finish(s, c),
        Ok(_) | Err(_) => s.look.error = Some("Write a color as #rrggbb".into()),
    }
}

fn hex_key(s: &mut State, k: &KeyEvent, _tx: &mut Tx) -> bool {
    match k.key {
        Key::Enter => commit_hex(s),
        Key::Escape => s.look.open = false,
        _ => return false,
    }
    true
}

/// The swatches of the selected device's body, as the panel's first row.
fn swatches(s: &State, body: &Body, t: tok::Theme) -> El {
    let on = chosen(s);
    let accent = tok::accent(0, s.dark);
    let ring = |selected: bool| if selected { (2.0, accent) } else { (1.0, t.card_border) };
    let chip = |key: String, label: String, fill: Color, selected: bool, choice: Choice| {
        let (w, c) = ring(selected);
        el().key(key)
            .role("button")
            .label(label.clone())
            .help(label)
            .checked(selected)
            .focusable(true)
            .size(SWATCH, SWATCH)
            .radius(SWATCH / 2.0)
            .fill(fill)
            .border(w, c)
            .on_press(move |s: &mut State| set_finish(s, choice.clone()))
    };
    let own = body.finish.frame_color;
    let mut r = row().gap(6.0).center_y().child(chip(
        "finish-default".into(),
        format!("{} (default)", body.name),
        Color { r: own[0], g: own[1], b: own[2], a: 1.0 },
        on == Choice::Default,
        Choice::Default,
    ));
    for sw in finish::swatches(body) {
        let selected = on == Choice::Named(sw.id.into());
        r = r.child(chip(format!("finish-{}", sw.id), sw.label.into(), paint(sw.frame), selected, Choice::Named(sw.id.into())));
    }
    r
}

fn button(key: &str, label: &str, on: bool, t: tok::Theme, dark: bool) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .checked(on)
        .focusable(true)
        .h(24.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, dark) } else { t.control_off })
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

fn stepper(key: &str, label: &str, value: String, knob: Knob, t: tok::Theme, dark: bool) -> El {
    row()
        .key(format!("env-{key}"))
        .gap(6.0)
        .center_y()
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary).min_w(86.0))
        .child(
            button(&format!("env-{key}-less"), "−", false, t, dark)
                .label(format!("Less {label}"))
                .on_press(move |s: &mut State| nudge_env(s, knob, -1)),
        )
        .child(text(value).key(format!("env-{key}-value")).font(type_::LABEL).color(t.text).min_w(64.0))
        .child(
            button(&format!("env-{key}-more"), "+", false, t, dark)
                .label(format!("More {label}"))
                .on_press(move |s: &mut State| nudge_env(s, knob, 1)),
        )
}

fn hours(h: f32) -> String {
    let m = (h * 60.0).round() as i32;
    format!("{:02}:{:02}", (m / 60) % 24, m % 60)
}

/// The panel and its button over the stage's bottom-right corner, while the 3D view shows a body.
pub fn overlay(s: &State) -> Option<El> {
    if s.media || !s.scene.view3d.on {
        return None;
    }
    let body = crate::scene::active(s)?;
    let t = tok::theme(s.dark);
    let open = s.look.open;
    let toggle = button(BUTTON_KEY, "Look", open, t, s.dark)
        .label("Case color and environment")
        .help("Case color and environment of the 3D view")
        .on_press(|s: &mut State| s.look.open = !s.look.open);
    let mut stack = col().key("look").pin(None, None, Some(INSET), Some(INSET)).gap(6.0);
    if open {
        let section = |name: &str| text(name.to_owned()).font(type_::LABEL).color(t.text_secondary);
        // A car head unit's colors are the car's: no case to choose.
        let case: Vec<El> = if body.form_factor == FormFactor::Auto {
            Vec::new()
        } else {
            vec![
                section("Case"),
                swatches(s, &body, t),
                row().gap(6.0).center_y().child(text("Custom").font(type_::LABEL).color(t.text_secondary).min_w(86.0)).child(
                    rune::text_input(&s.look.hex, type_::LABEL)
                        .key(HEX_KEY)
                        .label("Custom case color, #rrggbb")
                        .single_line()
                        .color(t.text)
                        .w(96.0)
                        .px(6.0)
                        .py(2.0)
                        .radius(radius::SM)
                        .fill(t.control_off)
                        .border(1.0, t.card_border)
                        .on_edit(|s: &mut State| &mut s.look.hex)
                        .on_input_key(hex_key),
                ),
            ]
        };
        let mut panel = col()
            .key(PANEL_KEY)
            .label("3D look")
            .role("dialog")
            .padding(10.0)
            .gap(8.0)
            .radius(radius::MD)
            .fill(t.card)
            .border(1.0, t.card_border)
            .children(case)
            .child(section("Environment"));
        let current = s.look.env.as_ref().filter(|e| !e.is_off());
        let mut chips = row()
            .gap(6.0)
            .child(button("env-off", "Off", current.is_none(), t, s.dark).on_press(|s: &mut State| pick_env(s, environment::OFF)));
        for p in environment::PRESETS {
            let name = p.name;
            let on = current.is_some_and(|e| e.name == name);
            chips = chips.child(button(&format!("env-{name}"), p.label, on, t, s.dark).on_press(move |s: &mut State| pick_env(s, name)));
        }
        panel = panel.child(chips);
        if let Some(e) = current {
            let quality = e.quality.map_or("auto", Quality::as_str);
            panel = panel
                .child(stepper("time", "Time of day", hours(time_of_day(e)), Knob::Time, t, s.dark))
                .child(stepper("sun", "Sun angle", format!("{:.0}°", e.heading.unwrap_or(0.0)), Knob::Sun, t, s.dark))
                .child(stepper("cloud", "Cloud cover", format!("{:.0}%", e.cloud_cover.unwrap_or(0.0) * 100.0), Knob::Cloud, t, s.dark))
                .child(stepper("quality", "Quality", quality.to_owned(), Knob::Quality, t, s.dark));
            // A runner's cadence, and the pause that holds a moment of any motion to inspect it, on
            // one row.
            let preset = environment::preset(&e.name);
            let mut motion = row().gap(6.0).center_y();
            let mut any = false;
            if preset.is_some_and(|p| p.motion == environment::MotionKind::Jog) {
                let cadence = e.cadence.unwrap_or(environment::jog::DEFAULT_CADENCE);
                motion = motion.child(stepper("cadence", "Cadence", format!("{cadence:.0} spm"), Knob::Cadence, t, s.dark));
                any = true;
            }
            if preset.is_some_and(|p| p.motion != environment::MotionKind::Still && p.motion != environment::MotionKind::Held) {
                let (label, help) =
                    if paused(e) { ("Run", "Run the motion again") } else { ("Pause", "Pause the motion to inspect a moment") };
                motion = motion.child(button("env-pause", label, paused(e), t, s.dark).help(help).on_press(toggle_pause));
                any = true;
            }
            if any {
                panel = panel.child(motion);
            }
        }
        if let Some(err) = &s.look.error {
            panel = panel.child(
                text(err.clone()).key("look-error").role("alert").font(type_::LABEL).color(crate::device_menu::error_color(s.dark)).wrap(),
            );
        }
        stack = stack.child(panel);
    }
    Some(stack.child(toggle))
}

fn scene(s: &mut State, finish: &str, open: bool, env: Option<Settings>) {
    crate::demo(s);
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
    s.scene.view3d.view = crate::scene::View::new(crate::scene::Preset::ThreeQuarter);
    let choice = Choice::parse(finish).expect("a scene's finish");
    let device = s.selected.clone().unwrap_or_default();
    s.look.fix(&device, choice, env.clone(), open);
    let settings = env.unwrap_or(Settings { name: environment::OFF.into(), ..Settings::default() });
    s.scene.envfx.fix(&settings);
    s.scene.envfx.set_hud("still · snapshot");
    s.look.hex = TextEdit::new("");
}

fn daylight() -> Settings {
    Settings { name: "daylight".into(), quality: Some(Quality::High), ..Settings::default() }
}

fn black(s: &mut State) {
    scene(s, "black", true, None);
}
fn white(s: &mut State) {
    scene(s, "white", true, None);
}
fn lavender(s: &mut State) {
    scene(s, "lavender", true, None);
}
fn custom(s: &mut State) {
    scene(s, "#c2410c", true, None);
}
fn environment_open(s: &mut State) {
    scene(s, "default", true, Some(Settings { time_of_day: Some(16.0), heading: Some(30.0), cloud_cover: Some(0.25), ..daylight() }));
}
/// The panel on a run, paused: the cadence and Run (#1383).
fn jogging_open(s: &mut State) {
    let run = Settings {
        name: "jogging".into(),
        paused: Some(true),
        motion_time: Some(5.0),
        quality: Some(Quality::High),
        ..Settings::default()
    };
    scene(s, "default", true, Some(run));
}

/// The headless scenes: one phone in three finishes and a custom one, and the environment picker.
pub static SCENES: [Scene; 6] = [
    ("finish-black", black),
    ("finish-white", white),
    ("finish-lavender", lavender),
    ("finish-custom", custom),
    ("look-environment", environment_open),
    ("look-jogging", jogging_open),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knobs_step_and_stay_valid() {
        let e = Settings { name: "daylight".into(), ..Settings::default() };
        assert_eq!(time_of_day(&e), 15.0, "the preset's own hour");
        assert_eq!(nudge(&e, Knob::Time, 1).time_of_day, Some(16.0));
        let late = Settings { time_of_day: Some(23.5), ..e.clone() };
        assert_eq!(nudge(&late, Knob::Time, 1).time_of_day, Some(0.5), "the day wraps");
        let early = Settings { time_of_day: Some(0.5), ..e.clone() };
        assert_eq!(nudge(&early, Knob::Time, -1).time_of_day, Some(23.5));
        let far = Settings { heading: Some(175.0), ..e.clone() };
        assert_eq!(nudge(&far, Knob::Sun, 1).heading, Some(180.0), "the angle stops at the half turn");
        assert_eq!(nudge(&e, Knob::Cloud, -1).cloud_cover, Some(0.0));
        let clouded = Settings { cloud_cover: Some(0.9), ..e.clone() };
        assert_eq!(nudge(&clouded, Knob::Cloud, 1).cloud_cover, Some(1.0));
        for knob in [Knob::Time, Knob::Sun, Knob::Cloud, Knob::Quality] {
            for dir in [-1, 1] {
                nudge(&e, knob, dir).check().unwrap_or_else(|err| panic!("{knob:?} {dir}: {err}"));
            }
        }
    }

    #[test]
    fn quality_cycles_through_auto() {
        let mut e = Settings { name: "daylight".into(), ..Settings::default() };
        let mut seen = Vec::new();
        for _ in 0..4 {
            e = nudge(&e, Knob::Quality, 1);
            seen.push(e.quality);
        }
        assert_eq!(seen, [Some(Quality::Low), Some(Quality::Medium), Some(Quality::High), None]);
        assert_eq!(nudge(&e, Knob::Quality, -1).quality, Some(Quality::High));
    }

    #[test]
    fn hours_read_as_a_clock() {
        assert_eq!((hours(0.0), hours(14.5), hours(23.99)), ("00:00".into(), "14:30".into(), "23:59".into()));
    }

    #[test]
    fn the_scenes_name_real_finishes() {
        for f in ["black", "white", "lavender"] {
            let b = sim_body::body::get("iPhone-17").expect("the demo phone");
            finish::resolve(&b, &Choice::parse(f).expect("parse")).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
    }

    fn window(scene: fn(&mut State)) -> rune::Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1340.0, 870.0), rune::Env::new(true, 2.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn said(rt: &rune::Runtime<State>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text)
    }

    fn press(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is shown"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// The panel shows the demo phone's own colors and the environments, from off to highway and jogging.
    #[test]
    fn the_panel_offers_the_bodys_finishes_and_the_environments() {
        let rt = window(black);
        for key in [
            "finish-default",
            "finish-black",
            "finish-white",
            "finish-mist-blue",
            "finish-sage",
            "finish-lavender",
            HEX_KEY,
            "env-off",
            "env-daylight",
            "env-sunlight",
            "env-highway",
            "env-jogging",
        ] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        assert!(rt.find("finish-deep-blue").is_none(), "another body's color");
        assert!(rt.find("env-time").is_none(), "no knobs while the environment is off");
    }

    /// A press on a swatch dresses the body in that color, and Default puts its own back.
    #[test]
    fn a_swatch_changes_the_drawn_finish_and_default_restores_it() {
        let mut rt = window(black);
        let own = crate::scene::body_for(&rt.state).expect("body");
        let drawn = |rt: &rune::Runtime<State>| styled(&rt.state, crate::scene::body_for(&rt.state).expect("body")).finish;
        assert_eq!(drawn(&rt).frame_color, finish::resolve(&own, &Choice::Named("black".into())).expect("black").frame_color);
        press(&mut rt, "finish-lavender");
        assert_eq!(chosen(&rt.state), Choice::Named("lavender".into()));
        let lavender = finish::resolve(&own, &Choice::Named("lavender".into())).expect("lavender");
        assert_eq!(drawn(&rt), lavender);
        assert_ne!(drawn(&rt).frame_color, own.finish.frame_color);
        press(&mut rt, "finish-default");
        assert_eq!(drawn(&rt), own.finish);
    }

    /// A typed `#rrggbb` is a custom finish; anything else says how to write one.
    #[test]
    fn a_typed_color_is_a_custom_finish() {
        let mut s = crate::init();
        custom(&mut s);
        s.look.hex = TextEdit::new("0a141e");
        commit_hex(&mut s);
        assert_eq!(chosen(&s), Choice::Custom([10, 20, 30]));
        s.look.hex = TextEdit::new("mauve");
        commit_hex(&mut s);
        assert_eq!(chosen(&s), Choice::Custom([10, 20, 30]), "a bad color changes nothing");
        assert!(s.look.error.as_deref().is_some_and(|e| e.contains("#rrggbb")));
    }

    /// Picking an environment shows its knobs; each moves the setting; Off clears them.
    #[test]
    fn the_environment_picker_sets_a_place_and_its_knobs() {
        let mut rt = window(black);
        press(&mut rt, "env-sunlight");
        assert_eq!(rt.state.look.env.as_ref().map(|e| e.name.as_str()), Some("sunlight"));
        assert_eq!(said(&rt, "env-time-value").as_deref(), Some("14:30"));
        press(&mut rt, "env-time-more");
        assert_eq!(said(&rt, "env-time-value").as_deref(), Some("15:30"));
        press(&mut rt, "env-cloud-more");
        press(&mut rt, "env-sun-less");
        press(&mut rt, "env-quality-more");
        let e = rt.state.look.env.clone().expect("environment");
        assert_eq!((e.cloud_cover, e.heading, e.quality), (Some(0.25), Some(-15.0), Some(Quality::Low)));
        assert!(rt.state.scene.envfx.resolved().is_some(), "the 3D view's lighting follows");
        press(&mut rt, "env-off");
        assert!(rt.state.look.env.is_none() && rt.find("env-time").is_none());
        assert!(rt.state.scene.envfx.resolved().is_none());
    }

    /// #1566: a Look click on a panel that isn't pinned (a headless scene that doesn't fix it, or
    /// the live window) saves into the state directory the window resolves and nowhere else: with
    /// none resolved (every test's default) it is refused and nothing is written, not even into
    /// the test process's private folder; with a folder named, both files land there.
    #[test]
    fn a_look_click_saves_only_into_the_state_dir_the_window_resolves() {
        let mut rt = window(black);
        rt.state.look.fixed = false;
        let device = rt.state.selected.clone().expect("a selected device");
        let private = sim_api::EnvironmentStore::at(crate::state_dir::tests::api_dir().join("environment"));
        press(&mut rt, "env-sunlight");
        assert!(rt.state.look.error.as_deref().is_some_and(|e| e.contains("no state directory")), "{:?}", rt.state.look.error);
        assert_eq!(private.read(&device).expect("read"), None, "nothing written for the API either");

        let dir = std::env::temp_dir().join(format!("simee-desktop-look-writes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = crate::state_dir::for_test(&dir);
        press(&mut rt, "env-sunlight");
        press(&mut rt, "finish-lavender");
        assert_eq!(rt.state.look.error, None);
        let saved = sim_api::EnvironmentStore::at(dir.join("environment")).read(&device).expect("read");
        assert_eq!(saved.map(|e| e.name), Some("sunlight".into()));
        assert_eq!(FinishStore::at(dir.join("finish")).read(&device).expect("read"), Choice::Named("lavender".into()));
        assert_eq!(private.read(&device).expect("read"), None, "only the named folder");
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Jogging (#1383) adds a cadence and a pause; the pause holds the moment the view shows and Run
    /// lets it go again.
    #[test]
    fn jogging_offers_a_cadence_and_a_pause() {
        let mut rt = window(black);
        press(&mut rt, "env-jogging");
        assert_eq!(said(&rt, "env-cadence-value").as_deref(), Some("170 spm"));
        // The panel grows by a row with an animation: let it settle before pressing in it.
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        press(&mut rt, "env-cadence-more");
        assert_eq!(rt.state.look.env.as_ref().and_then(|e| e.cadence), Some(180.0));
        assert!(rt.state.scene.envfx.resolved().is_some_and(|r| r.motion.moves()), "running");
        press(&mut rt, "env-pause");
        let e = rt.state.look.env.clone().expect("environment");
        assert_eq!(e.paused, Some(true));
        assert!(e.motion_time.is_some());
        assert!(rt.state.scene.envfx.resolved().is_some_and(|r| !r.motion.moves()), "paused");
        press(&mut rt, "env-pause");
        let e = rt.state.look.env.clone().expect("environment");
        assert_eq!((e.paused, e.motion_time), (Some(false), None));
        assert!(rt.state.scene.envfx.resolved().is_some_and(|r| r.motion.moves()), "running again");
        // Direct sunlight holds still already: no pause, no cadence.
        press(&mut rt, "env-sunlight");
        assert!(rt.find("env-pause").is_none() && rt.find("env-cadence").is_none());
        // The forest's walk moves: a pause, no cadence.
        press(&mut rt, "env-forest");
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("env-pause").is_some() && rt.find("env-cadence").is_none());
    }

    /// The button opens and closes the panel; off 3D, or for a device with no body, nothing shows.
    #[test]
    fn the_button_opens_the_panel_only_in_the_3d_view() {
        let mut rt = window(black);
        press(&mut rt, BUTTON_KEY);
        assert!(rt.find(PANEL_KEY).is_none());
        press(&mut rt, BUTTON_KEY);
        assert!(rt.find(PANEL_KEY).is_some());
        let flat = window(crate::demo);
        assert!(flat.find(BUTTON_KEY).is_none(), "the flat view has no look");
    }

    /// The scenes' finishes are the iPhone 17's own list, so each one headlessly draws.
    #[test]
    fn every_scene_builds_a_window() {
        for (name, scene) in SCENES {
            let rt = window(scene);
            assert!(rt.find(PANEL_KEY).is_some(), "{name}");
        }
    }

    /// #1457: a split view's panes each draw their own device's case color, whichever device the
    /// window has selected; a car head unit is never repainted.
    #[test]
    fn every_pane_is_drawn_in_its_own_devices_finish() {
        let mut s = crate::init();
        crate::split_view::split_3d_scene(&mut s);
        let panes = crate::split_view::scenes(&s);
        let pane = panes.iter().find(|p| !p.focused).expect("the Pixel's own scene");
        assert_ne!(s.selected.as_deref(), Some(pane.device.as_str()), "another device than the selected one");
        s.look.fixed = true;
        s.look.finishes.set(pane.device.clone(), Choice::Named("peony".into()));
        let drawn = styled_for(&s, &pane.device, pane.body.clone());
        let peony = finish::resolve(&pane.body, &Choice::Named("peony".into())).expect("peony");
        assert_eq!(drawn.finish, peony);
        assert_ne!(drawn.finish, pane.body.finish);
        let selected = s.selected.clone().expect("a selected device");
        let own = sim_body::body::get("iPhone-17").expect("phone");
        assert_eq!(styled_for(&s, &selected, Arc::clone(&own)).finish, own.finish, "the selected device chose nothing");
        // The dressed body is built once and shared.
        assert!(Arc::ptr_eq(&drawn, &styled_for(&s, &pane.device, pane.body.clone())));
    }

    #[test]
    fn a_head_unit_keeps_the_cars_colors() {
        let mut s = crate::init();
        s.look.fixed = true;
        s.look.finishes.set("A1".into(), Choice::Custom([200, 10, 10]));
        let unit = sim_body::body::get(crate::scene::CARPLAY_BODY).expect("head unit");
        assert!(Arc::ptr_eq(&styled_for(&s, "A1", Arc::clone(&unit)), &unit));
        let phone = sim_body::body::get("iPhone-17").expect("phone");
        assert_eq!(styled_for(&s, "A1", Arc::clone(&phone)).finish.frame_color, finish::linear_rgb([200, 10, 10]));
    }

    /// A saved name the device's body isn't sold in draws the body's own, every frame the same.
    #[test]
    fn a_color_the_body_is_not_sold_in_draws_the_default() {
        let mut s = crate::init();
        s.look.finishes.set("A1".into(), Choice::Named("peony".into()));
        let phone = sim_body::body::get("iPhone-17").expect("phone");
        assert!(Arc::ptr_eq(&styled_for(&s, "A1", Arc::clone(&phone)), &phone));
        assert!(Arc::ptr_eq(&styled_for(&s, "A1", Arc::clone(&phone)), &phone));
    }

    /// #1515: a window's finishes (a pop-out's own) are read from each shown device's file and
    /// forgotten for a device no longer shown.
    #[test]
    fn finishes_read_each_shown_devices_file_and_forget_the_rest() {
        let dir = std::env::temp_dir().join(format!("simee-desktop-finishes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FinishStore::at(&dir);
        store.write("pixel_9", &Choice::Named("peony".into())).expect("write");
        let mut f = Finishes::default();
        let shown = ["pixel_9".to_owned(), "A1".to_owned()];
        assert!(f.refresh(&shown, Some(&store)), "a color was read");
        assert_eq!(f.choice("pixel_9"), Some(&Choice::Named("peony".into())));
        assert_eq!(f.choice("A1"), None, "none saved: the body's own");
        assert!(!f.refresh(&shown, Some(&store)), "nothing changed");
        f.refresh(&shown[1..], Some(&store));
        assert!(!f.entries.contains_key("pixel_9"), "no longer shown: forgotten");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With no 3D view showing, the poll reads nothing.
    #[test]
    fn the_poll_sleeps_while_no_3d_view_shows() {
        let mut s = crate::init();
        crate::demo(&mut s);
        assert!(!s.scene.view3d.on);
        assert!(!poll(&mut s, 10.0));
        assert!(s.look.finishes.entries.is_empty() && s.look.checked == 0.0, "nothing was looked at");
    }
}
