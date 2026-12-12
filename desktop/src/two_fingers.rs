//! Option-drag to pinch on the device's screen (#1176), as Simulator.app does it: with Option
//! held over a phone's or a tablet's screen two touch points show, the pointer and its mirror
//! around the screen's center. A drag moves them toward or away from each other (a pinch, and a
//! turn as the pointer goes round); Shift+Option moves both together (a two-finger pan). The
//! geometry is `sim_core::pointing`'s [`FingerPair`]; the samples go out as one gesture of two
//! fingers: the display socket's `touches` line on Android, `Hid::touch_pair` on iOS.

use rune::{Color, Drag, El, Mods, PointerEvent, el};
use sim_core::gesture::Phase;
use sim_core::pointing::{FingerPair, TwoFingers, takes_two_fingers};

use crate::State;

/// Diameter of a drawn touch point, points.
const DOT: f32 = 28.0;

/// The window's two-finger state.
#[derive(Debug, Default)]
pub struct Fingers {
    /// The mode the modifiers held last asked for (`None`: no Option).
    mode: Option<TwoFingers>,
    /// The pointer over the screen, screen pixels; `None` once it left.
    pointer: Option<(f32, f32)>,
    /// The gesture in progress, from the press to the release.
    held: Option<FingerPair>,
    /// Samples waiting for the next poll, both fingers in screen pixels, in order.
    pub queue: Vec<([(f32, f32); 2], Phase)>,
    /// The Android device last told its emu takes no `touches`, so it is said once.
    told: Option<String>,
}

/// An Android device whose emu predates the display socket's `touches` line
/// ([`sim_core::stream::TOUCHES_INPUT_VERSION`]): an Option-drag stays one touch there.
fn old_emu(s: &State) -> bool {
    s.live.is_none() && s.screen.as_ref().is_some_and(|sc| !sc.takes_touches())
}

/// What the status line says, once, when [`old_emu`] keeps an Option-drag one touch.
pub fn old_emu_status(udid: &str) -> String {
    old_emu_status_for(crate::shortcut_label::shown(), udid)
}

/// [`old_emu_status`] as the host's window words it: Option-drag on macOS, Alt-drag elsewhere.
pub fn old_emu_status_for(host: crate::host_terms::Host, udid: &str) -> String {
    format!("{udid}'s emu predates two fingers: {}-drag is one touch. Boot it with this build's emu", host.terms().alt)
}

/// Whether the selected device takes two fingers from the pointer now: a phone or a tablet,
/// with no stylus, head unit, ruler or magnifier taking the pointer instead, and on Android an
/// emu that reads `touches`.
fn available(s: &State) -> bool {
    pointer_free(s) && !old_emu(s)
}

/// [`available`] but for the emu's version.
fn pointer_free(s: &State) -> bool {
    takes_two_fingers(s.selected_info().and_then(sim_core::device::DeviceInfo::kind))
        && !s.stylus.on
        && s.car_view().is_none()
        && !crate::overlays::takes_pointer(s)
}

fn mode_of(mods: Mods) -> Option<TwoFingers> {
    TwoFingers::from_mods(mods.alt, mods.shift, mods.cmd || mods.ctrl)
}

/// The modifiers changed (or a poll read them): true when what is drawn changed.
pub fn on_mods(s: &mut State, mods: Mods) -> bool {
    let mode = mode_of(mods);
    std::mem::replace(&mut s.fingers.mode, mode) != mode && s.fingers.pointer.is_some()
}

/// The pointer moved over the screen with no button held: the preview follows it. True when
/// what is drawn changed.
pub fn on_pointer(s: &mut State, p: &PointerEvent, mods: Mods) -> bool {
    let (w, h) = s.screen_size();
    s.fingers.pointer = Some((p.x / p.w.max(1.0) * w as f32, p.y / p.h.max(1.0) * h as f32));
    let mode = mode_of(mods);
    let was = std::mem::replace(&mut s.fingers.mode, mode);
    mode.is_some() || was.is_some()
}

/// The pointer left the screen: the preview goes (a drag in progress keeps its fingers).
pub fn on_leave(s: &mut State) {
    s.fingers.pointer = None;
}

/// One phase of a drag on the screen. A press with Option held starts a two-finger gesture and
/// takes the drag until its release; anything else is left to the single touch (false). Alt
/// held for the gesture is no tap for the Windows menu bar. On an emu that takes no `touches`
/// the press stays one touch, and the status line says why once per device.
pub fn on_drag(s: &mut State, d: &Drag, mods: Mods) -> bool {
    let size = s.screen_size();
    let at = (d.x / d.w.max(1.0) * size.0 as f32, d.y / d.h.max(1.0) * size.1 as f32);
    let phase = match d.phase {
        rune::Phase::Down => Phase::Down,
        rune::Phase::Move => Phase::Move,
        rune::Phase::Up => Phase::Up,
    };
    if phase == Phase::Down {
        let asked = mode_of(mods).filter(|_| pointer_free(s));
        if asked.is_some() && old_emu(s) {
            let udid = s.screen.as_ref().map(|sc| sc.udid.clone()).unwrap_or_default();
            if s.fingers.told.as_deref() != Some(udid.as_str()) {
                s.status = Some(old_emu_status(&udid));
                s.fingers.told = Some(udid);
            }
        }
        let Some(mode) = asked.filter(|_| !old_emu(s)) else {
            s.fingers.held = None;
            return false;
        };
        s.fingers.held = Some(FingerPair::start(mode, at, size));
    }
    let Some(pair) = s.fingers.held else { return false };
    s.fingers.pointer = Some(at);
    s.fingers.queue.push((pair.at(at, size), phase));
    if phase == Phase::Up {
        s.fingers.held = None;
    }
    true
}

/// The points drawn now, screen pixels: the gesture's while one is held, else the preview's
/// while Option is held over a screen that takes two fingers.
pub fn shown(s: &State) -> Option<[(f32, f32); 2]> {
    let size = s.screen_size();
    let p = s.fingers.pointer?;
    if let Some(pair) = s.fingers.held {
        return Some(pair.at(p, size));
    }
    let mode = s.fingers.mode.filter(|_| available(s))?;
    Some(FingerPair::start(mode, p, size).at(p, size))
}

fn dot_color() -> Color {
    rune::oklch(0.72, 0.02, 250.0).alpha(0.55)
}

/// The two touch points over the screen while they show; the screen unchanged otherwise.
pub fn layer(device: El, s: &State) -> El {
    let Some(points) = shown(s) else { return device };
    let (w, h) = s.screen_size();
    let (vw, vh) = s.screen_points;
    let to_pt = |(x, y): (f32, f32)| (x * vw / (w as f32).max(1.0), y * vh / (h as f32).max(1.0));
    let held = s.fingers.held.is_some();
    let dots = points.into_iter().enumerate().map(|(i, p)| {
        let (x, y) = to_pt(p);
        let dot = el()
            .key(format!("two-finger-{i}"))
            .absolute(x - DOT / 2.0, y - DOT / 2.0)
            .size(DOT, DOT)
            .radius(DOT / 2.0)
            .instant_changes()
            .inert();
        let dot = dot.border(1.5, rune::oklch(0.98, 0.0, 0.0).alpha(0.9));
        if held { dot.fill(dot_color().alpha(0.8)) } else { dot.fill(dot_color()) }
    });
    device.children(dots.collect::<Vec<_>>())
}

/// Sends the queued samples to the device shown, each as both fingers at once, keeping only the
/// newest of each run of moves (as single touches are coalesced). Offline, or with no device, they
/// go nowhere. On Android each is one `touches` line: `touches <phase> x1 y1 x2 y2`.
pub fn flush(s: &mut State) {
    let queue = coalesce(std::mem::take(&mut s.fingers.queue));
    // Offline, or another owner holds the device's lease: the touches go nowhere.
    if s.offline || !crate::lease_notice::allow_input(s) {
        return;
    }
    for (points, phase) in queue {
        if let Some(live) = &s.live {
            let [a, b] = points.map(|p| s.live_point(p, None).0);
            live.touch_pair(a, b, phase);
        } else if let Some(sc) = &s.screen {
            sc.touches(&points, phase);
        }
    }
}

/// `queue` with each run of moves down to its newest.
fn coalesce(mut queue: Vec<([(f32, f32); 2], Phase)>) -> Vec<([(f32, f32); 2], Phase)> {
    queue.dedup_by(|next, prev| {
        let run = next.1 == Phase::Move && prev.1 == Phase::Move;
        if run {
            *prev = *next;
        }
        run
    });
    queue
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Runtime;

    fn info(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    fn window(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1340.0, 900.0), rune::Env::new(true, 2.0));
        rt.frame(0.0);
        rt
    }

    fn hold(rt: &mut Runtime<State>, alt: bool, shift: bool) {
        rt.physical_input(rune::PhysicalInput::Modifiers(Mods { alt, shift, ..Mods::default() }));
        rt.frame(1.0 / 60.0);
    }

    fn center(r: [f32; 4]) -> (f32, f32) {
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    /// Option over an iPhone's screen shows the pointer and its mirror; an Option-drag queues
    /// one two-finger gesture that pinches out around the center, and no single touch.
    #[test]
    fn an_option_drag_on_a_phone_pinches_around_the_center() {
        let mut rt = window(crate::demo);
        let screen = info(&rt, "device-screen").expect("the screen");
        let (cx, cy) = center(screen);
        assert!(info(&rt, "two-finger-0").is_none(), "nothing without Option");
        hold(&mut rt, true, false);
        rt.pointer_move(cx - 40.0, cy - 60.0);
        rt.frame(1.0 / 60.0);
        let (a, b) = (info(&rt, "two-finger-0").expect("the pointer's finger"), info(&rt, "two-finger-1").expect("its mirror"));
        let (ac, bc) = (center(a), center(b));
        assert!((ac.0 + bc.0 - 2.0 * cx).abs() < 1.5 && (ac.1 + bc.1 - 2.0 * cy).abs() < 1.5, "mirrored round the center: {ac:?} {bc:?}");
        rt.state.inputs.clear();
        rt.pointer_down(cx - 40.0, cy - 60.0);
        rt.pointer_move(cx - 80.0, cy - 120.0);
        rt.pointer_move(cx - 120.0, cy - 180.0);
        rt.pointer_up(cx - 120.0, cy - 180.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.iter().all(|i| !i.on_screen()), "no single touch: {:?}", rt.state.inputs);
        let q = &rt.state.fingers.queue;
        assert_eq!(q.first().map(|s| s.1), Some(Phase::Down), "{q:?}");
        assert_eq!(q.last().map(|s| s.1), Some(Phase::Up), "{q:?}");
        let (w, h) = rt.state.screen_size();
        let spread = |[a, b]: [(f32, f32); 2]| (a.0 - b.0).hypot(a.1 - b.1);
        for (points, _) in q {
            let [a, b] = *points;
            assert!((a.0 + b.0 - w as f32).abs() < 1.5 && (a.1 + b.1 - h as f32).abs() < 1.5, "{points:?}");
        }
        assert!(spread(q.last().expect("up").0) > spread(q[0].0) * 2.0, "the fingers spread: {q:?}");
        // Released Option, a press is one touch again.
        hold(&mut rt, false, false);
        rt.state.fingers.queue.clear();
        rt.pointer_move(cx, cy);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(info(&rt, "two-finger-0").is_none(), "the preview goes with Option: {:?}", rt.state.fingers);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.fingers.queue.is_empty());
        assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Down(..))), "{:?}", rt.state.inputs);
    }

    /// Shift+Option moves both fingers together: their offset stays as the drag goes.
    #[test]
    fn shift_option_pans_both_fingers() {
        let mut rt = window(crate::demo);
        let (cx, cy) = center(info(&rt, "device-screen").expect("the screen"));
        hold(&mut rt, true, true);
        rt.pointer_move(cx - 40.0, cy);
        rt.pointer_down(cx - 40.0, cy);
        rt.pointer_move(cx - 40.0, cy - 100.0);
        rt.pointer_up(cx - 40.0, cy - 100.0);
        rt.frame(1.0 / 60.0);
        let q = &rt.state.fingers.queue;
        let offset = |[a, b]: [(f32, f32); 2]| (b.0 - a.0, b.1 - a.1);
        let (first, last) = (offset(q[0].0), offset(q.last().expect("up").0));
        assert!((first.0 - last.0).abs() < 0.5 && (first.1 - last.1).abs() < 0.5, "{q:?}");
        assert!(q.last().expect("up").0[0].1 < q[0].0[0].1 - 50.0, "both moved up: {q:?}");
    }

    /// A watch keeps its single touch with Option held.
    #[test]
    fn a_watch_takes_no_two_fingers() {
        let mut rt = window(crate::bodies::watch_scene);
        let (cx, cy) = center(info(&rt, "device-screen").expect("the screen"));
        hold(&mut rt, true, false);
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(info(&rt, "two-finger-0").is_none());
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.fingers.queue.is_empty());
    }

    /// On Android an Option-drag goes out as `touches` lines, both fingers each, exactly as the
    /// display socket reads them, when the emu advertises them; an older emu's gets the single
    /// touch instead, and the status line says why once.
    #[test]
    #[cfg(unix)]
    fn android_sends_touches_lines_only_to_an_emu_that_reads_them() {
        for version in [sim_core::stream::TOUCHES_INPUT_VERSION, 1] {
            let (dir, lines) = crate::tests::recording_display(&format!("two-fingers-{version}"));
            let mut rt = window(crate::bodies::android_scene);
            rt.poll = Some(crate::poll);
            rt.update(|s, _| {
                s.offline = false;
                s.offline_screen = false;
                let find = crate::android::lookup(sim_android::Android::default(), "pixel_9".into());
                let console = crate::work::Worker::start("test-console", find, s.outbox.clone());
                let sc = crate::android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect");
                sc.set_input_version(version);
                s.screen = Some(sc);
            });
            rt.frame(1.0 / 60.0);
            let (cx, cy) = center(info(&rt, "device-screen").expect("the screen"));
            hold(&mut rt, true, false);
            let mut said = Vec::new();
            for _ in 0..2 {
                rt.state.status = None;
                rt.pointer_move(cx - 40.0, cy - 60.0);
                rt.pointer_down(cx - 40.0, cy - 60.0);
                rt.frame(1.0 / 60.0);
                rt.pointer_move(cx - 80.0, cy - 120.0);
                rt.frame(1.0 / 60.0);
                rt.pointer_up(cx - 80.0, cy - 120.0);
                rt.frame(1.0 / 60.0);
                said.push(rt.state.status.take());
            }
            let once = if version == 1 { vec![Some(old_emu_status("pixel_9")), None] } else { vec![None, None] };
            assert_eq!(said, once, "said at the first press only");
            let expected = |rt: &Runtime<State>| -> Vec<String> {
                let (w, h) = rt.state.screen_size();
                let size = (w, h);
                let to_px = |x: f32, y: f32| {
                    let r = info(rt, "device-screen").expect("the screen");
                    ((x - r[0]) / r[2] * w as f32, (y - r[1]) / r[3] * h as f32)
                };
                let pair = FingerPair::start(TwoFingers::Pinch, to_px(cx - 40.0, cy - 60.0), size);
                [
                    (to_px(cx - 40.0, cy - 60.0), Phase::Down),
                    (to_px(cx - 80.0, cy - 120.0), Phase::Move),
                    (to_px(cx - 80.0, cy - 120.0), Phase::Up),
                ]
                .into_iter()
                .map(|(p, phase)| sim_core::stream::Input::Touches { points: pair.at(p, size).to_vec(), phase }.to_line())
                .collect()
            };
            let want = expected(&rt);
            let wanted = if version == 1 { 0 } else { 2 * want.len() };
            let read = |prefix: &str| lines.lock().expect("lines").iter().filter(|l| l.starts_with(prefix)).cloned().collect::<Vec<_>>();
            let start = std::time::Instant::now();
            while read("touch").len() < wanted.max(6) && start.elapsed() < std::time::Duration::from_secs(5) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let touches = read("touches ");
            if version == 1 {
                assert!(touches.is_empty(), "an old emu gets no touches: {touches:?}");
                let single = read("touch ");
                assert!(single.iter().any(|l| l.ends_with(" down")) && single.iter().any(|l| l.ends_with(" up")), "{single:?}");
            } else {
                assert_eq!(touches.len(), wanted, "{touches:?}");
                assert_eq!(touches[..want.len()], want[..], "the exact lines");
                assert!(touches[0].starts_with("touches down ") && touches[0].split(' ').count() == 6, "{}", touches[0]);
                assert!(read("touch ").is_empty(), "no single touch beside them");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Moves between polls go out as the newest one; downs and ups keep their order.
    #[test]
    fn a_flush_keeps_the_newest_move_and_empties_the_queue() {
        let mut s = crate::init();
        crate::demo(&mut s);
        let p = |x: f32| [(x, x), (x, x)];
        s.fingers.queue = vec![(p(1.0), Phase::Down), (p(2.0), Phase::Move), (p(3.0), Phase::Move), (p(4.0), Phase::Up)];
        assert_eq!(coalesce(s.fingers.queue.clone()), vec![(p(1.0), Phase::Down), (p(3.0), Phase::Move), (p(4.0), Phase::Up)]);
        flush(&mut s);
        assert!(s.fingers.queue.is_empty());
    }
}
