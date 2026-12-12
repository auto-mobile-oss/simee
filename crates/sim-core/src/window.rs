//! What an Android guest's window manager says about its display's rotation (`adb shell dumpsys
//! window displays`), and why a `rotate` it didn't follow left it where it was.
//!
//! The emulator's `rotate` turns only the virtual accelerometer; the guest decides whether to
//! follow it. It stays put when the app in front fixes its orientation (the Pixel launcher is
//! `nosensor`, `mLastOrientation=5`), when auto-rotate is off (unless the app asks for the
//! sensor), when the app keeps to landscape or portrait and the turn leaves that axis, or when the
//! turn is upside down (180°), which phones refuse unless the app asks. [`stayed_note`] says which, so a rotate that
//! changed nothing doesn't look broken.

use crate::rotation::Rotation;

/// A display's rotation state, from `dumpsys window displays` (display 0 unless asked for).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    /// The display's rotation: [`applied`](Self::applied) when the dump has it, else the requested
    /// one (`DisplayRotation`'s `mRotation=`, a number, as [`Rotation::from_surface`] turns it).
    pub rotation: Option<Rotation>,
    /// The rotation the display's configuration applies (the first `mDisplayRotation=ROTATION_n`
    /// of its `Display:` section). It differs from the requested rotation when an app fixes its
    /// orientation while the policy says otherwise. `None` on a dump with no `Display:` header
    /// (API 24-28) or whose first `mDisplayRotation` is `undefined`.
    pub applied: Option<Rotation>,
    /// The package of the focused app (`mFocusedApp=ActivityRecord{… u0 <package>/<activity> …}`,
    /// else the focused window's).
    pub package: Option<String>,
    /// The orientation the app in front asks for: `ActivityInfo.screenOrientation`'s number
    /// (`mLastOrientation=5`, or `mCurrentAppOrientation=SCREEN_ORIENTATION_NOSENSOR` named).
    pub orientation: Option<i32>,
    /// Whether the user locked the rotation (auto-rotate off: `mUserRotationMode=USER_ROTATION_LOCKED`).
    pub user_locked: bool,
}

impl WindowState {
    /// Reads `dumpsys window displays`' text. Only display 0 counts (the section whose header says
    /// `mDisplayId=0`, wherever it is dumped, else the first), and of it only its `DisplayRotation` block (the whole section on a guest
    /// that doesn't print one): activity configurations dumped beside it carry their own,
    /// possibly stale, `mRotation=ROTATION_n`, which is why only the number form is read.
    pub fn parse(text: &str) -> WindowState {
        Self::parse_section(text, display_zero(text))
    }

    /// Reads display `id` the way [`parse`](Self::parse) reads display 0. A display the dump has
    /// no `mDisplayId=<id>` section for reads as the default (nothing known); display 0 keeps
    /// `parse`'s fallbacks for dumps whose headers carry no id.
    pub fn parse_display(text: &str, id: u32) -> WindowState {
        if id == 0 {
            return Self::parse(text);
        }
        display_section(text, id).map_or_else(WindowState::default, |section| Self::parse_section(text, section))
    }

    fn parse_section(text: &str, display: &str) -> WindowState {
        let mut s = WindowState::default();
        let (mut rotation, mut locked) = (None, None);
        let has_block = display.lines().any(|line| line.trim() == "DisplayRotation");
        let block = rotation_block(display);
        for field in block.split_whitespace() {
            let Some((key, value)) = field.split_once('=') else { continue };
            match key {
                "mRotation" if rotation.is_none() && has_block => rotation = value.parse::<u32>().ok().and_then(Rotation::from_surface),
                "mLastOrientation" if s.orientation.is_none() => s.orientation = value.parse().ok(),
                "mCurrentAppOrientation" if s.orientation.is_none() => s.orientation = orientation_named(value),
                "mUserRotationMode" if locked.is_none() => locked = Some(value == "USER_ROTATION_LOCKED" || value == "1"),
                _ => {}
            }
        }
        if !has_block {
            rotation = legacy_rotation(block);
        }
        s.applied = has_display_header(text).then(|| applied_rotation(display)).flatten();
        s.rotation = s.applied.or(rotation);
        s.user_locked = locked.unwrap_or(false);
        s.package = focused_package(display, "mFocusedApp=").or_else(|| focused_package(display, "mCurrentFocus="));
        s
    }

    /// Whether the app in front pins the display to one rotation whatever the accelerometer says:
    /// landscape (0), portrait (1), nosensor (5), reverse landscape (8), reverse portrait (9) and
    /// locked (14), the orientations AOSP's `DisplayRotation.rotationForOrientation` never gives
    /// the sensor's rotation. Unknown (no `mLastOrientation`) is false.
    pub fn app_fixed(&self) -> bool {
        self.orientation.is_some_and(|o| matches!(o, 0 | 1 | 5 | 8 | 9 | 14))
    }

    /// The axis the app in front keeps the display to, turning it only between that axis' two
    /// sides: sensor or user landscape (6, 11) and portrait (7, 12).
    pub fn app_axis(&self) -> Option<&'static str> {
        match self.orientation? {
            6 | 11 => Some("landscape"),
            7 | 12 => Some("portrait"),
            _ => None,
        }
    }

    /// Whether the app in front follows the sensor even with auto-rotate off: sensor (4), sensor
    /// landscape (6), sensor portrait (7) and full sensor (10), which `rotationForOrientation`
    /// checks ahead of the user's rotation lock.
    pub fn app_overrides_lock(&self) -> bool {
        self.orientation.is_some_and(|o| matches!(o, 4 | 6 | 7 | 10))
    }

    /// Whether the guest can't follow any turn of the accelerometer: the app in front pins the
    /// display ([`app_fixed`](Self::app_fixed)), or auto-rotate is off and the app doesn't
    /// override it. Every other state may still turn, later on a busy guest; an unknown
    /// orientation counts as one that may.
    pub fn wont_turn(&self) -> bool {
        self.app_fixed() || (self.user_locked && self.orientation.is_some() && !self.app_overrides_lock())
    }
}

/// The `Display:` section whose header says `mDisplayId=0` (AOSP dumps a display added later
/// first), else the first section (a guest whose header carries no id), else the whole text.
/// A section runs to the next `Display:` header; the text before the first is left out once
/// there is one, so another display's lines never stand in for display 0's.
pub(crate) fn display_zero(text: &str) -> &str {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("Display: ") {
            starts.push((offset, line));
        }
        offset += line.len();
    }
    let section = |i: usize| &text[starts[i].0..starts.get(i + 1).map_or(text.len(), |next| next.0)];
    let zero = starts.iter().position(|(_, header)| header.split_whitespace().any(|w| w == "mDisplayId=0"));
    match (zero, starts.is_empty()) {
        (Some(i), _) => section(i),
        (None, false) => &text[..starts.get(1).map_or(text.len(), |next| next.0)],
        (None, true) => text,
    }
}

/// The requested rotation of a guest whose dump has no `DisplayRotation` block (API 24-33): the
/// `mRotation=<n>` that starts a line (API 25-28) or sits on the `mDisplayFrozen=` line (API 29-33).
/// A task snapshot's `mRotation=<n>` is a stale one and a configuration's is `ROTATION_n`, so
/// neither counts.
fn legacy_rotation(text: &str) -> Option<Rotation> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let field = if line.starts_with("mRotation=") {
            line
        } else if line.starts_with("mDisplayFrozen=") {
            &line[line.find(" mRotation=")? + 1..]
        } else {
            return None;
        };
        let value = field.strip_prefix("mRotation=")?.split_whitespace().next()?;
        value.parse::<u32>().ok().and_then(Rotation::from_surface)
    })
}

/// The section whose `Display:` header says `mDisplayId=<id>`.
fn display_section(text: &str, id: u32) -> Option<&str> {
    let want = format!("mDisplayId={id}");
    let mut found: Option<usize> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("Display: ") {
            if let Some(start) = found {
                return Some(&text[start..offset]);
            }
            if line.split_whitespace().any(|w| w == want) {
                found = Some(offset);
            }
        }
        offset += line.len();
    }
    found.map(|start| &text[start..])
}

fn has_display_header(text: &str) -> bool {
    text.lines().any(|line| line.trim_start().starts_with("Display: "))
}

/// The first `mDisplayRotation=` of a display's section decides, `undefined` included: later
/// ones are windows' configurations, which can be stale.
fn applied_rotation(section: &str) -> Option<Rotation> {
    let value = section.split_whitespace().find_map(|w| w.strip_prefix("mDisplayRotation="))?;
    let degrees: u32 = value.strip_prefix("ROTATION_")?.trim_end_matches('}').parse().ok()?;
    degrees.is_multiple_of(90).then(|| Rotation::from_surface(degrees / 90)).flatten()
}

/// `SurfaceOrientation:` from `dumpsys input`: the default display's applied rotation on API 24-27
/// images whose `dumpsys window` has no `mRotation=`. The first value is the default display's
/// viewport.
pub fn input_surface_orientation(text: &str) -> Option<Rotation> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("SurfaceOrientation:")?.trim();
        value.parse::<u32>().ok().and_then(Rotation::from_surface)
    })
}

/// The lines under the first `DisplayRotation` header, as deep as they are indented below it;
/// the whole text when there is no such header (guests before API 29).
fn rotation_block(text: &str) -> &str {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n');
    for line in lines.by_ref() {
        offset += line.len();
        if line.trim() == "DisplayRotation" {
            let depth = indent(line);
            let start = offset;
            for inner in lines {
                if !inner.trim().is_empty() && indent(inner) <= depth {
                    break;
                }
                offset += inner.len();
            }
            return &text[start..offset];
        }
    }
    text
}

/// `SCREEN_ORIENTATION_*`'s number.
fn orientation_named(value: &str) -> Option<i32> {
    const NAMES: &[(&str, i32)] = &[
        ("UNSET", -2),
        ("UNSPECIFIED", -1),
        ("LANDSCAPE", 0),
        ("PORTRAIT", 1),
        ("USER", 2),
        ("BEHIND", 3),
        ("SENSOR", 4),
        ("NOSENSOR", 5),
        ("SENSOR_LANDSCAPE", 6),
        ("SENSOR_PORTRAIT", 7),
        ("REVERSE_LANDSCAPE", 8),
        ("REVERSE_PORTRAIT", 9),
        ("FULL_SENSOR", 10),
        ("USER_LANDSCAPE", 11),
        ("USER_PORTRAIT", 12),
        ("FULL_USER", 13),
        ("LOCKED", 14),
    ];
    let name = value.strip_prefix("SCREEN_ORIENTATION_")?;
    NAMES.iter().find(|(n, _)| *n == name).map(|&(_, o)| o).or_else(|| value.parse().ok())
}

/// The package in the first `<key>…{<hash> u<user> <package>/<activity>…}` record.
fn focused_package(text: &str, key: &str) -> Option<String> {
    let rest = &text[text.find(key)? + key.len()..];
    let record = rest.lines().next()?;
    let component = record.split_whitespace().find(|w| w.contains('/'))?;
    let package = component.split('/').next()?.trim_start_matches('{');
    let valid = !package.is_empty() && package.contains('.') && package.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
    valid.then(|| package.to_owned())
}

/// Why the guest stayed at `after.rotation` after a `rotate` it was given `waited` seconds to
/// follow, from the turn (None when it turned, or when its rotation couldn't be read either side):
/// the app in front pins its orientation, the user's rotation lock, an app kept to one axis, else
/// the turn the guest won't make (upside down, which phones refuse by default) or, from upright,
/// a guest too slow to turn in time.
pub fn stayed_note(before: &WindowState, after: &WindowState, waited: f64) -> Option<String> {
    let (Some(was), Some(now)) = (before.rotation, after.rotation) else { return None };
    if was != now {
        return None;
    }
    let at = match now {
        Rotation::Deg0 => "upright".to_owned(),
        r => format!("at {}°", r.degrees()),
    };
    let app = || after.package.as_deref().map_or_else(|| "the app in front".to_owned(), |p| format!("the app in front (`{p}`)"));
    let late = "a busy guest turns later; read `rotation` before rotating again";
    let waited = (waited * 10.0).round() / 10.0;
    let why = if after.app_fixed() {
        format!("{} doesn't rotate", app())
    } else if after.user_locked && !after.app_overrides_lock() {
        "auto-rotate is off".to_owned()
    } else if let Some(axis) = after.app_axis() {
        format!("{} keeps to {axis}, which turns only between its two sides, or it didn't turn within {waited} s ({late})", app())
    } else if now == Rotation::Deg0 {
        format!("it didn't turn within {waited} s ({late}), or the turn is upside down, 180°, which phones refuse unless the app asks")
    } else {
        "it doesn't follow this turn (phones don't turn upside down, 180°, unless the app asks); rotate again".to_owned()
    };
    Some(format!("the guest stayed {at}: {why}"))
}

/// The process whose "Application Not Responding" dialog has the guest's input focus, from
/// `dumpsys window` (or `dumpsys window displays`): the first `mCurrentFocus=` or
/// `mFocusedWindow=` record whose window is the dialog (`Window{<hash> u0 Application Not
/// Responding: com.android.systemui}`). None when the focused window is anything else, `null`, or
/// not dumped. While the dialog has focus every tap and key goes to it, not to the app under it
/// (#2323).
pub fn not_responding(text: &str) -> Option<String> {
    const TITLE: &str = "Application Not Responding: ";
    text.lines().map(str::trim_start).filter(|l| l.starts_with("mCurrentFocus=") || l.starts_with("mFocusedWindow=")).find_map(|l| {
        let process = l[l.find(TITLE)? + TITLE.len()..].split('}').next()?.trim();
        (!process.is_empty()).then(|| process.to_owned())
    })
}

/// The process of the first "Application Not Responding" dialog window that `dumpsys window
/// windows` lists (`Window #3 Window{3f59ea2 u0 Application Not Responding: com.android.systemui}:`),
/// whether it is on screen yet or not: after a first boot on a starved host the dialog's window is
/// listed, hidden and waiting to show, while the launcher still has the focus, and takes the focus
/// (and every tap and key) seconds later (#2403), so [`not_responding`] alone misses it at
/// `boot_completed`. A window animating away (`... EXITING}`) is already answered and isn't
/// counted. Reads the whole dump or only its lines that name the dialog.
pub fn anr_dialog(text: &str) -> Option<String> {
    const TITLE: &str = "Application Not Responding: ";
    text.lines().map(str::trim_start).filter(|l| l.starts_with("Window #")).find_map(|l| {
        let inner = l.split_once("Window{")?.1.split('}').next()?;
        let process = inner[inner.find(TITLE)? + TITLE.len()..].trim();
        (!process.is_empty() && !process.ends_with(" EXITING")).then(|| process.to_owned())
    })
}

#[cfg(test)]
mod rotation_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// An API 35 guest's `dumpsys window displays` on the Pixel launcher (trimmed).
    const LAUNCHER: &str = "WINDOW MANAGER DISPLAY CONTENTS (dumpsys window displays)
  Display: mDisplayId=0 rootTasks=2
    init=1080x2400 420dpi base=1080x2400 420dpi cur=1080x2400 app=1080x2337 rng=1080x1017-2337x2337
  mFocusedApp=ActivityRecord{9a3b2c1 u0 com.google.android.apps.nexuslauncher/.NexusLauncherActivity t3}
  mCurrentFocus=Window{4c2d1e0 u0 com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity}
  DisplayRotation
    mCurrentAppOrientation=SCREEN_ORIENTATION_NOSENSOR
    mLastOrientation=5
    mRotation=0 mDeferredRotationPauseCount=0
    mLandscapeRotation=ROTATION_90 mSeascapeRotation=ROTATION_270
    mUserRotationMode=USER_ROTATION_FREE mUserRotation=ROTATION_0 mCameraRotationMode=0
";

    fn settings(rotation: &str) -> String {
        format!(
            "  mFocusedApp=ActivityRecord{{1f2e3d4 u0 com.android.settings/.Settings t12}}
  DisplayRotation
    mCurrentAppOrientation=SCREEN_ORIENTATION_UNSPECIFIED
    mLastOrientation=-1
    mRotation={rotation} mDeferredRotationPauseCount=0
    mUserRotationMode=USER_ROTATION_FREE mUserRotation=ROTATION_0
"
        )
    }

    #[test]
    fn reads_the_rotation_the_focused_package_and_the_apps_orientation() {
        let s = WindowState::parse(LAUNCHER);
        assert_eq!(s.rotation, Some(Rotation::Deg0));
        assert_eq!(s.package.as_deref(), Some("com.google.android.apps.nexuslauncher"));
        assert_eq!((s.orientation, s.app_fixed(), s.user_locked), (Some(5), true, false));
        let turned = WindowState::parse(&settings("3"));
        assert_eq!(
            (turned.rotation, turned.package.as_deref(), turned.app_fixed()),
            (Some(Rotation::Deg90), Some("com.android.settings"), false)
        );
        assert_eq!(WindowState::parse(&settings("ROTATION_270")).rotation, None, "a configuration's form, not DisplayRotation's");
        let named = WindowState::parse("mCurrentAppOrientation=SCREEN_ORIENTATION_PORTRAIT\nmUserRotationMode=USER_ROTATION_LOCKED");
        assert_eq!((named.orientation, named.app_fixed(), named.user_locked, named.rotation), (Some(1), true, true, None));
        assert_eq!(WindowState::parse(""), WindowState::default());
        let window_only = WindowState::parse("mCurrentFocus=Window{4c2d1e0 u0 com.example.app/com.example.app.Main}\nmFocusedApp=null");
        assert_eq!(window_only.package.as_deref(), Some("com.example.app"), "the focused window when no app record");
        assert_eq!(WindowState::parse("mCurrentFocus=Window{4c2d1e0 u0 NotificationShade}").package, None);
    }

    #[test]
    fn reads_only_the_first_displays_rotation_block() {
        // An activity configuration dumped ahead of DisplayRotation, with a field after its
        // rotation, and a second display that is turned and locked.
        let text = format!(
            "  Display: mDisplayId=0 rootTasks=2
    mLastReportedConfigurations: winConfig={{ mBounds=Rect(0, 0 - 2400, 1080) mRotation=3 mWindowingMode=fullscreen }}
{}  Display: mDisplayId=2 rootTasks=1
  DisplayRotation
    mRotation=1
    mUserRotationMode=USER_ROTATION_LOCKED
",
            settings("0")
        );
        let s = WindowState::parse(&text);
        assert_eq!((s.rotation, s.user_locked, s.package.as_deref()), (Some(Rotation::Deg0), false, Some("com.android.settings")));
        let block_ends = "  DisplayRotation\n    mLastOrientation=-1\n  mRotation=1\n";
        assert_eq!(WindowState::parse(block_ends).rotation, None, "a line no deeper than the header ends the block");
        assert_eq!(
            WindowState::parse("mRotation=1\nmLastOrientation=1").rotation,
            Some(Rotation::Deg270),
            "no DisplayRotation: the section"
        );
    }

    /// Real `adb shell dumpsys window` captures from an API 36 google_apis guest (a lane AVD on
    /// simee's emu, 2026-11-28), cut after the `DisplayRotation` block, with Settings and with the
    /// Pixel launcher in front. Display 0's configuration, with its `mRotation=ROTATION_0}`, is
    /// dumped ahead of the block in both.
    const REAL_SETTINGS: &str = include_str!("../testdata/dumpsys-window-settings-api36.txt");
    const REAL_LAUNCHER: &str = include_str!("../testdata/dumpsys-window-launcher-api36.txt");

    #[test]
    fn reads_real_api36_dumps() {
        let s = WindowState::parse(REAL_SETTINGS);
        assert_eq!(
            (s.rotation, s.package.as_deref(), s.orientation, s.app_fixed(), s.user_locked),
            (Some(Rotation::Deg0), Some("com.android.settings"), Some(-1), false, false)
        );
        let l = WindowState::parse(REAL_LAUNCHER);
        assert_eq!(
            (l.rotation, l.package.as_deref(), l.orientation, l.app_fixed(), l.user_locked),
            (Some(Rotation::Deg0), Some("com.google.android.apps.nexuslauncher"), Some(5), true, false)
        );
    }

    #[test]
    fn reads_display_zero_by_id_when_another_display_is_dumped_first() {
        // The real launcher dump, with a second display (turned, locked, Settings in front)
        // dumped ahead of display 0, as AOSP does for a display added later.
        let at = REAL_LAUNCHER.find("  Display: mDisplayId=0").expect("display 0");
        let (head, zero) = REAL_LAUNCHER.split_at(at);
        let second = "  Display: mDisplayId=2 (organized)
    init=1920x1080 280dpi cur=1920x1080 app=1920x1080
  mCurrentFocus=Window{1a2b3c4 u0 com.android.settings/com.android.settings.Settings}
  mFocusedApp=ActivityRecord{5d6e7f8 u0 com.android.settings/.Settings t9}
  DisplayRotation
    mCurrentAppOrientation=SCREEN_ORIENTATION_PORTRAIT
    mLastOrientation=1
    mRotation=1 mDeferredRotationPauseCount=0
    mUserRotationMode=USER_ROTATION_LOCKED mUserRotation=ROTATION_90
";
        let both = format!("{head}{second}{zero}");
        assert_eq!(WindowState::parse(&both), WindowState::parse(REAL_LAUNCHER), "the second display changes nothing");
        let s = WindowState::parse(&both);
        assert_eq!(
            (s.rotation, s.package.as_deref(), s.orientation, s.user_locked),
            (Some(Rotation::Deg0), Some("com.google.android.apps.nexuslauncher"), Some(5), false)
        );
        // Display 0 turned: its number is read, not display 2's.
        let turned = both.replacen("    mRotation=0 mDeferredRotationPauseCount=0", "    mRotation=3 mDeferredRotationPauseCount=0", 1);
        // (The edit leaves the applied rotation behind; that one is `rotation_tests`'.)
        let turned = turned.replace("mDisplayRotation=", "mDisplayRotationOff=");
        assert_eq!(WindowState::parse(&turned).rotation, Some(Rotation::Deg90));
        // No section names id 0: the first one, as before.
        let anonymous =
            "  Display: rootTasks=1\n  DisplayRotation\n    mRotation=1\n  Display: mDisplayId=2\n  DisplayRotation\n    mRotation=2\n";
        assert_eq!(WindowState::parse(anonymous).rotation, Some(Rotation::Deg270));
        // `mDisplayId=10` is not display 0.
        let ten =
            "  Display: mDisplayId=10\n  DisplayRotation\n    mRotation=1\n  Display: mDisplayId=0\n  DisplayRotation\n    mRotation=2\n";
        assert_eq!(WindowState::parse(ten).rotation, Some(Rotation::Deg180));
    }

    #[test]
    fn an_activity_config_ahead_of_the_display_block_doesnt_stand_in_for_it() {
        // The real dump's configuration before the block says ROTATION_0 (then `}`): a release
        // that prints another field after it, or another number, must not win over the block.
        for config in ["mRotation=ROTATION_270 mFoo=1}", "mRotation=ROTATION_270}", "mRotation=3 mFoo=1}"] {
            assert!(REAL_SETTINGS.contains("mRotation=ROTATION_0}"));
            let text = REAL_SETTINGS.replace("mRotation=ROTATION_0}", config);
            assert_eq!(WindowState::parse(&text).rotation, Some(Rotation::Deg0), "{config}");
        }
        // The block itself turned: the display's rotation follows it, not the stale configuration.
        let turned =
            REAL_SETTINGS.replace("    mRotation=0 mDeferredRotationPauseCount=0", "    mRotation=3 mDeferredRotationPauseCount=0");
        // (The edit leaves the applied rotation behind; that one is `rotation_tests`'.)
        let turned = turned.replace("mDisplayRotation=", "mDisplayRotationOff=");
        assert_eq!(WindowState::parse(&turned).rotation, Some(Rotation::Deg90));
    }

    #[test]
    fn only_orientations_that_cant_follow_the_sensor_refuse_a_turn() {
        let state = |orientation, user_locked| WindowState { orientation, user_locked, ..WindowState::default() };
        // AOSP DisplayRotation.rotationForOrientation: these never take the sensor's rotation.
        for o in [0, 1, 5, 8, 9, 14] {
            assert!(state(Some(o), false).app_fixed() && state(Some(o), false).wont_turn(), "{o}");
        }
        // These follow it with auto-rotate on: unset (-2), unspecified (-1), user (2), behind (3),
        // sensor (4), the sensor and user axes and full user. With auto-rotate off only sensor,
        // sensor landscape and portrait and full sensor still do; the rest stay put.
        for o in [-2, -1, 2, 3, 4, 6, 7, 10, 11, 12, 13] {
            assert!(!state(Some(o), false).app_fixed() && !state(Some(o), false).wont_turn(), "{o} unlocked");
            assert_eq!(state(Some(o), true).wont_turn(), !matches!(o, 4 | 6 | 7 | 10), "{o} locked");
        }
        assert!(!state(None, false).wont_turn() && !state(None, true).wont_turn(), "unknown: it may turn");
        assert_eq!((state(Some(6), false).app_axis(), state(Some(12), true).app_axis()), (Some("landscape"), Some("portrait")));
        assert_eq!(state(Some(4), false).app_axis(), None);
    }

    #[test]
    fn a_rotate_the_guest_didnt_follow_says_why() {
        let launcher = WindowState::parse(LAUNCHER);
        assert_eq!(
            stayed_note(&launcher, &launcher, 3.0).as_deref(),
            Some("the guest stayed upright: the app in front (`com.google.android.apps.nexuslauncher`) doesn't rotate")
        );
        let (upright, turned) = (WindowState::parse(&settings("0")), WindowState::parse(&settings("3")));
        assert_eq!(stayed_note(&upright, &turned, 3.0), None, "it turned");
        assert_eq!(
            stayed_note(&turned, &turned, 3.0).as_deref(),
            Some(
                "the guest stayed at 90°: it doesn't follow this turn (phones don't turn upside down, 180°, unless the app asks); rotate again"
            )
        );
        let locked = WindowState { user_locked: true, ..upright.clone() };
        assert_eq!(stayed_note(&locked, &locked, 3.0).as_deref(), Some("the guest stayed upright: auto-rotate is off"));
        let anonymous = WindowState { package: None, ..launcher };
        assert_eq!(stayed_note(&anonymous, &anonymous, 3.0).as_deref(), Some("the guest stayed upright: the app in front doesn't rotate"));
        let sensor_locked = WindowState { user_locked: true, orientation: Some(4), ..upright.clone() };
        let note = stayed_note(&sensor_locked, &sensor_locked, 3.0).expect("note");
        assert!(note.contains("didn't turn within 3 s"), "the app overrides the lock: {note}");
        let landscape = WindowState { orientation: Some(6), rotation: Some(Rotation::Deg90), ..turned.clone() };
        assert_eq!(
            stayed_note(&landscape, &landscape, 2.74).as_deref(),
            Some(
                "the guest stayed at 90°: the app in front (`com.android.settings`) keeps to landscape, which turns only between its two sides, or it didn't turn within 2.7 s (a busy guest turns later; read `rotation` before rotating again)"
            )
        );
        assert_eq!(stayed_note(&WindowState::default(), &upright, 3.0), None, "unknown before: nothing to say");
        assert_eq!(
            stayed_note(&upright, &upright, 3.0).as_deref(),
            Some(
                "the guest stayed upright: it didn't turn within 3 s (a busy guest turns later; read `rotation` before rotating again), or the turn is upside down, 180°, which phones refuse unless the app asks"
            ),
            "from upright a slow guest looks the same as a refused turn"
        );
    }

    /// What an API 36 guest dumped while System UI's "isn't responding" dialog was up (#2323):
    /// both the window manager's and the display's focus records name the dialog's window.
    const ANR: &str = "WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #12 Window{8f1c2a3 u0 Application Not Responding: com.android.systemui}:
    mDisplayId=0 rootTaskId=1 mSession=Session{5d0e7b1 612:1000} mClient=android.os.BinderProxy@2b4c9e0
  mGlobalConfiguration={1.0 ?mcc0mnc [en_US] ldltr sw360dp w360dp h616dp 320dpi nrml long port finger -keyb/v/h -nav/h winConfig={ mBounds=Rect(0, 0 - 720, 1280) mAppBounds=Rect(0, 48 - 720, 1232) mMaxBounds=Rect(0, 0 - 720, 1280) mDisplayRotation=ROTATION_0 mWindowingMode=fullscreen mActivityType=undefined mAlwaysOnTop=undefined mRotation=ROTATION_0} s.6 fontWeightAdjustment=0}
  mHasPermanentDpad=false
  mTopFocusedDisplayId=0
  mCurrentFocus=Window{8f1c2a3 u0 Application Not Responding: com.android.systemui}
  mFocusedApp=ActivityRecord{3e9d7a2 u0 com.android.settings/.Settings t7}
";

    /// `dumpsys window windows` captured from an API 36 guest booted under `taskpolicy -c
    /// background` (#2403), at `sys.boot_completed`: System UI's ANR dialog listed but not shown
    /// yet (`mPolicyVisibility=false`, `READY_TO_SHOW`), the launcher focused; and 30 s later, the
    /// dialog shown and focused.
    const ANR_PENDING: &str = include_str!("../testdata/dumpsys-window-windows-anr-pending-api36.txt");
    const ANR_FOCUSED: &str = include_str!("../testdata/dumpsys-window-windows-anr-focused-api36.txt");

    #[test]
    fn an_anr_dialog_listed_but_not_shown_yet_is_found() {
        assert_eq!(anr_dialog(ANR_PENDING).as_deref(), Some("com.android.systemui"));
        assert_eq!(anr_dialog(ANR_FOCUSED).as_deref(), Some("com.android.systemui"));
        // The boot probe's lines only (grep on the guest).
        let grepped: String = ANR_PENDING.lines().filter(|l| l.contains("Application Not Responding")).map(|l| format!("{l}\n")).collect();
        assert_eq!(anr_dialog(&grepped).as_deref(), Some("com.android.systemui"));
    }

    #[test]
    fn no_anr_dialog_listed_is_none() {
        let settled: String = ANR_FOCUSED.replace("Application Not Responding: com.android.systemui", "InputMethod");
        assert_eq!(anr_dialog(&settled), None);
        assert_eq!(anr_dialog(""), None);
        assert_eq!(anr_dialog("adb: device offline"), None);
        // The animator and surface lines name it too, but only a window record counts.
        assert_eq!(anr_dialog("    WindowStateAnimator{8b2e2f1 Application Not Responding: com.android.systemui}:"), None);
        let exiting = "  Window #3 Window{3f59ea2 u0 Application Not Responding: com.android.systemui EXITING}:";
        assert_eq!(anr_dialog(exiting), None, "already answered");
        assert_eq!(anr_dialog("  Window #3 Window{3f59ea2 u0 Application Not Responding: }:"), None, "no process named");
        assert_eq!(anr_dialog("  Window #3 Window{3f59ea2 u0 Application Not Respon"), None, "a cut line");
    }

    #[test]
    fn an_anr_dialog_with_focus_names_the_process_not_responding() {
        assert_eq!(not_responding(ANR).as_deref(), Some("com.android.systemui"));
        // The display dump's form, a process with a `:` suffix, and no space before the brace.
        let display = "  Display: mDisplayId=0 rootTasks=2\n    mFocusedWindow=Window{1a2b3c4 u0 Application Not Responding: com.google.android.gms:persistent}\n";
        assert_eq!(not_responding(display).as_deref(), Some("com.google.android.gms:persistent"));
        assert_eq!(not_responding("  mCurrentFocus=Window{1a2b3c4 u0 Application Not Responding: system}").as_deref(), Some("system"));
    }

    #[test]
    fn an_app_or_no_window_with_focus_is_no_anr() {
        assert_eq!(not_responding(LAUNCHER), None, "the launcher in front");
        assert_eq!(not_responding(REAL_LAUNCHER), None, "a whole dump, both records the launcher's");
        assert_eq!(not_responding(REAL_SETTINGS), None, "mCurrentFocus=null");
        assert_eq!(not_responding(include_str!("../testdata/dumpsys-window-displays-nocutout-api36.txt")), None);
        assert_eq!(not_responding("  mCurrentFocus=null\n  mFocusedApp=null\n"), None, "nothing focused");
        assert_eq!(not_responding(""), None, "an empty dump");
        assert_eq!(not_responding("adb: device offline"), None);
        // The dialog's window listed, but another window holds the focus.
        let listed = "  Window #12 Window{8f1c2a3 u0 Application Not Responding: com.android.systemui}:\n  mCurrentFocus=Window{c180671 u0 NotificationShade}\n";
        assert_eq!(not_responding(listed), None);
        assert_eq!(not_responding("  mCurrentFocus=Window{8f1c2a3 u0 Application Not Responding: }"), None, "no process named");
    }
}
