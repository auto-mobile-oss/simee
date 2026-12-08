//! What is in front of a device (#2447): the foreground app (bundle id or package, pid), on
//! Android its resumed activity, task and user, whether the screen is on and the device locked,
//! how the display is turned, and on iOS whether the App Switcher is up. One result type,
//! [`Foreground`], for both platforms; a field a platform can't read stays `None` (null).
//!
//! Android reads one `adb shell` ([`ANDROID_COMMAND`]): `dumpsys activity activities` (the
//! resumed activity on display 0 and the pid of its process), `dumpsys window policy` (the
//! keyguard: showing, occluded, secure, and the screen's state), `dumpsys power`'s wakefulness
//! and `dumpsys window displays` (the rotation, [`crate::window::WindowState`]). iOS is put
//! together from the accessibility helper's apps on screen ([`ios_front`], [`app_switcher`]) and
//! SpringBoard's Darwin notification states ([`IOS_LOCKSTATE`], [`IOS_BLANKED`]).

use serde::Serialize;
use serde_json::Value;

use crate::a11y::ios_ax::{Observation, WindowKind};
use crate::a11y::{A11yNode, Bounds};

/// What is in front of a device. `None` is "this platform doesn't say" or "the read didn't say".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Foreground {
    /// The foreground app: an iOS bundle id or an Android package (the launcher's or
    /// SpringBoard's when no app is in front).
    pub bundle_id: Option<String>,
    /// Its process.
    pub pid: Option<i32>,
    /// Android: the resumed activity, its class fully qualified (`com.android.settings.Settings`).
    pub activity: Option<String>,
    /// Android: the resumed activity's task id.
    pub task_id: Option<i64>,
    /// Android: the user the activity runs as.
    pub user: Option<u32>,
    /// Whether the screen is on (Android: awake or dreaming; iOS: SpringBoard hasn't blanked it).
    pub screen_on: Option<bool>,
    /// Whether the lock screen is in front: the keyguard is showing and no app shows over it.
    pub locked: Option<bool>,
    /// Android: whether the keyguard is showing at all (an app may show over it: `locked` false).
    pub keyguard_showing: Option<bool>,
    /// Android: whether unlocking needs a PIN, pattern or password.
    pub secure: Option<bool>,
    /// Android: the display's rotation in degrees (0, 90, 180, 270), as `rotate` reports it.
    pub rotation: Option<u32>,
    /// iOS: the interface orientation (`portrait`, `landscape-left`, `landscape-right`,
    /// `portrait-upside-down`), as `rotate` takes it.
    pub orientation: Option<String>,
    /// iOS: whether the App Switcher is up.
    pub app_switcher: Option<bool>,
}

impl Foreground {
    /// The result as the API answers it: every field, null where unknown.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The marker line before each section of [`ANDROID_COMMAND`]'s output after the first.
const MARK: &str = "@@simee-foreground:";

/// The one shell [`android`] reads: four dumps, each after a marker line. Every part runs
/// whatever the one before it did (`;`), and the last is an `echo`, so the shell succeeds.
pub const ANDROID_COMMAND: &str = "dumpsys activity activities; echo @@simee-foreground:policy; dumpsys window policy; \
     echo @@simee-foreground:power; dumpsys power | grep -E 'mWakefulness=|Display Power: state='; \
     echo @@simee-foreground:displays; dumpsys window displays; echo @@simee-foreground:end";

/// Reads [`ANDROID_COMMAND`]'s output.
pub fn android(out: &str) -> Foreground {
    let section = |name: &str| -> &str {
        let marker = format!("{MARK}{name}");
        let Some(at) = out.find(&marker) else { return "" };
        let rest = &out[at + marker.len()..];
        rest.find(MARK).map_or(rest, |end| &rest[..end])
    };
    let activities = out.find(MARK).map_or(out, |end| &out[..end]);
    let mut f = Foreground::default();
    if let Some(r) = resumed(activities, 0) {
        f.pid = process_of(activities, &r.record);
        f.bundle_id = Some(r.package);
        f.activity = Some(r.activity);
        f.task_id = r.task_id;
        f.user = Some(r.user);
    }
    let keyguard = keyguard(section("policy"));
    if let Some(k) = keyguard {
        f.keyguard_showing = Some(k.showing);
        f.locked = Some(k.showing && !k.occluded);
        f.secure = k.secure;
    }
    f.screen_on = awake(section("power")).or(keyguard.and_then(|k| k.screen_on));
    f.rotation = crate::window::WindowState::parse(section("displays")).rotation.map(crate::rotation::Rotation::degrees);
    f
}

/// An activity `dumpsys activity activities` reports as resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resumed {
    /// The `ActivityRecord`'s hash, which its `Hist` entry carries too.
    pub record: String,
    pub package: String,
    /// The class, fully qualified.
    pub activity: String,
    pub user: u32,
    pub task_id: Option<i64>,
}

/// The resumed activity of display `display` in `dumpsys activity activities`, by the strongest
/// line that names one: `topResumedActivity=` (API 32+), then `mResumedActivity:` (up to API 31),
/// then the summary's `ResumedActivity:` and `Resumed:`. A line outside any display's section
/// (output with no `Display #` headers) counts for display 0 only.
pub fn resumed(text: &str, display: u32) -> Option<Resumed> {
    let mut current: Option<u32> = None;
    let mut sections = false;
    let mut best: Option<(u8, Resumed)> = None;
    let mut legacy: Option<Resumed> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Display #") {
            current = rest.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
            sections = true;
            continue;
        }
        if line.starts_with(|c: char| !c.is_whitespace()) {
            current = None;
        }
        let Some((rank, r)) = resumed_line(line) else { continue };
        match current {
            None => {
                if legacy.is_none() {
                    legacy = Some(r);
                }
            }
            Some(d) if d == display && best.as_ref().is_none_or(|(b, _)| rank > *b) => best = Some((rank, r)),
            Some(_) => {}
        }
    }
    if sections { best.map(|(_, r)| r) } else { legacy.filter(|_| display == 0) }
}

/// One line naming a resumed `ActivityRecord`, with how strongly it says so.
fn resumed_line(line: &str) -> Option<(u8, Resumed)> {
    let line = line.trim_start();
    let (rank, rest) = [("topResumedActivity", 3), ("mResumedActivity", 2), ("ResumedActivity", 1), ("Resumed", 1)]
        .into_iter()
        .find_map(|(key, rank)| line.strip_prefix(key).map(|rest| (rank, rest)))?;
    let rest = rest.trim_start().strip_prefix([':', '='])?.trim_start();
    activity_record(rest).map(|r| (rank, r))
}

/// `ActivityRecord{<hash> u<user> <package>/<class>[}] t<task>[ ...]}`.
fn activity_record(text: &str) -> Option<Resumed> {
    let body = text.strip_prefix("ActivityRecord{")?;
    let mut words = body.split_whitespace();
    let record = words.next()?.to_owned();
    let user = words.next()?.strip_prefix('u')?.parse().ok()?;
    let component = words.next()?.trim_end_matches('}');
    let (package, class) = component.split_once('/')?;
    if package.is_empty() || class.is_empty() {
        return None;
    }
    let activity = if class.starts_with('.') { format!("{package}{class}") } else { class.to_owned() };
    let task_id = words.find_map(|w| w.trim_end_matches('}').strip_prefix('t').and_then(|t| t.parse().ok()));
    Some(Resumed { record, package: package.to_owned(), activity, user, task_id })
}

/// The pid of the process the `ActivityRecord` `record` runs in: the `app=ProcessRecord{<hash>
/// <pid>:<name>/<uid>}` of its `Hist` entry.
pub fn process_of(text: &str, record: &str) -> Option<i32> {
    let head = format!("ActivityRecord{{{record} ");
    let mut lines = text.lines().skip_while(|l| !(l.contains("Hist") && l.contains(&head)));
    lines.next()?;
    for line in lines {
        let line = line.trim_start();
        if line.starts_with("* ") || line.contains("Hist ") || line.contains("Hist #") {
            return None;
        }
        if let Some(rest) = line.strip_prefix("app=ProcessRecord{") {
            return rest.split_whitespace().nth(1)?.split_once(':')?.0.parse().ok();
        }
    }
    None
}

/// The keyguard as `dumpsys window policy`'s `KeyguardServiceDelegate` block has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyguard {
    pub showing: bool,
    pub occluded: bool,
    pub secure: Option<bool>,
    /// From `screenState=` (`SCREEN_STATE_ON`, or its number on older images) and
    /// `interactiveState=`: on while turning on or on, and awake or waking.
    pub screen_on: Option<bool>,
}

/// Reads the `KeyguardServiceDelegate` block of `dumpsys window policy`. Only that block's
/// lowercase fields count (the dump's `mKeyguardOccluded=`, `mIsShowing=` and `mSimSecure=` are
/// others'); `None` without a `showing=`.
pub fn keyguard(policy: &str) -> Option<Keyguard> {
    let block = policy.find("KeyguardServiceDelegate").map_or(policy, |at| &policy[at..]);
    let field =
        |name: &str| -> Option<&str> { block.lines().map(str::trim).find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix('='))) };
    let flag = |name: &str| field(name).and_then(|v| v.parse::<bool>().ok());
    let showing = flag("showing")?;
    // SCREEN_STATE_OFF 0, TURNING_ON 1, ON 2, TURNING_OFF 3; INTERACTIVE_STATE_SLEEP 0, WAKING 1,
    // AWAKE 2, GOING_TO_SLEEP 3.
    let screen = field("screenState").and_then(|v| match v.trim_start_matches("SCREEN_STATE_") {
        "ON" | "TURNING_ON" | "1" | "2" => Some(true),
        "OFF" | "TURNING_OFF" | "0" | "3" => Some(false),
        _ => None,
    });
    let interactive = field("interactiveState").and_then(|v| match v.trim_start_matches("INTERACTIVE_STATE_") {
        "AWAKE" | "WAKING" | "1" | "2" => Some(true),
        "SLEEP" | "GOING_TO_SLEEP" | "0" | "3" => Some(false),
        _ => None,
    });
    let screen_on = match (screen, interactive) {
        (Some(s), Some(i)) => Some(s && i),
        (s, i) => s.or(i),
    };
    Some(Keyguard { showing, occluded: flag("occluded").unwrap_or(false), secure: flag("secure"), screen_on })
}

/// Whether the screen is on by `dumpsys power`'s `mWakefulness=` (`Awake` or `Dreaming`: on;
/// `Asleep` or `Dozing`: off), else its `Display Power: state=`.
pub fn awake(power: &str) -> Option<bool> {
    let value = |key: &str| power.lines().find_map(|l| l.trim().strip_prefix(key).map(str::trim));
    match value("mWakefulness=") {
        Some("Awake" | "Dreaming") => Some(true),
        Some("Asleep" | "Dozing") => Some(false),
        _ => match value("Display Power: state=") {
            Some("ON" | "VR") => Some(true),
            Some("OFF" | "DOZE" | "DOZE_SUSPEND" | "ON_SUSPEND") => Some(false),
            _ => None,
        },
    }
}

/// SpringBoard's lock state, a Darwin notification state: 1 while the lock screen is up.
pub const IOS_LOCKSTATE: &str = "com.apple.springboard.lockstate";
/// SpringBoard's screen blanking, a Darwin notification state: 1 while the screen is off.
pub const IOS_BLANKED: &str = "com.apple.springboard.hasBlankedScreen";
/// SpringBoard's bundle id: the foreground app when no app is in front.
pub const SPRINGBOARD: &str = "com.apple.springboard";

/// The app in front of an iOS observation whose windows are front to back
/// ([`crate::a11y::ios_ax::AppOrder::apply`]): the first app window's process, else
/// SpringBoard's (home screen, lock screen).
pub fn ios_front(o: &Observation) -> Option<(String, i32)> {
    let app = o.windows.iter().find(|w| w.kind == WindowKind::Application);
    let front = app.or_else(|| o.windows.iter().find(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)))?;
    let bundle = front.bundle_id.clone().or_else(|| app.is_none().then(|| SPRINGBOARD.to_owned()))?;
    Some((bundle, front.pid))
}

/// Whether SpringBoard shows the App Switcher: its `AppSwitcherContentView` holds a scaled-down
/// card (`card:<...>`). SpringBoard keeps full-size cards behind a foreground app, so only a card
/// narrower than nine tenths of the content view counts.
pub fn app_switcher(o: &Observation) -> bool {
    let mut content: Vec<Bounds> = Vec::new();
    let mut cards: Vec<Bounds> = Vec::new();
    for w in o.windows.iter().filter(|w| w.kind != WindowKind::Application) {
        collect(&w.root, &mut content, &mut cards);
    }
    content.iter().any(|c| cards.iter().any(|k| k.width * 10 < c.width * 9))
}

fn collect(n: &A11yNode, content: &mut Vec<Bounds>, cards: &mut Vec<Bounds>) {
    if let (Some(id), Some(b)) = (n.identifier.as_deref(), n.bounds)
        && b.width > 0
        && b.height > 0
    {
        if id == "AppSwitcherContentView" {
            content.push(b);
        } else if id.starts_with("card:") {
            cards.push(b);
        }
    }
    for c in &n.children {
        collect(c, content, cards);
    }
}

/// An iOS device's [`Foreground`]: SpringBoard's `lockstate` and `hasBlankedScreen` states, the
/// interface orientation, and the observation's apps (`None`: not read).
pub fn ios(lockstate: Option<u64>, blanked: Option<u64>, orientation: Option<&str>, o: Option<&Observation>) -> Foreground {
    let mut f = Foreground {
        locked: lockstate.map(|s| s != 0),
        screen_on: blanked.map(|s| s == 0),
        orientation: orientation.map(str::to_owned),
        ..Foreground::default()
    };
    if let Some(o) = o {
        if let Some((bundle, pid)) = ios_front(o) {
            f.bundle_id = Some(bundle);
            f.pid = Some(pid);
        }
        f.app_switcher = Some(app_switcher(o));
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a11y::Role;
    use crate::a11y::ios_ax::Window;

    fn fixture(name: &str) -> String {
        let path = format!("{}/testdata/foreground/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// Verbatim `dumpsys activity activities` from API 29 to 36 emulators, each with Contacts in
    /// front of Settings and the launcher: the resumed activity, its task, user and pid.
    #[test]
    fn resumed_activity_and_pid_from_api_29_to_36() {
        let want: [(u32, &str, &str, i64, i32); 8] = [
            (29, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 7, 3061),
            (30, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 11, 4920),
            (31, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 15, 3448),
            (32, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 13, 3485),
            (33, "com.google.android.contacts", "com.google.android.apps.contacts.activities.OnboardingSignInActivity", 11, 2359),
            (34, "com.google.android.contacts", "com.google.android.apps.contacts.activities.OnboardingSignInActivity", 10, 2521),
            (35, "com.google.android.contacts", "com.android.contacts.activities.PeopleActivity", 10, 3259),
            (36, "com.google.android.contacts", "com.android.contacts.activities.PeopleActivity", 10, 3220),
        ];
        for (api, package, activity, task, pid) in want {
            let text = fixture(&format!("activities-api{api}.txt"));
            let r = resumed(&text, 0).unwrap_or_else(|| panic!("API {api}: nothing resumed"));
            assert_eq!((r.package.as_str(), r.activity.as_str(), r.task_id, r.user), (package, activity, Some(task), 0), "API {api}");
            assert_eq!(process_of(&text, &r.record), Some(pid), "API {api}: the pid of {}", r.record);
            assert_eq!(resumed(&text, 1), None, "API {api}: display 1 has nothing");
        }
    }

    #[test]
    fn the_strongest_line_of_the_asked_display_wins() {
        let text = "Display #0 (activities from top to bottom):\n  \
                    ResumedActivity: ActivityRecord{a u0 com.old/.Old t1}\n  \
                    topResumedActivity=ActivityRecord{b u10 com.cover/com.cover.Main t2 f}}\n\
                    Display #7 (activities from top to bottom):\n  \
                    topResumedActivity=ActivityRecord{c u0 com.inner/.Main t3}\n";
        let r = resumed(text, 0).expect("display 0");
        assert_eq!((r.package.as_str(), r.activity.as_str(), r.user, r.task_id), ("com.cover", "com.cover.Main", 10, Some(2)));
        assert_eq!(resumed(text, 7).map(|r| r.activity), Some("com.inner.Main".to_owned()));
        // No display headers: a line counts for display 0 only.
        let legacy = "  mResumedActivity: ActivityRecord{one u0 com.a/.A t8}\n";
        assert_eq!(resumed(legacy, 0).map(|r| r.package), Some("com.a".to_owned()));
        assert_eq!(resumed(legacy, 1), None);
        assert_eq!(resumed("ACTIVITY MANAGER ACTIVITIES\nDisplay #0 (activities from top to bottom):\n", 0), None, "still booting");
    }

    #[test]
    fn keyguard_and_screen_from_window_policy() {
        let k = keyguard(&fixture("policy-keyguard-api36.txt")).expect("showing");
        assert_eq!(k, Keyguard { showing: true, occluded: false, secure: Some(false), screen_on: Some(true) });
        let k = keyguard(&fixture("policy-unlocked-api36.txt")).expect("unlocked");
        assert_eq!((k.showing, k.screen_on), (false, Some(true)));
        let k = keyguard(&fixture("policy-asleep-api36.txt")).expect("asleep");
        assert_eq!((k.showing, k.screen_on), (false, Some(false)));
        // Older images print the states as numbers; an occluded keyguard isn't locked.
        let old = "    KeyguardServiceDelegate\n      showing=true\n      occluded=true\n      screenState=2\n      interactiveState=2\n";
        assert_eq!(keyguard(old), Some(Keyguard { showing: true, occluded: true, secure: None, screen_on: Some(true) }));
        assert_eq!(keyguard("mKeyguardOccluded=false\n"), None, "no delegate block: unknown");
    }

    #[test]
    fn wakefulness_says_whether_the_screen_is_on() {
        assert_eq!(awake("  mWakefulness=Awake\n"), Some(true));
        assert_eq!(awake("  mWakefulness=Dreaming\n"), Some(true));
        assert_eq!(awake("  mWakefulness=Asleep\nDisplay Power: state=OFF\n"), Some(false));
        assert_eq!(awake("  mWakefulness=Dozing\n"), Some(false));
        assert_eq!(awake("Display Power: state=ON\n"), Some(true));
        assert_eq!(awake(""), None);
    }

    /// The whole Android shell: each section read, the power state before the policy's, and the
    /// display's rotation.
    #[test]
    fn android_reads_every_section() {
        let out = format!(
            "{}\n{MARK}policy\n{}\n{MARK}power\n  mWakefulness=Awake\n{MARK}displays\n{}\n{MARK}end\n",
            fixture("activities-api36.txt"),
            fixture("policy-keyguard-api36.txt"),
            std::fs::read_to_string(format!("{}/testdata/dumpsys-window-displays-hole-r1-api36.txt", env!("CARGO_MANIFEST_DIR")))
                .expect("displays"),
        );
        let f = android(&out);
        assert_eq!(
            f,
            Foreground {
                bundle_id: Some("com.google.android.contacts".into()),
                pid: Some(3220),
                activity: Some("com.android.contacts.activities.PeopleActivity".into()),
                task_id: Some(10),
                user: Some(0),
                screen_on: Some(true),
                locked: Some(true),
                keyguard_showing: Some(true),
                secure: Some(false),
                rotation: Some(270),
                ..Foreground::default()
            }
        );
        assert_eq!(f.to_json()["app_switcher"], Value::Null);
        // A guest still booting: nothing resumed, no keyguard block, no wakefulness.
        assert_eq!(android(&format!("{MARK}policy\n{MARK}power\n{MARK}displays\n{MARK}end\n")), Foreground::default());
        assert!(ANDROID_COMMAND.matches(MARK).count() == 4, "every section is marked");
    }

    fn node(id: Option<&str>, bounds: (i32, i32), children: Vec<A11yNode>) -> A11yNode {
        let mut n = A11yNode::new(Role::Other);
        n.identifier = id.map(str::to_owned);
        n.bounds = Some(Bounds { x: 0, y: 0, width: bounds.0, height: bounds.1 });
        n.children = children;
        n
    }

    fn window(pid: i32, bundle: &str, kind: WindowKind, root: A11yNode) -> Window {
        Window { pid, bundle_id: Some(bundle.into()), kind, class: None, bounds: None, focused: false, root }
    }

    fn observation(windows: Vec<Window>) -> Observation {
        Observation { windows, focus: None, errors: vec![], enabled_app_accessibility: false, automation: None, helper_ms: 0.0 }
    }

    #[test]
    fn ios_front_app_springboard_and_the_switcher() {
        let springboard = |root| window(40, SPRINGBOARD, WindowKind::System, root);
        let app = window(812, "com.apple.Preferences", WindowKind::Application, node(None, (1179, 2556), vec![]));
        // An app in front of SpringBoard, which keeps a full-size card behind it.
        let behind =
            node(Some("AppSwitcherContentView"), (1179, 2556), vec![node(Some("card:com.apple.Preferences:"), (1179, 2556), vec![])]);
        let o = observation(vec![springboard(behind.clone()), app.clone()]);
        let f = ios(Some(0), Some(0), Some("portrait"), Some(&o));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.app_switcher), (Some("com.apple.Preferences"), Some(812), Some(false)));
        assert_eq!((f.locked, f.screen_on, f.orientation.as_deref()), (Some(false), Some(true), Some("portrait")));
        // The switcher: scaled cards.
        let up = node(Some("AppSwitcherContentView"), (1179, 2556), vec![node(Some("card:com.apple.Preferences:"), (700, 1500), vec![])]);
        assert!(app_switcher(&observation(vec![springboard(up)])));
        // The lock screen: no app window, SpringBoard in front, locked and blanked.
        let o = observation(vec![springboard(node(None, (1179, 2556), vec![]))]);
        let f = ios(Some(1), Some(1), None, Some(&o));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.locked, f.screen_on), (Some(SPRINGBOARD), Some(40), Some(true), Some(false)));
        assert_eq!(ios(None, None, None, None), Foreground::default());
    }
}
