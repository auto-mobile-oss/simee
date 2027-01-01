//! A recording's device in 3D in the player (#6297): which body it is, the moment that is drawn, the camera, and the
//! touches on the glass. Names and behavior are the web player's (docs/web-player.md): the view is `auto`, `3d` or
//! `2d`, and the camera moves by itself until a hand moves it.
//!
//! No GPU here: [`Solid::played`] is what the window's compositor is given (`simee-scene`'s `gpu::played`). Pictures
//! and hinge are always of one recorded time ([`drawn_time`]), also while a seek's frame is still being decoded.

use std::collections::VecDeque;
use std::sync::Arc;

use rune::{El, MagnifyEvent, Mods, Phase, WheelEvent};
use sim_body::body::{self, Body, Display, Mesh, Recorded};
use sim_body::scene::View;
use sim_body::scene::frame as place;
use sim_body::scene::glasses::{Glasses, Held};
use sim_body::scene::pick::Target;
use sim_body::scene::viewer::{At, Mode, Script, Viewer};
use sim_core::form_factor::{FormFactor, Kind, matrix};
use sim_core::frame::Frame;
use sim_core::rotation::Rotation;
use sim_recording::playback::picture_at;
use sim_recording::recording::device_state::{DeviceStates, Screen};
use sim_recording::recording::touch::{self, Gestures, Style};
use sim_recording::recording::{Device as ManifestDevice, Picture};
use simee_scene::gpu::played::Played;

use crate::storyboard::Source;

/// Which view the player is asked for, kept from one recording to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Asked {
    /// 3D where a GPU draws it, else flat.
    #[default]
    Auto,
    Solid,
    Flat,
}

/// Why `auto` stays flat on a CPU adapter: every frame would be a wait.
pub const SLOW: &str = "This host would draw 3D without a graphics card, which is slow";
/// Why a recording can't be drawn in 3D: no body for its device.
pub const NO_BODY: &str = "simee has no 3D body for this recording's device";

/// Whether 3D shows, and if not, why where it isn't simply what was asked for.
pub fn shows(asked: Asked, supported: bool, software: bool, has_body: bool) -> Result<(), Option<&'static str>> {
    match asked {
        Asked::Flat => Err(None),
        _ if !supported => Err(Some(crate::scene::UNAVAILABLE)),
        _ if !has_body => Err(Some(NO_BODY)),
        Asked::Auto if software => Err(Some(SLOW)),
        _ => Ok(()),
    }
}

/// What the camera is told by a key or a button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    /// It moves by itself again: by the script, where there is one.
    Follow,
    Look(View),
    /// By points, as a drag of them.
    Orbit(f32, f32),
    Pan(f32, f32),
    /// By stops.
    Zoom(f32),
}

/// A key's points and stops.
const STEP: f32 = 12.0;
const STOPS: f32 = 0.25;

/// The camera's keys, which the transport leaves free: 1, 2, 4 and 5 are the live view's ⌘1, ⌘2, ⌘4 and ⌘5
/// (`scene::Command::for_key`), and 3, whose ⌘3 is the switch, is its ⌘0. Shift pans where it would orbit.
pub fn move_for(key: char, shift: bool) -> Option<Move> {
    let go = |x, y| Some(if shift { Move::Pan(x, y) } else { Move::Orbit(x, y) });
    match key.to_ascii_lowercase() {
        '1' => Some(Move::Look(View::ThreeQuarter)),
        '2' => Some(Move::Look(View::Front)),
        '3' => Some(Move::Look(View::Face)),
        '4' => Some(Move::Look(View::Side)),
        '5' => Some(Move::Look(View::Back)),
        'c' => Some(Move::Follow),
        'a' => go(-STEP, 0.0),
        'd' => go(STEP, 0.0),
        'w' => go(0.0, -STEP),
        's' => go(0.0, STEP),
        '+' | '=' => Some(Move::Zoom(STOPS)),
        '-' => Some(Move::Zoom(-STOPS)),
        _ => None,
    }
}

/// The recorded device's screens in their own pixels, which the touches are in: by name where there are two, and the one
/// it started with.
#[derive(Clone, Debug, Default)]
pub struct Screens {
    displays: Vec<(String, (u32, u32))>,
    screen: Option<(u32, u32)>,
}

impl Screens {
    pub fn of(d: &ManifestDevice) -> Screens {
        Screens {
            displays: d.displays.iter().map(|p| (p.name.clone(), (p.width, p.height))).collect(),
            screen: d.screen.as_ref().map(|s| (s.width, s.height)),
        }
    }

    fn named(&self, name: &str) -> Option<(u32, u32)> {
        self.displays.iter().find(|(n, _)| n == name).map(|(_, px)| *px)
    }

    /// The pixels the touches on `live`'s picture are in, where `live` isn't known on the screen `picture` names. The
    /// picture itself may be smaller: `shown` is its size on screen, which says how it lies.
    pub fn touch_space(&self, live: Option<Display>, picture: Option<&Picture>, shown: (u32, u32)) -> (f32, f32) {
        let live = live.map(|d| if d == Display::Outer { "outer" } else { "inner" });
        let own = live.or_else(|| picture?.display.as_deref()).and_then(|name| self.named(name));
        let encoded = picture.map(|p| (p.width, p.height));
        let some = |(w, h): &(u32, u32)| *w > 0 && *h > 0;
        let (w, h) = own.or(self.screen).filter(some).or(encoded.filter(some)).unwrap_or(shown);
        let turned = (shown.0 > shown.1) != (w > h);
        if turned { (h as f32, w as f32) } else { (w as f32, h as f32) }
    }
}

/// Since when the screen at `t_ns` has shown as it does then: the last time another one took its place, or it turned.
/// A touch from before lies in other pixels.
pub fn shown_since(pictures: &[Picture], t_ns: u64) -> u64 {
    let Some(now) = picture_at(pictures, t_ns) else { return 0 };
    let Some(at) = pictures.iter().position(|p| std::ptr::eq(p, now)) else { return 0 };
    let same = |p: &&Picture| (&p.display, p.width, p.height) == (&now.display, now.width, now.height);
    let run = pictures[..=at].iter().rev().take_while(same).count();
    // The first one has shown all along.
    if run > at { 0 } else { pictures[at + 1 - run].t_ns }
}

/// The recorded device, read once when the recording opens.
#[derive(Clone, Debug)]
pub struct Device {
    pub body: Arc<Body>,
    /// Its id and its name, by which a script may call it.
    names: [String; 2],
    states: DeviceStates,
    screens: Screens,
}

impl Device {
    /// None for a device simee has no body for.
    pub fn of(d: &ManifestDevice, states: DeviceStates) -> Option<Device> {
        let screens = Screens::of(d);
        let recorded = Recorded {
            names: [d.id.clone(), d.name.clone()],
            platform: d.platform,
            kind: kind(d),
            screen: d.screen.as_ref().map(|s| ((s.width, s.height), s.scale)),
            outer: screens.named("outer"),
            inner: screens.named("inner"),
        };
        let names = recorded.names.clone();
        Some(Device { body: recorded.body()?, names, states, screens })
    }

    /// How it was held at `t_ns`.
    fn held(&self, t_ns: u64) -> Held {
        sim_api::held_at(&self.states, t_ns)
    }

    /// Whether the screen was off at any time after `from` up to `to`: what a glass had shown is gone then.
    fn went_dark(&self, from: u64, to: u64) -> bool {
        let ns = |t| i64::try_from(t).unwrap_or(i64::MAX);
        self.states.rows().iter().any(|r| r.t > ns(from) && r.t <= ns(to) && r.state.screen == Some(Screen::Off))
    }
}

/// What kind of device it is: its platform with its form factor, or the first one its sub-platform has.
fn kind(d: &ManifestDevice) -> Option<Kind> {
    if let (Some(platform), Some(form_factor)) = (d.platform, d.form_factor) {
        return Kind::new(platform, form_factor).ok();
    }
    let (sub, platform, factor): (_, _, Option<FormFactor>) = (d.sub_platform?, d.platform, d.form_factor);
    let ours = |k: &Kind| platform.is_none_or(|p| p == k.platform) && factor.is_none_or(|f| f == k.form_factor);
    matrix().into_iter().filter_map(|(.., kind)| kind.ok()).find(|k| k.sub_platform == sub && ours(k))
}

/// The pictures of one frame of the video.
#[derive(Clone)]
pub struct Glass {
    /// The screen in use; none where the recording doesn't say, and then the picture's shape does.
    pub live: Option<Display>,
    /// Its picture, without the video's bars.
    pub first: Arc<Frame>,
    /// The last picture of the other screen.
    pub other: Option<Arc<Frame>>,
}

/// The time to draw with the frame shown from `from` to before `until`: the cursor's while it is there. While the frame
/// for the cursor is still coming it is a time this frame was on screen at: where playback `ran` past it, its last one;
/// after a seek the one drawn `last`, if it was this frame's, and its first one if not.
pub fn drawn_time(last: Option<u64>, cursor: u64, (from, until): (u64, u64), ran: bool) -> u64 {
    let end = until.saturating_sub(1).max(from);
    if (from..=end).contains(&cursor) {
        return cursor;
    }
    if ran && cursor > end {
        return end;
    }
    last.filter(|t| (from..=end).contains(t)).unwrap_or(from)
}

/// A touch on the glass, as lines in the slot's points.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    /// The ring, in pieces where the body hides some of it, and the trail of a swipe.
    pub ring: Vec<Vec<[f32; 2]>>,
    pub trail: Vec<Vec<[f32; 2]>>,
    pub alpha: f32,
}

/// Straight pieces of a ring, and the most points of a trail.
const RING: usize = 32;
const TRAIL: usize = 32;

/// The runs of places that are seen, of two or more.
fn runs(places: &[Option<[f32; 2]>]) -> Vec<Vec<[f32; 2]>> {
    places.split(Option::is_none).map(|run| run.iter().flatten().copied().collect::<Vec<_>>()).filter(|run| run.len() > 1).collect()
}

/// At most `most` of `points`, the first and the last among them.
fn thinned<T: Copy>(points: &[T], most: usize) -> Vec<T> {
    if points.len() <= most {
        return points.to_vec();
    }
    (0..most).map(|i| points[i * (points.len() - 1) / (most - 1)]).collect()
}

/// The `touches` on `played`'s live glass, whose picture they are on in pixels of `space`.
fn marks(touches: &[touch::Mark], space: (f32, f32), played: &Played, size: [f32; 2]) -> Vec<Mark> {
    if touches.is_empty() {
        return Vec::new();
    }
    let Some(pick) = played.pick((size[0], size[1])) else { return Vec::new() };
    let (w, h) = space;
    let uv = |p: [f64; 2]| [p[0] as f32 / w, p[1] as f32 / h];
    let seen = |uvs: Vec<[f32; 2]>| runs(&pick.places(Target::Device, &uvs));
    let drawn = touches.iter().map(|m| {
        let ([u, v], r) = (uv(m.at), m.size / 2.0);
        let ring = (0..=RING).map(|i| {
            let (sin, cos) = (i as f32 / RING as f32 * std::f32::consts::TAU).sin_cos();
            [u + r * cos, v + r * w / h * sin]
        });
        let trail = thinned(&m.trail, TRAIL).into_iter().map(uv).collect();
        Mark { ring: seen(ring.collect()), trail: seen(trail), alpha: m.alpha.clamp(0.0, 1.0) }
    });
    drawn.filter(|m| !m.ring.is_empty() || !m.trail.is_empty()).collect()
}

/// What of the session a moment is drawn from.
pub struct Given<'a> {
    pub cursor: u64,
    /// Playback brought the cursor there, not a seek whose frame is still to come.
    pub ran: bool,
    /// The frames' times.
    pub times: &'a [u64],
    pub pictures: &'a [Picture],
    pub touches: &'a Gestures,
    pub style: Option<&'a Style>,
}

/// A press on the slot that moves the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grab {
    pan: bool,
    /// How far it went by the last event; it turns nothing before [`SLOP`].
    done: [f32; 2],
    moved: bool,
}

/// Points a press may travel before it is a drag.
const SLOP: f32 = 4.0;

/// The player's 3D view of one recording.
pub struct Solid {
    pub device: Arc<Device>,
    mesh: Arc<Mesh>,
    viewer: Viewer,
    /// The script that moves the camera, and the load it came from ([`Source::load`]).
    script: Option<Script>,
    load: Option<u64>,
    /// What of it isn't drawn, or why none of it is.
    said: Option<String>,
    /// The slot, in points.
    slot: [f32; 2],
    /// The pictures shown, and the frame they are of.
    glass: Option<(usize, Glass)>,
    /// The time last drawn, and what is drawn now.
    drawn: Option<(u64, Played)>,
    marks: Vec<Mark>,
    grab: Option<Grab>,
    /// A scroll goes on, so its momentum may.
    scrolling: bool,
}

impl Solid {
    pub fn new(device: Arc<Device>) -> Solid {
        let mesh = body::cached_mesh_at(&device.body, crate::scene::default_detail(&device.body));
        let viewer = Viewer::new(device.body.clone(), mesh.clone());
        // Until the first layout says: any size of a usual shape.
        let slot = [960.0, 600.0];
        Solid {
            device,
            mesh,
            viewer,
            script: None,
            load: None,
            said: None,
            slot,
            glass: None,
            drawn: None,
            marks: Vec::new(),
            grab: None,
            scrolling: false,
        }
    }

    pub fn set_still(&mut self, still: bool) {
        self.viewer.set_still(still);
    }

    /// The pictures of frame `index` are there.
    pub fn show(&mut self, index: usize, glass: Glass) {
        self.glass = Some((index, glass));
    }

    /// The frame its pictures are of.
    pub fn index(&self) -> Option<usize> {
        self.glass.as_ref().map(|(i, _)| *i)
    }

    /// Lets go of the pictures: the view is flat. The camera stays as it is.
    pub fn clear(&mut self) {
        (self.glass, self.drawn, self.grab) = (None, None, None);
        self.marks.clear();
    }

    /// What to draw; none until the first pictures came.
    pub fn played(&self) -> Option<&Played> {
        self.drawn.as_ref().map(|(_, p)| p)
    }

    /// The recorded time that is drawn.
    pub fn time(&self) -> Option<u64> {
        self.drawn.as_ref().map(|(t, _)| *t)
    }

    /// The script the camera plays from now on, on the recording's clock; none leaves it to follow the device. A camera
    /// moved by hand stays where it is, also for the first script, and [`Move::Follow`] takes up the script.
    pub fn set_script(&mut self, source: Option<&Source>, now: f64) {
        // One that can't play isn't read again either.
        if std::mem::replace(&mut self.load, source.map(|s| s.load)) == source.map(|s| s.load) {
            return;
        }
        let Some(Source { script, .. }) = source else {
            (self.script, self.said) = (None, None);
            if self.viewer.mode() == Mode::Script {
                self.viewer.auto(now);
            }
            return;
        };
        let device = &self.device;
        let names = device.names.each_ref().map(String::as_str);
        let angle = |ms: u64| device.held(ms.saturating_mul(1_000_000)).hinge(&device.body, None);
        match Script::read(script, &device.body, &names, angle) {
            Ok(script) => {
                self.said = (!script.skipped().is_empty()).then(|| format!("Camera script: {}", script.skipped().join("; ")));
                self.script = Some(script.clone());
                if self.viewer.mode() != Mode::Free {
                    self.viewer.script(script, now);
                }
            }
            // The one before plays on, as in the Storyboard pane.
            Err(why) => self.said = Some(format!("Camera script: {why}")),
        }
    }

    /// What to say of the script.
    pub fn said(&self) -> Option<&str> {
        self.said.as_deref()
    }

    pub fn has_script(&self) -> bool {
        self.script.is_some()
    }

    /// Whether the camera moves by itself.
    pub fn follows(&self) -> bool {
        self.viewer.mode() != Mode::Free
    }

    pub fn moving(&self, now: f64) -> bool {
        self.viewer.moving(now)
    }

    /// Works out the moment to draw at `now`, the window's seconds. Whether it is another one.
    pub fn update(&mut self, g: &Given<'_>, now: f64) -> bool {
        let Some((index, glass)) = &self.glass else { return false };
        let from = g.times.get(*index).copied().unwrap_or(0);
        // Before the first frame it is shown already.
        let begins = if *index == 0 { 0 } else { from };
        let until = g.times.get(index + 1).copied().unwrap_or(u64::MAX);
        let t_ns = drawn_time(self.time(), g.cursor, (begins, until), g.ran);
        let held = self.device.held(t_ns);
        let body = &self.device.body;
        let size = (glass.first.width, glass.first.height);
        // Without a screen's name there is no fold either: the hinge rests where that screen is used.
        let recorded = glass.live.and_then(|_| held.hinge(body, None));
        let Some(live) = glass.live.or_else(|| place::place(body, size, Rotation::Deg0).map(|p| p.display)) else {
            return self.drop_drawn();
        };
        let other = glass.other.as_ref().filter(|_| held.on && !self.device.went_dark(from, t_ns));
        let Some(glasses) = Glasses::new(body, (live, size), other.map(|f| (f.width, f.height)), recorded, held.on) else {
            return self.drop_drawn();
        };
        let slot = (self.slot[0], self.slot[1]);
        let pose = self.viewer.at(&At { time_ns: t_ns, now_s: now, live: glasses.live, recorded, size: slot });
        // A script may turn the hinge, as in a take.
        let glasses = match pose.hinge.and_then(|_| held.hinge(body, pose.hinge)) {
            Some(hinge) => Glasses::new(body, (live, size), other.map(|f| (f.width, f.height)), Some(hinge), held.on).unwrap_or(glasses),
            None => glasses,
        };
        let played = Played {
            body: body.clone(),
            mesh: self.mesh.clone(),
            glasses,
            pose,
            live: held.on.then(|| glass.first.clone()),
            other: other.cloned(),
        };
        let marks = match g.style.filter(|_| held.on) {
            Some(style) => {
                let space = self.device.screens.touch_space(glass.live, picture_at(g.pictures, from), size);
                let ns = |t| i64::try_from(t).unwrap_or(i64::MAX);
                let touches = g.touches.marks_since(style, ns(t_ns), ns(shown_since(g.pictures, from)));
                marks(&touches, space, &played, self.slot)
            }
            None => Vec::new(),
        };
        let same = |f: &Option<Arc<Frame>>, o: &Option<Arc<Frame>>| f.as_ref().map(Arc::as_ptr) == o.as_ref().map(Arc::as_ptr);
        let old = self.drawn.as_ref().is_some_and(|(_, p)| {
            p.glasses == played.glasses && p.pose == played.pose && same(&p.live, &played.live) && same(&p.other, &played.other)
        });
        let changed = !old || marks != self.marks;
        (self.drawn, self.marks) = (Some((t_ns, played)), marks);
        changed
    }

    fn drop_drawn(&mut self) -> bool {
        self.marks.clear();
        self.drawn.take().is_some()
    }

    // ----- the camera

    pub fn go(&mut self, m: Move, now: f64) {
        self.scrolling = false;
        match m {
            Move::Follow => match &self.script {
                Some(script) => self.viewer.script(script.clone(), now),
                None => self.viewer.auto(now),
            },
            Move::Look(view) => self.viewer.look(view, now),
            Move::Orbit(x, y) => self.viewer.orbit(x, y, now),
            Move::Pan(x, y) => self.viewer.pan(x, y, self.slot, now),
            Move::Zoom(stops) => self.viewer.zoom(stops, now),
        }
    }

    /// The slot is `size` points. Whether it was another.
    pub fn resize(&mut self, size: [f32; 2]) -> bool {
        let new = size != self.slot && size.iter().all(|s| *s >= 1.0);
        if new {
            self.slot = size;
        }
        new
    }

    pub fn grabbing(&self) -> bool {
        self.grab.is_some()
    }

    /// One phase of a drag that went `travel` points since its press: it orbits, and pans with shift.
    pub fn drag(&mut self, phase: Phase, travel: [f32; 2], mods: Mods, now: f64) {
        if phase == Phase::Down {
            self.scrolling = false;
            self.grab = Some(Grab { pan: mods.shift, done: [0.0; 2], moved: false });
            return;
        }
        if let Some(mut g) = self.grab {
            g.moved |= travel[0].hypot(travel[1]) >= SLOP;
            if g.moved && travel != g.done {
                let (x, y) = (travel[0] - g.done[0], travel[1] - g.done[1]);
                self.go(if g.pan { Move::Pan(x, y) } else { Move::Orbit(x, y) }, now);
                g.done = travel;
            }
            self.grab = Some(g);
        }
        if phase == Phase::Up {
            self.grab = None;
        }
    }

    /// As on a live device (`scene::View::wheel`): a trackpad's scroll pans, a wheel's notches and ⌘ zoom.
    pub fn wheel(&mut self, e: &WheelEvent, now: f64) {
        if e.momentum && !self.scrolling {
            return;
        }
        let zooms = e.mods.cmd || !e.precise;
        self.go(if zooms { Move::Zoom((1.0 + e.dy * crate::scene::ZOOM_PER_POINT).max(0.1).log2()) } else { Move::Pan(e.dx, e.dy) }, now);
        self.scrolling = true;
    }

    pub fn magnify(&mut self, e: &MagnifyEvent, now: f64) {
        self.go(Move::Zoom((1.0 + e.delta).max(0.1).log2()), now);
    }

    // ----- the touches

    /// The touches over the slot: each line in the style's color on a dark one, to be seen on any picture.
    pub fn touches(&self, style: &Style) -> Option<El> {
        if self.marks.is_empty() {
            return None;
        }
        let [r, g, b] = style.color;
        let color = rune::color::hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap_or(rune::Color::WHITE);
        let mut shape = rune::Shape::new().view_box(self.slot[0], self.slot[1]);
        for m in &self.marks {
            let lines = [(&m.trail, 4.0, m.alpha * 0.6), (&m.ring, 2.0, m.alpha)];
            for (runs, width, alpha) in lines {
                for run in runs {
                    shape = shape.stroke(run.clone(), width + 2.0, rune::Color::BLACK.alpha(alpha * 0.4));
                    shape = shape.stroke(run.clone(), width, color.alpha(alpha));
                }
            }
        }
        Some(rune::canvas(shape).key("playback-touches").role("none").absolute(0.0, 0.0).w_full().h_full().inert())
    }
}

/// The pictures the decoder thread keeps besides its GOP, newest last: each glass's, and the one before.
#[derive(Default)]
pub struct Cuts(VecDeque<(usize, Arc<Frame>)>);

impl Cuts {
    const HELD: usize = 4;

    /// Picture `i`, or the one `make` gives.
    pub fn get(&mut self, i: usize, make: impl FnOnce() -> Result<Arc<Frame>, String>) -> Result<Arc<Frame>, String> {
        let at = self.0.iter().position(|(k, _)| *k == i);
        let (_, frame) = match at.and_then(|at| self.0.remove(at)) {
            Some(held) => held,
            None => (i, make()?),
        };
        if self.0.len() == Cuts::HELD {
            self.0.pop_front();
        }
        self.0.push_back((i, frame.clone()));
        Ok(frame)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// The camera's pitch and yaw, degrees: what a test reads.
#[cfg(test)]
pub fn looks(p: &Played) -> [f32; 2] {
    [p.pose.camera.yaw.to_degrees(), p.pose.camera.pitch.to_degrees()]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const S: u64 = 1_000_000_000;

    fn plain((width, height): (u32, u32)) -> Arc<Frame> {
        Arc::new(Frame { width, height, rgba: vec![255; (width * height * 4) as usize] })
    }

    /// The Duo, unfolding from 1 to 3 s; its screen goes off at 5 s and on again at 6 s.
    fn duo() -> Arc<Device> {
        let rows = [
            r#"{"t":0,"angle":0.0,"display":"outer","screen":"on"}"#,
            r#"{"t":1000000000,"angle":0.0,"moving":true,"display":"outer","screen":"on"}"#,
            r#"{"t":3000000000,"angle":180.0,"display":"inner","screen":"on"}"#,
            r#"{"t":5000000000,"angle":180.0,"display":"inner","screen":"off"}"#,
            r#"{"t":6000000000,"angle":180.0,"display":"inner","screen":"on"}"#,
        ];
        let d: ManifestDevice =
            serde_json::from_value(json!({"id": "x", "name": "iPhone Duo", "platform": "ios", "form_factor": "foldable",
            "screen": {"width": 1398, "height": 2034, "scale": 3.0},
            "displays": [{"name": "outer", "width": 1398, "height": 2034}, {"name": "inner", "width": 2853, "height": 2007}]}))
            .expect("a device");
        Arc::new(Device::of(&d, DeviceStates::parse(rows.join("\n").as_bytes())).expect("a body"))
    }

    fn inner() -> Glass {
        Glass { live: Some(Display::Inner), first: plain((480, 336)), other: Some(plain((328, 480))) }
    }

    struct Tape {
        times: Vec<u64>,
        touches: Gestures,
    }

    impl Tape {
        /// A frame every second.
        fn new() -> Tape {
            Tape { times: (0..10).map(|n| n * S).collect(), touches: Gestures::default() }
        }

        fn at(&self, cursor: u64, ran: bool) -> Given<'_> {
            const STYLE: &Style = &Style { size: 0.08, color: [255, 255, 255], fade_ms: 450 };
            Given { cursor, ran, times: &self.times, pictures: &[], touches: &self.touches, style: Some(STYLE) }
        }
    }

    #[test]
    fn auto_is_solid_where_a_gpu_draws_it_and_asking_for_it_is_enough() {
        assert_eq!(shows(Asked::Auto, true, false, true), Ok(()));
        assert_eq!(shows(Asked::Auto, true, true, true), Err(Some(SLOW)));
        assert_eq!(shows(Asked::Solid, true, true, true), Ok(()));
        assert_eq!(shows(Asked::Solid, false, false, true), Err(Some(crate::scene::UNAVAILABLE)));
        assert_eq!(shows(Asked::Auto, true, false, false), Err(Some(NO_BODY)));
        assert_eq!(shows(Asked::Flat, false, true, false), Err(None), "what was asked for needs no reason");
    }

    /// The camera's keys are none of the transport's.
    #[test]
    fn no_key_is_the_cameras_and_the_transports() {
        use sim_recording::playback::{Key, command_for};
        for c in (' '..='~').filter(|c| move_for(*c, false).is_some()) {
            assert_eq!((command_for(Key::Char(c), false), command_for(Key::Char(c), true)), (None, None), "{c}");
        }
        assert_eq!(move_for('W', true), Some(Move::Pan(0.0, -STEP)));
        // A digit is the view that it is with ⌘ on a live device.
        for (plain, live) in [('1', '1'), ('2', '2'), ('3', '0'), ('4', '4'), ('5', '5')] {
            use crate::scene::Command;
            let k = rune::KeyEvent { key: rune::Key::Command(live), mods: Mods { cmd: true, ..Mods::default() } };
            let want = match Command::for_key(&k) {
                Some(Command::FaceOn) => View::Face,
                Some(Command::View(view)) => view,
                other => panic!("⌘{live}: {other:?}"),
            };
            assert_eq!(move_for(plain, false), Some(Move::Look(want)), "{plain}");
        }
    }

    #[test]
    fn the_time_drawn_is_one_the_picture_was_on_screen_at() {
        let span = (2 * S, 3 * S);
        for (last, cursor, ran, want, why) in [
            (None, 2 * S + 7, false, 2 * S + 7, "the cursor's, while its frame shows"),
            (Some(2 * S + 7), 9 * S, false, 2 * S + 7, "a seek away: as it was"),
            (Some(7 * S), 9 * S, false, 2 * S, "another seek's frame came first"),
            (Some(2 * S + 7), 3 * S + 1, true, 3 * S - 1, "playing, the next frame is late"),
            (Some(2 * S + 7), S, true, 2 * S + 7, "a loop jumped back"),
        ] {
            assert_eq!(drawn_time(last, cursor, span, ran), want, "{why}");
        }
        assert_eq!(drawn_time(None, 5, (5, 5), false), 5, "two frames of one time");
    }

    #[test]
    fn the_hinge_is_the_pictures_and_waits_for_them() {
        let (tape, mut s) = (Tape::new(), Solid::new(duo()));
        assert!(!s.update(&tape.at(0, false), 0.0) && s.played().is_none(), "no pictures yet");
        s.show(2, inner());
        assert!(s.update(&tape.at(2 * S + S / 2, false), 0.0));
        let hinge = |s: &Solid| s.played().expect("drawn").glasses.hinge;
        assert!((hinge(&s) - 135.0).abs() < 0.1, "{}", hinge(&s));
        // A seek to where it is shut: the open picture stays on the open body until the shut one is there.
        assert!(!s.update(&tape.at(0, false), 0.0), "nothing moved");
        assert!((hinge(&s) - 135.0).abs() < 0.1);
        s.show(0, Glass { live: Some(Display::Outer), first: plain((328, 480)), other: None });
        assert!(s.update(&tape.at(0, false), 0.0));
        assert_eq!((hinge(&s), s.time()), (0.0, Some(0)));
    }

    #[test]
    fn a_screen_that_went_off_is_dark_and_forgets_the_other_glass() {
        let (mut tape, mut s) = (Tape::new(), Solid::new(duo()));
        // No new frame after 4 s: the picture doesn't change.
        tape.times.truncate(5);
        s.show(4, inner());
        let lit = |s: &mut Solid, t: u64| {
            s.update(&tape.at(t, false), 0.0);
            let p = s.played().expect("drawn");
            (p.live.is_some(), p.other.is_some())
        };
        assert_eq!(lit(&mut s, 4 * S), (true, true));
        assert_eq!(lit(&mut s, 5 * S + 1), (false, false));
        assert_eq!(lit(&mut s, 6 * S + 1), (true, false));
    }

    #[test]
    fn a_hand_takes_the_camera_and_follow_gives_it_back() {
        let (tape, mut s) = (Tape::new(), Solid::new(duo()));
        s.set_still(true);
        s.show(3, inner());
        s.update(&tape.at(3 * S, false), 0.0);
        let own = looks(s.played().expect("drawn"));
        assert!(s.follows());
        let mods = Mods::default();
        s.drag(Phase::Down, [0.0; 2], mods, 1.0);
        s.drag(Phase::Move, [3.0, 0.0], mods, 1.0);
        assert!(s.follows(), "a press that wavers is none");
        s.drag(Phase::Move, [40.0, 0.0], mods, 1.0);
        s.drag(Phase::Up, [40.0, 0.0], mods, 1.0);
        assert!(!s.follows() && !s.grabbing());
        assert!(s.update(&tape.at(3 * S, false), 1.0), "paused, and it still turns");
        assert!((looks(s.played().expect("drawn"))[0] - own[0]).abs() > 3.0);
        s.go(Move::Follow, 2.0);
        s.update(&tape.at(3 * S, false), 2.0);
        assert!(s.follows());
        assert_eq!(looks(s.played().expect("drawn")), own);
        assert!(!s.moving(9.0) && !s.update(&tape.at(3 * S, false), 9.0), "at rest nothing is drawn again");
    }

    /// The script's clock is the recording's; a drag pauses its camera until `follow`, while the recording goes on.
    #[test]
    fn a_script_has_the_camera_until_a_hand_takes_it() {
        let (tape, mut s) = (Tape::new(), Solid::new(duo()));
        s.set_still(true);
        let source =
            |load, yaw: f32| Source { load, script: json!([{"yaw": 0.0, "duration_ms": 0}, {"wait_ms": 3500}, {"yaw": yaw, "hinge": 90}]) };
        s.show(3, inner());
        s.set_script(Some(&source(1, 50.0)), 0.0);
        assert!(s.follows() && s.has_script() && s.said().is_none(), "{:?}", s.said());
        let yaw = |s: &mut Solid, at: u64| {
            s.show(at as usize, inner());
            s.update(&tape.at(at * S + 1, true), at as f64);
            looks(s.played().expect("drawn"))[0].round()
        };
        assert_eq!((yaw(&mut s, 3), yaw(&mut s, 4), yaw(&mut s, 3)), (0.0, 50.0, 0.0), "a seek back is back in the script");
        yaw(&mut s, 4);
        assert!((s.played().expect("drawn").glasses.hinge - 90.0).abs() < 0.1, "its hinge too");
        s.go(Move::Orbit(60.0, 0.0), 5.0);
        let by_hand = yaw(&mut s, 4);
        assert!(!s.follows() && by_hand != 50.0);
        // The file changed meanwhile: the hand keeps the camera, and follow takes up the new one.
        s.set_script(Some(&source(2, 30.0)), 6.0);
        assert_eq!(yaw(&mut s, 4), by_hand);
        s.go(Move::Follow, 7.0);
        assert_eq!(yaw(&mut s, 4), 30.0);
        // The first script of a pane opened now takes no camera from a hand either.
        s.set_script(None, 7.5);
        s.go(Move::Orbit(60.0, 0.0), 7.5);
        let by_hand = yaw(&mut s, 4);
        s.set_script(Some(&source(4, 30.0)), 7.6);
        assert!(!s.follows() && s.has_script());
        assert_eq!(yaw(&mut s, 4), by_hand);
        s.go(Move::Follow, 7.7);
        assert_eq!(yaw(&mut s, 4), 30.0);
        // One that can't play says so, and the last good one stays.
        s.set_script(Some(&Source { load: 5, script: json!([{"yaw": "left"}]) }), 8.0);
        assert!(s.said().is_some_and(|m| m.contains("left")), "{:?}", s.said());
        assert_eq!(yaw(&mut s, 4), 30.0);
        s.set_script(None, 9.0);
        assert!(s.follows() && !s.has_script() && s.said().is_none());
        assert_ne!(yaw(&mut s, 4), 30.0);
    }

    #[test]
    fn a_touch_lies_on_the_live_glass_and_not_on_its_back() {
        let tap = json!({"t": 3 * S, "d": 90_000_000, "track": "input", "type": "tap", "src": "api",
            "args": {"x": 700.0, "y": 1000.0}, "ok": true});
        let swipe = json!({"t": 7 * S, "d": S, "track": "input", "type": "swipe", "src": "api",
            "args": {"x1": 400.0, "y1": 1000.0, "x2": 1100.0, "y2": 1000.0}, "ok": true});
        let events = [tap, swipe].map(|e| serde_json::from_value(e).expect("an event"));
        let mut tape = Tape::new();
        tape.touches = touch::gestures(&events);
        let mut s = Solid::new(duo());
        s.set_still(true);
        s.show(3, inner());
        s.go(Move::Look(View::Front), 0.0);
        s.update(&tape.at(3 * S + 1, false), 1.0);
        assert_eq!(s.marks.len(), 1);
        let ring: Vec<[f32; 2]> = s.marks[0].ring.concat();
        let middle = [0, 1].map(|k| ring.iter().map(|p| p[k]).sum::<f32>() / ring.len() as f32);
        let pick = s.played().and_then(|p| p.pick((s.slot[0], s.slot[1]))).expect("a pick");
        let want = pick.places(Target::Device, &[[700.0 / 2853.0, 1000.0 / 2007.0]])[0].expect("seen");
        assert!((0..2).all(|k| (middle[k] - want[k]).abs() < 3.0), "{middle:?} {want:?}");
        assert!(s.touches(&Style::default()).is_some());
        s.go(Move::Look(View::Back), 2.0);
        s.update(&tape.at(3 * S + 1, false), 3.0);
        assert!(s.marks.is_empty() && s.touches(&Style::default()).is_none(), "the body is before it");
    }

    /// The cover's tap still fades when the inner screen takes over: its place is none of that one's.
    #[test]
    fn a_touch_doesnt_go_over_to_the_next_screen() {
        let picture =
            |t_ns, display: &str, width, height| Picture { t_ns, display: Some(display.into()), width, height, ..Default::default() };
        let pictures = [picture(0, "outer", 328, 480), picture(2 * S, "inner", 480, 336), picture(4 * S, "inner", 480, 336)];
        assert_eq!([S, 2 * S, 3 * S, 5 * S].map(|t| shown_since(&pictures, t)), [0, 2 * S, 2 * S, 2 * S]);
        assert_eq!(shown_since(&[], S), 0);
        let turned = [picture(0, "inner", 480, 336), picture(S, "inner", 336, 480)];
        assert_eq!(shown_since(&turned, 2 * S), S, "turned, its pixels are others too");
        let tap = |t: u64| {
            serde_json::from_value(
                json!({"t": t, "track": "input", "type": "tap", "src": "api", "args": {"x": 700.0, "y": 1000.0}, "ok": true}),
            )
            .expect("an event")
        };
        let mut tape = Tape::new();
        let mut s = Solid::new(duo());
        s.set_still(true);
        s.show(2, inner());
        s.go(Move::Look(View::Front), 0.0);
        for (at, drawn) in [(2 * S - 1, 0), (2 * S, 1)] {
            tape.touches = touch::gestures(&[tap(at)]);
            s.update(&Given { pictures: &pictures, ..tape.at(2 * S + 2, false) }, 1.0);
            assert_eq!(s.marks.len(), drawn, "a tap at {at}");
        }
    }

    #[test]
    fn a_line_has_a_gap_where_a_place_is_hidden() {
        let p = |x: f32| Some([x, 0.0]);
        assert_eq!(
            runs(&[p(0.0), p(1.0), None, p(3.0), None, p(5.0), p(6.0)]),
            [vec![[0.0, 0.0], [1.0, 0.0]], vec![[5.0, 0.0], [6.0, 0.0]]]
        );
        let long: Vec<u32> = (0..1000).collect();
        let t = thinned(&long, TRAIL);
        assert_eq!((t.len(), t[0], t[TRAIL - 1]), (TRAIL, 0, 999));
    }

    #[test]
    fn the_last_few_pictures_are_kept() {
        let mut cuts = Cuts::default();
        let made = std::cell::Cell::new(0);
        let mut get = |i| {
            cuts.get(i, || {
                made.set(made.get() + 1);
                Ok(plain((1, 1)))
            })
            .expect("a picture");
        };
        // The cover's picture, 0, is asked for with each frame of the inner screen.
        (1..20).for_each(|i| {
            get(0);
            get(i);
        });
        assert_eq!(made.get(), 20, "each once");
    }

    #[test]
    fn a_free_camera_keeps_its_side_while_the_recording_goes_on() {
        let (tape, mut s) = (Tape::new(), Solid::new(duo()));
        s.set_still(true);
        s.go(Move::Look(View::Side), 0.0);
        let mut seen = Vec::new();
        for i in 1..4 {
            s.show(i, inner());
            s.update(&tape.at(i as u64 * S, true), i as f64);
            seen.push(looks(s.played().expect("drawn")));
        }
        assert!(seen.iter().all(|l| *l == seen[0]), "{seen:?}");
    }
}
