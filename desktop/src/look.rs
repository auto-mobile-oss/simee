//! The 3D view's look (#1471): the case color of the device on the stage and the environment it is
//! lit by, picked from a panel over the stage's bottom-right corner while the 3D view shows.
//!
//! - **Case:** a swatch for each finish the body is sold in (`sim_core::finish`), the body's own
//!   (`Default`) and a `#rrggbb` field. The choice is the API's `device_finish`, saved per device
//!   under `<state dir>/finish/`, so the CLI, an agent and this panel set the same thing, and it
//!   survives a relaunch. [`styled`] is the one call the scene's job makes: the body with that
//!   finish, the body itself when nothing is chosen.
//! - **Environment:** off, daylight or direct sunlight, and the knobs that matter for each: time of
//!   day, sun angle (the heading), cloud cover and render quality. It is the API's `environment`,
//!   saved per device under `<state dir>/environment/`; the 3D view reads it from there
//!   (`scene::environment`).
//!
//! The panel lives apart from the scene and the toolbar: [`Look`] in the window's state, [`poll`]
//! beside the environment's, [`overlay`] in the stage and [`styled`] in the scene's job are its
//! whole wiring. A headless scene or a test pins its choices in memory ([`Look::fix`]) and never
//! touches the disk.

use std::sync::Arc;
use std::time::SystemTime;

use rune::tok::{self, radius, type_};
use rune::{Color, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use sim_api::{EnvironmentStore, FinishStore};
use sim_core::body::Body;
use sim_core::environment::{self, Quality, Settings};
use sim_core::finish::{self, Choice};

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

/// The window's look state.
#[derive(Debug, Default)]
pub struct Look {
    open: bool,
    /// The device the choices were read for, and when each file last changed.
    device: Option<String>,
    finish_stamp: Option<SystemTime>,
    env_stamp: Option<SystemTime>,
    checked: f64,
    /// A headless scene's or test's choices: the disk is never read or written.
    fixed: bool,
    finish: Option<Choice>,
    /// The saved environment (none: off).
    env: Option<Settings>,
    /// The body drawn in the finish, kept while the choice and the body stay the same.
    styled: Option<(String, Choice, Arc<Body>)>,
    hex: TextEdit,
    error: Option<String>,
}

impl Look {
    /// Pins a finish and an environment for a headless scene.
    pub fn fix(&mut self, finish: Choice, env: Option<Settings>, open: bool) {
        self.fixed = true;
        self.finish = Some(finish);
        self.env = env;
        self.open = open;
    }

    fn choice(&self) -> Choice {
        self.finish.clone().unwrap_or(Choice::Default)
    }
}

fn finish_store() -> Option<FinishStore> {
    sim_api::state_dir().map(|d| FinishStore::at(d.join("finish")))
}

fn env_store() -> Option<EnvironmentStore> {
    sim_api::state_dir().map(|d| EnvironmentStore::at(d.join("environment")))
}

/// The selected device's body in its chosen finish. The body itself with none chosen, or when its
/// body isn't offered the choice (a device type the saved name doesn't belong to).
pub fn styled(s: &State, body: Arc<Body>) -> Arc<Body> {
    let choice = s.look.choice();
    if choice == Choice::Default {
        return body;
    }
    if let Some((id, c, b)) = &s.look.styled
        && *id == body.id
        && *c == choice
    {
        return Arc::clone(b);
    }
    dress(&body, &choice).unwrap_or(body)
}

fn dress(body: &Arc<Body>, choice: &Choice) -> Option<Arc<Body>> {
    let finish = finish::resolve(body, choice).ok()?;
    Some(Arc::new(Body { finish, ..(**body).clone() }))
}

/// Reads the saved choices of the selected device when they change. Returns whether the window
/// needs a redraw.
pub fn poll(s: &mut State, t: f64, _tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.look.fixed && t - s.look.checked >= CHECK {
        s.look.checked = t;
        let device = s.selected.clone();
        let (fs, es) = (finish_store(), env_store());
        let fstamp = device.as_deref().zip(fs.as_ref()).and_then(|(d, st)| st.modified(d));
        let estamp = device.as_deref().zip(es.as_ref()).and_then(|(d, st)| st.modified(d));
        if device != s.look.device || fstamp != s.look.finish_stamp || estamp != s.look.env_stamp {
            let choice = device.as_deref().zip(fs.as_ref()).and_then(|(d, st)| st.read(d).ok());
            let env = device.as_deref().zip(es.as_ref()).and_then(|(d, st)| st.read(d).ok().flatten()).filter(|e| !e.is_off());
            changed = choice.clone().unwrap_or(Choice::Default) != s.look.choice() || env != s.look.env;
            s.look.finish = choice;
            s.look.env = env;
            s.look.error = None;
            (s.look.device, s.look.finish_stamp, s.look.env_stamp) = (device, fstamp, estamp);
        }
    }
    // Dress the body once per choice, so the scene's job only looks it up.
    if let (Some(choice), Some(body)) = (s.look.finish.clone().filter(|c| *c != Choice::Default), crate::scene::body_for(s)) {
        let fresh = s.look.styled.as_ref().is_some_and(|(id, c, _)| *id == body.id && *c == choice);
        if !fresh {
            s.look.styled = dress(&body, &choice).map(|b| (body.id.clone(), choice, b));
            changed = true;
        }
    }
    changed
}

/// Sets the selected device's finish: saved (unless pinned) and drawn from the next frame.
fn set_finish(s: &mut State, choice: Choice) {
    s.look.error = None;
    if !s.look.fixed {
        let saved = s.selected.as_deref().zip(finish_store()).map(|(d, st)| st.write(d, &choice));
        match saved {
            Some(Ok(())) => {}
            Some(Err(e)) => return s.look.error = Some(e),
            None => return s.look.error = Some("no state directory: set HOME or SIMEE_STATE_DIR".into()),
        }
    }
    s.look.finish = Some(choice);
}

/// Sets the selected device's environment (none: off).
fn set_env(s: &mut State, env: Option<Settings>) {
    s.look.error = None;
    let settings = env.clone().unwrap_or(Settings { name: environment::OFF.into(), ..Settings::default() });
    if s.look.fixed {
        s.envfx.fix(&settings);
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
}

/// Hours a press of the time knob moves.
const TIME_STEP: f32 = 1.0;
/// Degrees a press of the sun angle moves.
const SUN_STEP: f32 = 15.0;
/// What a press of the cloud knob moves, 0..1.
const CLOUD_STEP: f32 = 0.25;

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
    let on = s.look.choice();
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
    if s.media || !s.view3d.on {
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
        let mut panel = col()
            .key(PANEL_KEY)
            .label("3D look")
            .role("dialog")
            .padding(10.0)
            .gap(8.0)
            .radius(radius::MD)
            .fill(t.card)
            .border(1.0, t.card_border)
            .child(section("Case"))
            .child(swatches(s, &body, t))
            .child(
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
            )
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
    s.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
    s.view3d.view = crate::scene::View::new(crate::scene::Preset::ThreeQuarter);
    let choice = Choice::parse(finish).expect("a scene's finish");
    s.look.fix(choice, env.clone(), open);
    let settings = env.unwrap_or(Settings { name: environment::OFF.into(), ..Settings::default() });
    s.envfx.fix(&settings);
    s.envfx.set_hud("still · snapshot");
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

/// The headless scenes: one phone in three finishes and a custom one, and the environment picker.
pub static SCENES: [Scene; 5] = [
    ("finish-black", black),
    ("finish-white", white),
    ("finish-lavender", lavender),
    ("finish-custom", custom),
    ("look-environment", environment_open),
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
            let b = sim_core::body::get("iPhone-17").expect("the demo phone");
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

    /// The panel shows the demo phone's own colors and the environment's off/daylight/sunlight.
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
        assert_eq!(rt.state.look.choice(), Choice::Named("lavender".into()));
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
        assert_eq!(s.look.choice(), Choice::Custom([10, 20, 30]));
        s.look.hex = TextEdit::new("mauve");
        commit_hex(&mut s);
        assert_eq!(s.look.choice(), Choice::Custom([10, 20, 30]), "a bad color changes nothing");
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
        assert!(rt.state.envfx.resolved().is_some(), "the 3D view's lighting follows");
        press(&mut rt, "env-off");
        assert!(rt.state.look.env.is_none() && rt.find("env-time").is_none());
        assert!(rt.state.envfx.resolved().is_none());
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
}
