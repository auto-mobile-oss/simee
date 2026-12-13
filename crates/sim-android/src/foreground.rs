//! `foreground` over adb (#2447): the stock path of `sim-api`'s `foreground`, one `adb shell`
//! running `sim_core::foreground::ANDROID_COMMAND` (the resumed activity, the keyguard, the
//! wakefulness and the display's rotation) and read by `sim_core::foreground::android`.

use std::time::Duration;

use sim_core::foreground::{ANDROID_COMMAND, ANDROID_INPUT_COMMAND, Foreground, android};
use sim_core::window::{WindowState, input_surface_orientation};

use crate::apps::Adb;

impl Adb {
    /// What is in front of the device, in one shell. A guest whose `dumpsys window` has no
    /// rotation (API 24-27) gets a second one for `dumpsys input`'s `SurfaceOrientation:`.
    pub fn foreground(&self) -> Result<Foreground, String> {
        let mut front = self.shell(ANDROID_COMMAND, self.deadlines.query).map(|out| android(&out))?;
        if front.rotation.is_none() {
            front.rotation = self.input_rotation(self.deadlines.query).map(sim_core::rotation::Rotation::degrees);
        }
        Ok(front)
    }

    /// `dumpsys window displays`, and for a guest that prints no rotation there (API 24-27) the
    /// one `dumpsys input` gives. `None` when neither says, or the window manager doesn't answer
    /// within `limit`.
    pub fn window_state(&self, limit: Duration) -> Option<WindowState> {
        let start = crate::clock::now(crate::clock::Scope::Wait);
        let text = self.shell("dumpsys window displays", limit.min(self.deadlines.query)).ok()?;
        let mut state = WindowState::parse(&text);
        if state.rotation.is_none() {
            // One deadline covers both reads: the second gets what the first left.
            let left = limit.saturating_sub(crate::clock::now(crate::clock::Scope::Wait).saturating_duration_since(start));
            if !left.is_zero() {
                state.rotation = self.input_rotation(left);
            }
        }
        state.rotation.is_some().then_some(state)
    }

    fn input_rotation(&self, limit: Duration) -> Option<sim_core::rotation::Rotation> {
        input_surface_orientation(&self.shell(ANDROID_INPUT_COMMAND, limit.min(self.deadlines.query)).ok()?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// An API 24 guest: `dumpsys window displays` has no `mRotation=`, and `dumpsys input` prints
    /// the capture under `sim-core/testdata/window-rotation/legacy` (`SurfaceOrientation: 1`).
    #[test]
    fn api_24_rotation_comes_from_dumpsys_input() {
        let dir = std::env::temp_dir().join(format!("sa-fg24-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let script = r#"case "$*" in
  *"dumpsys window displays"*) echo "  mCurrentFocus=null";;
  *"dumpsys -t 3 input"*) cat "$(dirname "$0")/input.txt";;
  *"dumpsys"*) echo "@@simee-foreground:policy"; echo "@@simee-foreground:power"; echo "@@simee-foreground:displays"; echo "  mCurrentFocus=null"; echo "@@simee-foreground:end";;
  *) echo 1;;
esac
"#;
        let capture = include_str!("../../sim-core/testdata/window-rotation/legacy/api24-dumpsys-input-surface-orientation-landscape.txt");
        std::fs::write(dir.join("input.txt"), capture).expect("capture");
        crate::testing::write_script(&dir.join("adb"), script);
        let adb = Adb::bound(dir.join("adb"), "emulator-5554".into());
        assert_eq!(adb.foreground().expect("foreground").rotation, Some(270));
        assert_eq!(adb.window_state(Duration::from_secs(2)).and_then(|s| s.rotation), Some(sim_core::rotation::Rotation::Deg270));
        std::fs::remove_dir_all(&dir).ok();
    }
}
