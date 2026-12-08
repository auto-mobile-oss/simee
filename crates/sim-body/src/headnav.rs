//! Moving a headset's head from a desktop pointer and keyboard (#1135): which key turns or moves
//! it how far, how far a drag turns it, and the steps that pile up while the device is still busy
//! with the last one. Platform-neutral: a Vision Pro sends a step as the API's `vision look` and
//! `vision move` ([`sim_core::vision::Head`]'s frame), Android XR could send it as `xr rotate` and
//! `xr move`.
//!
//! Turns are degrees (yaw positive turns left, pitch positive looks up); moves are meters in the
//! head's level frame (x right, y up, z backward).

/// How far one key press (or one key repeat) turns the head, in degrees.
pub const TURN_STEP: f32 = 5.0;
/// How far one key press (or one key repeat) moves the head, in meters.
pub const MOVE_STEP: f32 = 0.1;
/// How far a drag across the whole screen turns the head, in degrees: the device's horizontal
/// field of view (a Vision Pro's 4K screen shows 90°), so the world under the pointer stays
/// under it.
pub const DRAG_SPAN: f32 = 90.0;
/// How far a toolbar button turns the head, in degrees.
pub const BUTTON_TURN: f32 = 15.0;

/// What a navigation key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Forward,
    Back,
    Left,
    Right,
    Up,
    Down,
    TurnLeft,
    TurnRight,
    LookUp,
    LookDown,
}

impl NavKey {
    /// The letter keys, as a game binds them: W, A, S, D walk, E and Q rise and sink.
    pub fn from_letter(c: char) -> Option<NavKey> {
        Some(match c.to_ascii_lowercase() {
            'w' => NavKey::Forward,
            's' => NavKey::Back,
            'a' => NavKey::Left,
            'd' => NavKey::Right,
            'e' => NavKey::Up,
            'q' => NavKey::Down,
            _ => return None,
        })
    }

    /// The step one press makes.
    pub fn step(self) -> Step {
        let turn = |yaw, pitch| Step { yaw, pitch, ..Step::default() };
        let walk = |x, y, z| Step { by: [x, y, z], ..Step::default() };
        match self {
            NavKey::Forward => walk(0.0, 0.0, -MOVE_STEP),
            NavKey::Back => walk(0.0, 0.0, MOVE_STEP),
            NavKey::Left => walk(-MOVE_STEP, 0.0, 0.0),
            NavKey::Right => walk(MOVE_STEP, 0.0, 0.0),
            NavKey::Up => walk(0.0, MOVE_STEP, 0.0),
            NavKey::Down => walk(0.0, -MOVE_STEP, 0.0),
            NavKey::TurnLeft => turn(TURN_STEP, 0.0),
            NavKey::TurnRight => turn(-TURN_STEP, 0.0),
            NavKey::LookUp => turn(0.0, TURN_STEP),
            NavKey::LookDown => turn(0.0, -TURN_STEP),
        }
    }
}

/// A turn and a move of the head.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Step {
    pub yaw: f32,
    pub pitch: f32,
    pub by: [f32; 3],
}

impl Step {
    /// This step for Android XR's `xr` (`XrCommand`): a turn as `rotate` in radians (about +x
    /// looks up, about +y turns left, as here), else a move. A step that does both is two
    /// calls; [`Pending`] never hands one out.
    pub fn xr(&self) -> sim_core::xr::XrCommand {
        if self.turns() {
            sim_core::xr::XrCommand::Rotate { x: self.pitch.to_radians(), y: self.yaw.to_radians(), z: 0.0 }
        } else {
            let [x, y, z] = self.by;
            sim_core::xr::XrCommand::Move { x, y, z }
        }
    }

    /// Whether it turns.
    pub fn turns(&self) -> bool {
        self.yaw != 0.0 || self.pitch != 0.0
    }

    /// Whether it moves.
    pub fn moves(&self) -> bool {
        self.by != [0.0; 3]
    }

    /// Whether it does nothing.
    pub fn is_zero(&self) -> bool {
        !self.turns() && !self.moves()
    }
}

/// The turn a drag from `from` to `to` (pixels) makes on a screen `width` pixels wide: the
/// world follows the pointer, so dragging right turns the head left and dragging down looks up,
/// both at [`DRAG_SPAN`] per screen width.
pub fn drag(from: (f32, f32), to: (f32, f32), width: u32) -> Step {
    let per_pixel = DRAG_SPAN / width.max(1) as f32;
    Step { yaw: (to.0 - from.0) * per_pixel, pitch: (to.1 - from.1) * per_pixel, by: [0.0; 3] }
}

/// The turn the pointer makes moving from `from` to `to` (pixels) on a screen `width` pixels wide
/// while ⌘ is held, no button pressed: mouse look, as a game does it. The head turns toward the
/// motion (right turns right, up looks up), at [`DRAG_SPAN`] per screen width, the opposite of
/// [`drag`]'s grab of the world.
pub fn mouse_look(from: (f32, f32), to: (f32, f32), width: u32) -> Step {
    let d = drag(from, to, width);
    Step { yaw: -d.yaw, pitch: -d.pitch, by: [0.0; 3] }
}

/// Where a ⌘ mouse look last saw the pointer: the first move with ⌘ held only sets the anchor,
/// each later one turns by the motion since, and a move without ⌘ (or the pointer leaving) drops
/// it, so letting go of ⌘ stops the turning and pressing it again never jumps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MouseLook(Option<(f32, f32)>);

impl MouseLook {
    /// The turn for a pointer move to `at` with `command` held or not.
    pub fn moved(&mut self, at: (f32, f32), command: bool, width: u32) -> Option<Step> {
        if !command {
            self.0 = None;
            return None;
        }
        let step = self.0.map(|from| mouse_look(from, at, width)).filter(|s| !s.is_zero());
        self.0 = Some(at);
        step
    }

    /// The pointer left: the next ⌘ move starts again.
    pub fn reset(&mut self) {
        self.0 = None;
    }

    /// Whether ⌘ was held on the last move.
    pub fn active(&self) -> bool {
        self.0.is_some()
    }
}

/// The steps waiting to go out: at most one move and one turn, so a device slower than the
/// keyboard's repeat or the pointer gets one bigger step of each, never a backlog. A move made
/// after a turn that still waits is carried back through that turn's yaw into the frame the head
/// has now (the pitch doesn't turn a level-frame move), so the move goes out first and the turn after it and the head still ends where the steps
/// in order would have put it: W, a drag, then W walks ahead, turns, and walks the new way.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    walk: [f32; 3],
    yaw: f32,
    pitch: f32,
}

impl Pending {
    pub fn add(&mut self, step: Step) {
        let [x, y, z] = step.by;
        // Back through the yaw waiting (about y) only: moves are in the level frame, which the
        // pitch doesn't turn (`vision::Head::moved`). Android XR's `xr move` frame is unverified
        // against a booted guest; the level frame is the one both share until it is.
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        let (x, z) = (x * cy + z * sy, -x * sy + z * cy);
        for (w, d) in self.walk.iter_mut().zip([x, y, z]) {
            *w += d;
        }
        self.yaw += step.yaw;
        self.pitch += step.pitch;
    }

    /// What is waiting, a move then a turn (none that cancelled out); nothing waits after.
    pub fn take(&mut self) -> Vec<Step> {
        let p = std::mem::take(self);
        [Step { by: p.walk, ..Step::default() }, Step { yaw: p.yaw, pitch: p.pitch, by: [0.0; 3] }]
            .into_iter()
            .filter(|s| !s.is_zero())
            .collect()
    }

    /// Whether nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.walk == [0.0; 3] && self.yaw == 0.0 && self.pitch == 0.0
    }

    /// Drops what is waiting (a recenter makes it moot).
    pub fn clear(&mut self) {
        *self = Pending::default();
    }
}

/// How far the head may look up or down, in degrees: short of straight up or down, where yaw
/// and roll become the same turn.
pub const PITCH_LIMIT: f32 = 89.0;
/// How fast a held walk key moves the head at [`Speed::Normal`], in meters per second.
pub const WALK_RATE: f32 = 1.4;
/// How fast a held turn key turns the head at [`Speed::Normal`], in degrees per second.
pub const TURN_RATE: f32 = 60.0;
/// How long a held key takes to reach full speed from rest, in seconds.
pub const RAMP: f32 = 0.15;
/// The longest gap one tick integrates, in seconds: a stalled window never lurches on the next.
pub const MAX_TICK: f32 = 0.1;
/// How far one scroll point moves the head along its view axis, in meters.
pub const SCROLL_METERS: f32 = 0.002;
/// The farthest one scroll event moves the head, in meters.
pub const SCROLL_MAX: f32 = 0.5;

/// How fast held keys move and turn the head: the toolbar's speed setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    Slow,
    #[default]
    Normal,
    Fast,
}

impl Speed {
    /// What it multiplies [`WALK_RATE`] and [`TURN_RATE`] by.
    pub fn scale(self) -> f32 {
        match self {
            Speed::Slow => 0.4,
            Speed::Normal => 1.0,
            Speed::Fast => 2.5,
        }
    }

    /// The next setting, wrapping from fast to slow.
    pub fn next(self) -> Speed {
        match self {
            Speed::Slow => Speed::Normal,
            Speed::Normal => Speed::Fast,
            Speed::Fast => Speed::Slow,
        }
    }

    /// The word for the status line and tooltip.
    pub fn label(self) -> &'static str {
        match self {
            Speed::Slow => "slow",
            Speed::Normal => "normal",
            Speed::Fast => "fast",
        }
    }
}

/// Where the head looks up or down, so a turn that would pass [`PITCH_LIMIT`] is cut short
/// instead of flipping the view.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pitch(f32);

impl Pitch {
    /// The part of `delta` degrees the head may still turn, which it then has turned.
    pub fn limit(&mut self, delta: f32) -> f32 {
        let to = (self.0 + delta).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        let allowed = to - self.0;
        self.0 = to;
        allowed
    }

    /// The head is level again (a recenter).
    pub fn reset(&mut self) {
        self.0 = 0.0;
    }

    /// Where the head looks, in degrees (positive up).
    pub fn degrees(&self) -> f32 {
        self.0
    }
}

fn sign(v: f32) -> f32 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// The keys held down and how far each motion has accelerated: ticked at a fixed rate it makes
/// the small steps of a smooth walk or turn. A motion speeds up from rest over [`RAMP`], keeps
/// a constant speed while a key is held, and stops the tick after the last key is released.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Held {
    keys: Vec<NavKey>,
    walk: f32,
    turn: f32,
}

impl Held {
    /// A key went down (or repeated).
    pub fn press(&mut self, key: NavKey) {
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
    }

    /// A key came up.
    pub fn release(&mut self, key: NavKey) {
        self.keys.retain(|k| *k != key);
    }

    /// Lets every key go (the window lost focus, or the head's device changed).
    pub fn clear(&mut self) {
        *self = Held::default();
    }

    /// Whether nothing is held and nothing still coasts.
    pub fn is_idle(&self) -> bool {
        self.keys.is_empty() && self.walk == 0.0 && self.turn == 0.0
    }

    /// The step `dt` seconds of the held keys make at `speed`, or `None` when it moves nothing.
    /// Opposite keys cancel; a diagonal walk is no faster than a straight one.
    pub fn tick(&mut self, dt: f32, speed: Speed) -> Option<Step> {
        let dt = dt.clamp(0.0, MAX_TICK);
        let (mut walk, mut turn) = ([0.0f32; 3], [0.0f32; 2]);
        for k in &self.keys {
            let s = k.step();
            for (a, b) in walk.iter_mut().zip(s.by) {
                *a += sign(b);
            }
            turn[0] += sign(s.yaw);
            turn[1] += sign(s.pitch);
        }
        let walking = walk != [0.0; 3];
        let turning = turn != [0.0; 2];
        let ramp = |level: &mut f32, held: bool| {
            *level = if held { (*level + dt / RAMP).min(1.0) } else { 0.0 };
            *level
        };
        let (w, t) = (ramp(&mut self.walk, walking), ramp(&mut self.turn, turning));
        let len = walk.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
        let by = walk.map(|v| v / len * WALK_RATE * speed.scale() * w * dt);
        let turned = TURN_RATE * speed.scale() * t * dt;
        Some(Step { yaw: turn[0] * turned, pitch: turn[1] * turned, by }).filter(|s| !s.is_zero())
    }
}

/// The move one scroll of `dy` points makes along the view axis: scrolling up (content moving
/// down, `dy` positive) goes forward, as a map zooms in.
pub fn scroll(dy: f32) -> Step {
    let meters = (dy * SCROLL_METERS).clamp(-SCROLL_MAX, SCROLL_MAX);
    Step { by: [0.0, 0.0, -meters], ..Step::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_walk_like_a_game_in_either_case() {
        assert_eq!(NavKey::from_letter('w').map(|k| k.step().by), Some([0.0, 0.0, -MOVE_STEP]));
        assert_eq!(NavKey::from_letter('S').map(|k| k.step().by), Some([0.0, 0.0, MOVE_STEP]));
        assert_eq!(NavKey::from_letter('a').map(|k| k.step().by), Some([-MOVE_STEP, 0.0, 0.0]));
        assert_eq!(NavKey::from_letter('d').map(|k| k.step().by), Some([MOVE_STEP, 0.0, 0.0]));
        assert_eq!(NavKey::from_letter('e').map(|k| k.step().by), Some([0.0, MOVE_STEP, 0.0]));
        assert_eq!(NavKey::from_letter('q').map(|k| k.step().by), Some([0.0, -MOVE_STEP, 0.0]));
        assert_eq!(NavKey::from_letter('x'), None);
    }

    #[test]
    fn turn_keys_turn_and_never_move() {
        assert_eq!(NavKey::TurnLeft.step(), Step { yaw: TURN_STEP, ..Step::default() });
        assert_eq!(NavKey::TurnRight.step().yaw, -TURN_STEP);
        assert_eq!(NavKey::LookUp.step().pitch, TURN_STEP);
        assert_eq!(NavKey::LookDown.step().pitch, -TURN_STEP);
        assert!([NavKey::TurnLeft, NavKey::LookDown].iter().all(|k| !k.step().moves()));
    }

    #[test]
    fn a_drag_across_the_screen_turns_the_field_of_view_with_the_world_following() {
        let s = drag((0.0, 0.0), (3840.0, 0.0), 3840);
        assert!((s.yaw - DRAG_SPAN).abs() < 1e-4 && s.pitch == 0.0, "{s:?}");
        // Down looks up; up looks down; the same degrees per pixel both ways.
        let s = drag((100.0, 100.0), (100.0, 142.6667), 3840);
        assert!((s.pitch - 1.0).abs() < 1e-3 && s.yaw == 0.0, "{s:?}");
        assert!(drag((10.0, 10.0), (0.0, 0.0), 3840).yaw < 0.0);
        // A zero width can't divide by zero.
        assert!(drag((0.0, 0.0), (1.0, 1.0), 0).yaw.is_finite());
    }

    #[test]
    fn pending_steps_fold_by_kind_and_nothing_waits_after_a_take() {
        let mut p = Pending::default();
        assert!(p.take().is_empty());
        for _ in 0..3 {
            p.add(NavKey::Forward.step());
        }
        p.add(NavKey::TurnLeft.step());
        p.add(NavKey::LookUp.step());
        let steps = p.take();
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!((steps[0].by[2] + 3.0 * MOVE_STEP).abs() < 1e-6 && !steps[0].turns(), "{steps:?}");
        assert_eq!((steps[1].yaw, steps[1].pitch, steps[1].moves()), (TURN_STEP, TURN_STEP, false));
        assert!(p.take().is_empty());
        // Steps that cancel send nothing.
        p.add(NavKey::Left.step());
        p.add(NavKey::Right.step());
        assert!(p.take().is_empty());
        p.add(NavKey::Up.step());
        assert!(!p.is_empty());
        p.clear();
        assert!(p.is_empty());
        assert!(p.take().is_empty());
    }

    #[test]
    fn mouse_look_turns_toward_the_motion_only_while_command_is_held() {
        let mut m = MouseLook::default();
        assert_eq!(m.moved((100.0, 100.0), false, 3840), None, "no ⌘, no turn");
        assert_eq!(m.moved((100.0, 100.0), true, 3840), None, "the first ⌘ move is the anchor");
        assert!(m.active());
        // Right a tenth of the screen turns right 9°; up looks up.
        let s = m.moved((484.0, 100.0), true, 3840).expect("a turn");
        assert!((s.yaw + 9.0).abs() < 1e-4 && s.pitch == 0.0 && !s.moves(), "{s:?}");
        let s = m.moved((484.0, 57.3333), true, 3840).expect("a turn");
        assert!((s.pitch - 1.0).abs() < 1e-3, "{s:?}");
        assert_eq!(m.moved((484.0, 57.3333), true, 3840), None, "no motion, no step");
        // Letting go stops it; holding ⌘ again starts from where the pointer is, no jump.
        assert_eq!(m.moved((2000.0, 900.0), false, 3840), None);
        assert!(!m.active());
        assert_eq!(m.moved((3000.0, 900.0), true, 3840), None);
        m.reset();
        assert_eq!(m.moved((10.0, 10.0), true, 3840), None);
    }

    #[test]
    fn a_step_for_android_xr_is_a_rotate_in_radians_or_a_move() {
        use sim_core::xr::XrCommand;
        let XrCommand::Rotate { x, y, z } = Step { yaw: 90.0, pitch: -45.0, by: [0.0; 3] }.xr() else { panic!("a rotate") };
        assert!((y - std::f32::consts::FRAC_PI_2).abs() < 1e-6 && (x + std::f32::consts::FRAC_PI_4).abs() < 1e-6 && z == 0.0);
        assert_eq!(NavKey::Forward.step().xr(), XrCommand::Move { x: 0.0, y: 0.0, z: -MOVE_STEP });
    }

    #[test]
    fn mouse_moves_while_the_device_is_busy_fold_into_one_turn() {
        let mut m = MouseLook::default();
        let mut p = Pending::default();
        m.moved((0.0, 0.0), true, 1000);
        for i in 1..=50 {
            if let Some(step) = m.moved((i as f32 * 2.0, 0.0), true, 1000) {
                p.add(step);
            }
        }
        let steps = p.take();
        assert_eq!(steps.len(), 1, "fifty moves, one call: {steps:?}");
        assert!((steps[0].yaw + 9.0).abs() < 1e-3, "{steps:?}");
    }

    /// W then a 45° drag then W: one move, then one turn. The second W is carried back through
    /// the turn, so the head ends where the three steps in order put it.
    #[test]
    fn a_move_after_a_waiting_turn_is_carried_back_through_it() {
        let mut p = Pending::default();
        p.add(NavKey::Forward.step());
        p.add(drag((0.0, 0.0), (1920.0, 0.0), 3840));
        p.add(NavKey::Forward.step());
        let steps = p.take();
        assert_eq!(steps.iter().map(|s| (s.moves(), s.turns())).collect::<Vec<_>>(), [(true, false), (false, true)]);
        // Turned 45° left (drag right grabs the world, yaw 45), the second step forward is 45° off.
        let yaw = steps[1].yaw.to_radians();
        assert!((steps[1].yaw - 45.0).abs() < 1e-4, "{steps:?}");
        let [x, _, z] = steps[0].by;
        assert!((x + MOVE_STEP * yaw.sin()).abs() < 1e-5 && (z + MOVE_STEP * (1.0 + yaw.cos())).abs() < 1e-5, "{steps:?}");
        // Looking up while the line is busy, then W: still a level walk, no climb.
        let mut p = Pending::default();
        p.add(Step { pitch: 45.0, ..Step::default() });
        p.add(NavKey::Forward.step());
        let steps = p.take();
        assert!(steps[0].by[1].abs() < 1e-6 && (steps[0].by[2] + MOVE_STEP).abs() < 1e-6, "{steps:?}");
        assert!((steps[1].pitch - 45.0).abs() < 1e-6, "{steps:?}");
        // A step that both turns and moves goes out as its move, then its turn.
        p.add(Step { yaw: 10.0, pitch: 0.0, by: [0.0, 0.0, -1.0] });
        assert_eq!(p.take(), [Step { by: [0.0, 0.0, -1.0], ..Step::default() }, Step { yaw: 10.0, ..Step::default() }]);
    }

    /// Walking and turning at once while the line is busy never grows what waits.
    #[test]
    fn a_walk_and_a_turn_made_every_tick_stay_one_move_and_one_turn() {
        let mut p = Pending::default();
        let mut h = Held::default();
        h.press(NavKey::Forward);
        h.press(NavKey::TurnLeft);
        for _ in 0..500 {
            if let Some(step) = h.tick(1.0 / 60.0, Speed::Normal) {
                p.add(step);
            }
        }
        let steps = p.take();
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(steps[0].moves() && !steps[0].turns() && steps[1].turns() && !steps[1].moves());
    }

    #[test]
    fn a_held_key_speeds_up_over_the_ramp_then_keeps_a_constant_speed() {
        let mut h = Held::default();
        h.press(NavKey::Forward);
        let dt = 1.0 / 60.0;
        let z: Vec<f32> = (0..20).map(|_| h.tick(dt, Speed::Normal).expect("a step").by[2]).collect();
        assert!(z[0] < 0.0 && z[0].abs() < z[1].abs(), "gentle from rest: {z:?}");
        assert!(z[1].abs() < z[5].abs());
        assert!((z[15] - z[19]).abs() < 1e-6, "constant once up to speed");
        assert!((z[19].abs() * 60.0 - WALK_RATE).abs() < 1e-3, "{} m/s", z[19].abs() * 60.0);
    }

    #[test]
    fn letting_go_stops_at_once_and_starts_from_rest_again() {
        let mut h = Held::default();
        h.press(NavKey::Left);
        for _ in 0..30 {
            h.tick(0.016, Speed::Normal);
        }
        h.release(NavKey::Left);
        assert_eq!(h.tick(0.016, Speed::Normal), None);
        assert!(h.is_idle());
        h.press(NavKey::Left);
        let first = h.tick(0.016, Speed::Normal).expect("a step").by[0].abs();
        assert!(first < WALK_RATE * 0.016 * 0.2, "ramps again: {first}");
    }

    #[test]
    fn opposite_keys_cancel_and_a_diagonal_is_no_faster() {
        let mut h = Held::default();
        h.press(NavKey::Left);
        h.press(NavKey::Right);
        assert_eq!(h.tick(0.016, Speed::Normal), None);
        h.clear();
        h.press(NavKey::Forward);
        h.press(NavKey::Right);
        for _ in 0..20 {
            h.tick(0.016, Speed::Normal);
        }
        let [x, _, z] = h.tick(0.016, Speed::Normal).expect("a step").by;
        assert!(((x * x + z * z).sqrt() / 0.016 - WALK_RATE).abs() < 1e-3);
        assert!(x > 0.0 && z < 0.0);
    }

    #[test]
    fn held_arrows_turn_at_a_rate_and_speed_scales_it() {
        let rate = |speed| {
            let mut h = Held::default();
            h.press(NavKey::TurnLeft);
            (0..20).map(|_| h.tick(0.016, speed)).last().flatten().expect("a step").yaw / 0.016
        };
        assert!((rate(Speed::Normal) - TURN_RATE).abs() < 1e-2);
        assert!(rate(Speed::Slow) < rate(Speed::Normal) && rate(Speed::Normal) < rate(Speed::Fast));
        assert_eq!(Speed::Fast.next(), Speed::Slow);
        assert_eq!(Speed::default().label(), "normal");
    }

    #[test]
    fn a_stalled_tick_never_lurches() {
        let mut h = Held::default();
        h.press(NavKey::Forward);
        h.tick(0.016, Speed::Normal);
        let long = h.tick(5.0, Speed::Normal).expect("a step").by[2].abs();
        assert!(long <= WALK_RATE * MAX_TICK + 1e-6);
    }

    #[test]
    fn pitch_stops_short_of_straight_up_and_down() {
        let mut p = Pitch::default();
        assert_eq!(p.limit(60.0), 60.0);
        assert_eq!(p.limit(60.0), 29.0);
        assert_eq!(p.limit(10.0), 0.0);
        assert_eq!(p.degrees(), PITCH_LIMIT);
        assert_eq!(p.limit(-200.0), -2.0 * PITCH_LIMIT);
        p.reset();
        assert_eq!(p.degrees(), 0.0);
    }

    #[test]
    fn scrolling_up_goes_forward_and_one_event_is_capped() {
        assert_eq!(scroll(50.0).by, [0.0, 0.0, -50.0 * SCROLL_METERS]);
        assert!(scroll(-50.0).by[2] > 0.0);
        assert_eq!(scroll(1e6).by[2], -SCROLL_MAX);
        assert!(scroll(0.0).is_zero());
    }
}
