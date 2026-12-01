//! Moving a headset's head from a desktop pointer and keyboard (#1135): which key turns or moves
//! it how far, how far a drag turns it, and the steps that pile up while the device is still busy
//! with the last one. Platform-neutral: a Vision Pro sends a step as the API's `vision look` and
//! `vision move` ([`crate::vision::Head`]'s frame), Android XR could send it as `xr rotate` and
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
    /// This step and `other` one after the other. Exact only for turns alone or moves alone: a
    /// move's direction depends on the turns before it, so [`Pending`] never folds the two kinds
    /// together.
    pub fn then(self, other: Step) -> Step {
        let [x, y, z] = self.by;
        let [a, b, c] = other.by;
        Step { yaw: self.yaw + other.yaw, pitch: self.pitch + other.pitch, by: [x + a, y + b, z + c] }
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

/// The steps waiting to go out, in order: each new turn is folded into the turn waiting last,
/// each new move into the move waiting last, so a device slower than the keyboard's repeat or the
/// pointer gets a few bigger steps, never a backlog. A move and a turn stay apart and in the order
/// they were made: W then a drag walks straight ahead and then turns, never the other way round.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending(Vec<Step>);

impl Pending {
    pub fn add(&mut self, step: Step) {
        let turn = Step { by: [0.0; 3], ..step };
        let walk = Step { yaw: 0.0, pitch: 0.0, ..step };
        for part in [turn, walk] {
            if part.is_zero() {
                continue;
            }
            match self.0.last_mut() {
                Some(last) if last.turns() == part.turns() => *last = last.then(part),
                _ => self.0.push(part),
            }
        }
    }

    /// What is waiting, oldest first, each a turn alone or a move alone (none that cancelled out);
    /// nothing waits after.
    pub fn take(&mut self) -> Vec<Step> {
        std::mem::take(&mut self.0).into_iter().filter(|s| !s.is_zero()).collect()
    }

    /// Whether nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Step::is_zero)
    }

    /// Drops what is waiting (a recenter makes it moot).
    pub fn clear(&mut self) {
        self.0.clear();
    }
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

    /// W then a 45° drag walks ahead, then turns; a drag then W turns, then walks the new way.
    /// Folding them into one step would send the turn first and walk the wrong way (#1452 review).
    #[test]
    fn a_move_and_a_turn_keep_the_order_they_were_made_in() {
        let mut p = Pending::default();
        p.add(NavKey::Forward.step());
        p.add(drag((0.0, 0.0), (1920.0, 0.0), 3840));
        p.add(NavKey::Forward.step());
        let steps = p.take();
        assert_eq!(steps.iter().map(|s| (s.moves(), s.turns())).collect::<Vec<_>>(), [(true, false), (false, true), (true, false)]);
        assert!((steps[1].yaw - 45.0).abs() < 1e-4, "{steps:?}");
        // A step that both turns and moves goes out as its turn, then its move.
        p.add(Step { yaw: 10.0, pitch: 0.0, by: [0.0, 0.0, -1.0] });
        assert_eq!(p.take(), [Step { yaw: 10.0, ..Step::default() }, Step { by: [0.0, 0.0, -1.0], ..Step::default() }]);
    }
}
