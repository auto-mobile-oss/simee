//! `display_profile` on Android (#2484): the display-cutout and navigation-bar overlays (`cmd
//! overlay`), an OEM persona's display facets and force dark (`debug.hwui.force_dark`), set and
//! read back; and the rotation lock `rotate` takes (`lock`, `user_rotation`). The commands, the
//! reading of what they print and the persona table are `sim_core::display_profile`. Stock only
//! (#2428): the `adb` binary runs the commands; the native path (the guest channel) is missing.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::android_settings::Argv;
use sim_core::display_profile::{self as dp, Group};
use sim_core::fault::refusal;
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::{opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["display_profile"];

/// The device's baseline record, in its simee state directory.
const RECORD_FILE: &str = "display_profile.json";

/// How long an overlay change gets to read back: `cmd overlay` returns before the framework applies it.
const SETTLE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(200);

/// A call's request, its parameters checked and the persona's facets resolved.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Request {
    pub oem: Option<&'static str>,
    pub cutout: Option<String>,
    pub nav_mode: Option<String>,
    pub force_dark: Option<bool>,
}

/// The persona's facets first, then each explicit parameter over them.
pub(crate) fn parse(p: &Value) -> Result<Request, String> {
    let mut req = Request::default();
    if let Some(id) = str_param(p, "oem") {
        let persona = dp::find_persona(id)?;
        req.oem = Some(persona.id);
        // A persona is the whole display: a facet it doesn't set is put back (no cutout, the
        // baseline navigation), so one persona doesn't leave the last one's overlays behind.
        req.cutout = Some(persona.cutout.unwrap_or("none").to_owned());
        req.nav_mode = Some(persona.nav_mode.unwrap_or("default").to_owned());
    }
    for (group, slot) in [(Group::Cutout, &mut req.cutout), (Group::Nav, &mut req.nav_mode)] {
        match p.get(group.name()) {
            None | Some(Value::Null) => {}
            Some(Value::String(v)) => {
                group.check(v)?;
                *slot = Some(v.clone());
            }
            Some(other) => return Err(format!("`{}` must be a string, not {other}", group.name())),
        }
    }
    req.force_dark = opt_bool(p, "force_dark")?;
    Ok(req)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    let record = d.state_dir().map(|dir| dir.join(RECORD_FILE));
    crate::backend::run(
        "display_profile",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| -> Result<(), String> { Err("no native display_profile path yet".into()) },
            |_: &mut (), ()| -> Result<Value, String> { Err("no native display_profile path yet".into()) },
        ),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| apply(&adb, api, &req, SETTLE, record.as_deref())),
    )
}

/// Runs one command that changes something; a refusal in its output or a non-zero exit is an error naming it.
fn run(sh: &impl Shell, argv: &Argv, ran: &mut Vec<String>) -> Result<String, String> {
    let line = argv.join(" ");
    let (out, code) = sh.run(argv)?;
    ran.push(line.clone());
    if let Some(why) = refusal(&out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    match code {
        Some(0) => Ok(out),
        Some(n) => Err(format!("`{line}` failed (exit {n}): {}", out.trim())),
        None => Err(format!("`{line}` printed too much and was stopped")),
    }
}

fn overlays(sh: &impl Shell) -> Result<Vec<dp::Overlay>, String> {
    let mut ran = Vec::new();
    let argv: Argv = ["cmd", "overlay", "list", "android"].map(str::to_owned).to_vec();
    run(sh, &argv, &mut ran).map(|out| dp::parse_overlays(&out))
}

fn api_level(sh: &impl Shell, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let (out, _) = sh.run(&["getprop".to_owned(), "ro.build.version.sdk".to_owned()])?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// The navigation overlays enabled before simee's first change to it, by group name (only
/// `nav_mode` has a `default`): what `default` puts back. Kept in the device's simee state directory until `default` restores it.
type Baseline = BTreeMap<String, Vec<String>>;

fn load_baseline(path: Option<&Path>) -> Result<Baseline, String> {
    let Some(path) = path else { return Ok(Baseline::new()) };
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("{} isn't simee's display profile record ({e}); delete it, or fix it, to go on", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Baseline::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn save_baseline(path: Option<&Path>, baseline: &Baseline) -> Result<(), String> {
    let Some(path) = path else { return Ok(()) };
    if baseline.is_empty() {
        return std::fs::remove_file(path)
            .or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    let text = serde_json::to_vec(baseline).map_err(|e| e.to_string())?;
    // An AVD only the stock emulator has run has no simee state directory yet.
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Applies `req`, then reads the cutout, navigation mode and force dark back, waiting up to
/// `settle` for each asked-for value to read as asked. Below API 29 there are no overlay
/// categories to read: `cutout` and `nav_mode` are `null` there, and asking for one is an error.
/// `previous` is what each read as before this call; the overlays in force before simee's first
/// change to a group are recorded at `record`, for `nav_mode: default` to put back.
pub(crate) fn apply(sh: &impl Shell, api: Option<u32>, req: &Request, settle: Duration, record: Option<&Path>) -> Result<Value, String> {
    let api = api_level(sh, api)?;
    let asks = req.cutout.is_some() || req.nav_mode.is_some();
    if api < dp::API_OVERLAYS && (asks || req.force_dark.is_some()) {
        return Err(format!("display overlays and force dark need API {}+; this device is API {api}", dp::API_OVERLAYS));
    }
    let mut ran = Vec::new();
    let before = if api >= dp::API_OVERLAYS { overlays(sh)? } else { Vec::new() };
    let mut baseline = load_baseline(record)?;
    // `default` with nothing recorded: simee hasn't changed the group, so what is there is the image's own.
    let groups = [(Group::Cutout, &req.cutout), (Group::Nav, &req.nav_mode)]
        .map(|(g, want)| (g, want.as_ref().filter(|v| *v != "default" || baseline.contains_key(g.name()))));
    for (group, want) in groups {
        if let Some(value) = want {
            // The state before simee's first change is what `default` returns to; a later change
            // keeps it. Recorded before anything runs, so a failure part-way still has it.
            if group == Group::Nav && *value != "default" && !baseline.contains_key(group.name()) {
                baseline.insert(group.name().to_owned(), dp::enabled(group, &before));
                save_baseline(record, &baseline)?;
            }
            for argv in dp::overlay_commands(group, &before, value, baseline.get(group.name()).map(Vec::as_slice))? {
                run(sh, &argv, &mut ran)?;
            }
        }
    }
    if let Some(on) = req.force_dark {
        run(sh, &dp::force_dark_command(on), &mut ran)?;
    }
    let deadline = Instant::now() + settle;
    let mut now = before.clone();
    if api >= dp::API_OVERLAYS {
        loop {
            now = overlays(sh)?;
            let settled =
                groups.iter().all(|(g, want)| want.is_none_or(|v| dp::in_force(*g, &now, v, baseline.get(g.name()).map(Vec::as_slice))));
            if settled || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(POLL);
        }
    }
    for (group, want) in groups {
        if let Some(value) = want {
            if !dp::in_force(group, &now, value, baseline.get(group.name()).map(Vec::as_slice)) {
                return Err(format!("{} reads `{}` after setting it `{value}`", group.name(), dp::current(group, &now)));
            }
            // Back where it started: nothing left to restore.
            if *value == "default" {
                baseline.remove(group.name());
            }
        }
    }
    save_baseline(record, &baseline)?;
    let force_dark = if api >= dp::API_OVERLAYS { Some(dp::parse_force_dark(&sh.run(&dp::force_dark_read())?.0)) } else { None };
    if let Some(on) = req.force_dark
        && force_dark != Some(on)
    {
        return Err(format!(
            "force dark reads {} after setting it {}",
            force_dark.map_or("nothing", |f| if f { "on" } else { "off" }),
            if on { "on" } else { "off" }
        ));
    }
    let read = |g: Group| (api >= dp::API_OVERLAYS).then(|| dp::current(g, &now));
    let prior = |g: Group| (api >= dp::API_OVERLAYS).then(|| dp::current(g, &before));
    let avail = |g: Group| (api >= dp::API_OVERLAYS).then(|| dp::available(g, &now));
    let mut out = json!({
        "cutout": read(Group::Cutout),
        "nav_mode": read(Group::Nav),
        "force_dark": force_dark,
        "previous": {"cutout": prior(Group::Cutout), "nav_mode": prior(Group::Nav)},
        "available": {"cutout": avail(Group::Cutout), "nav_mode": avail(Group::Nav)},
        "commands": ran,
    });
    if let Some(oem) = req.oem {
        out["oem"] = json!(oem);
    }
    Ok(out)
}

/// `rotate`'s `(lock, user_rotation)`.
pub(crate) type RotationAsk = (Option<bool>, Option<u8>);

/// The rotation lock of `rotate {lock?, user_rotation?}`: `None` when neither is given (a plain
/// turn). Both are settings, so the result is what they read back as, not a guest's rotation.
pub(crate) fn rotation_request(p: &Value) -> Result<Option<RotationAsk>, String> {
    let lock = opt_bool(p, "lock")?;
    let user = match p.get("user_rotation") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(n @ 0..=3) => Some(n as u8),
            _ => return Err(format!("`user_rotation` must be 0 (upright), 1 (90°), 2 (180°) or 3 (270°), not {v}")),
        },
    };
    Ok((lock.is_some() || user.is_some()).then_some((lock, user)))
}

/// What a side set while auto-rotate is on does: nothing the screen shows.
const SIDE_WITHOUT_LOCK: &str =
    "auto-rotate is on, so the screen follows the sensor and not `user_rotation`: `lock: true` with it turns the screen to that side";

/// Sets the lock and side, reads both back: `{locked, user_rotation, note?}`.
pub(crate) fn rotation(sh: &impl Shell, lock: Option<bool>, user: Option<u8>) -> Result<Value, String> {
    let mut ran = Vec::new();
    for argv in dp::rotation_commands(lock, user) {
        run(sh, &argv, &mut ran)?;
    }
    let [l, u] = dp::rotation_reads();
    let (locked, side) = dp::parse_rotation(&sh.run(&l)?.0, &sh.run(&u)?.0);
    if let Some(want) = lock
        && locked != Some(want)
    {
        return Err(format!("the rotation lock reads {locked:?} after setting it {want}"));
    }
    if let Some(want) = user
        && side != Some(want)
    {
        return Err(format!("user_rotation reads {side:?} after setting it {want}"));
    }
    let mut out = json!({"locked": locked, "user_rotation": side});
    if user.is_some() && locked == Some(false) {
        out["note"] = json!(SIDE_WITHOUT_LOCK);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A guest with the overlays of an AOSP image and the properties and settings these commands set.
    struct Guest {
        log: RefCell<Vec<String>>,
        /// Enabled overlays.
        on: RefCell<Vec<String>>,
        props: RefCell<BTreeMap<String, String>>,
        /// Whether `cmd overlay enable-exclusive` takes effect.
        stuck: bool,
    }

    impl Guest {
        fn new() -> Self {
            Guest {
                log: RefCell::default(),
                on: RefCell::new(vec!["com.android.internal.systemui.navbar.gestural".to_owned()]),
                props: RefCell::default(),
                stuck: false,
            }
        }
    }

    const INSTALLED: [&str; 6] = [
        "com.android.internal.display.cutout.emulation.corner",
        "com.android.internal.display.cutout.emulation.hole",
        "com.android.internal.display.cutout.emulation.tall",
        "com.android.internal.systemui.navbar.gestural",
        "com.android.internal.systemui.navbar.threebutton",
        "com.android.internal.systemui.navbar.twobutton",
    ];

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            if !matches!(w.as_slice(), ["cmd", "overlay", "list", ..] | ["getprop", "debug.hwui.force_dark"] | ["settings", "get", ..]) {
                self.log.borrow_mut().push(line.clone());
            }
            let out = match w.as_slice() {
                ["getprop", "ro.build.version.sdk"] => "34\n".into(),
                ["getprop", name] => format!("{}\n", self.props.borrow().get(*name).cloned().unwrap_or_default()),
                ["setprop", name, v] => {
                    self.props.borrow_mut().insert((*name).to_owned(), (*v).to_owned());
                    String::new()
                }
                ["cmd", "overlay", "list", "android"] => {
                    let on = self.on.borrow();
                    let mut s = "android\n".to_owned();
                    for pkg in INSTALLED {
                        s += &format!("[{}] {pkg}\n", if on.iter().any(|o| o == pkg) { "x" } else { " " });
                    }
                    s
                }
                ["cmd", "overlay", "enable-exclusive", "--category", pkg] => {
                    if !self.stuck {
                        let prefix = pkg.rsplit_once('.').map(|(p, _)| p.to_owned()).unwrap_or_default();
                        self.on.borrow_mut().retain(|o| !o.starts_with(&prefix));
                        self.on.borrow_mut().push((*pkg).to_owned());
                    }
                    String::new()
                }
                ["cmd", "overlay", "disable", pkg] => {
                    self.on.borrow_mut().retain(|o| o != pkg);
                    String::new()
                }
                ["settings", "put", "system", key, v] => {
                    self.props.borrow_mut().insert((*key).to_owned(), (*v).to_owned());
                    String::new()
                }
                ["settings", "get", "system", key] => {
                    format!("{}\n", self.props.borrow().get(*key).cloned().unwrap_or_else(|| "null".into()))
                }
                _ => return Ok((format!("fake guest: {line}\n"), Some(1))),
            };
            Ok((out, Some(0)))
        }
    }

    fn go(g: &Guest, p: Value) -> Result<Value, String> {
        apply(g, Some(34), &parse(&p)?, Duration::ZERO, None)
    }

    /// Like [`go`], with the baseline record at `record`.
    fn go_recorded(g: &Guest, p: Value, record: &Path) -> Result<Value, String> {
        apply(g, Some(34), &parse(&p)?, Duration::ZERO, Some(record))
    }

    #[test]
    fn with_nothing_asked_it_reads_and_runs_nothing() {
        let g = Guest::new();
        let r = go(&g, json!({})).expect("read");
        assert_eq!((&r["cutout"], &r["nav_mode"], &r["force_dark"]), (&json!("none"), &json!("gesture"), &json!(false)));
        assert_eq!(r["available"]["cutout"], json!(["none", "corner", "hole", "tall"]), "{r}");
        assert_eq!(r["commands"], json!([]));
        assert!(g.log.borrow().is_empty());
    }

    #[test]
    fn a_cutout_and_a_navigation_mode_are_set_and_read_back() {
        let g = Guest::new();
        let r = go(&g, json!({"cutout": "tall", "nav_mode": "threebutton", "force_dark": true})).expect("set");
        assert_eq!((&r["cutout"], &r["nav_mode"], &r["force_dark"]), (&json!("tall"), &json!("threebutton"), &json!(true)));
        assert_eq!(
            g.log.borrow().clone(),
            [
                "cmd overlay enable-exclusive --category com.android.internal.display.cutout.emulation.tall",
                "cmd overlay enable-exclusive --category com.android.internal.systemui.navbar.threebutton",
                "cmd overlay disable com.android.internal.systemui.navbar.gestural",
                "setprop debug.hwui.force_dark true",
            ]
        );
        let r = go(&g, json!({"cutout": "none"})).expect("clear");
        assert_eq!(r["cutout"], "none");
        assert_eq!(r["commands"], json!(["cmd overlay disable com.android.internal.display.cutout.emulation.tall"]));
    }

    #[test]
    fn a_persona_sets_its_facets_and_an_explicit_value_wins() {
        let g = Guest::new();
        let r = go(&g, json!({"oem": "samsung-oneui"})).expect("samsung");
        assert_eq!((&r["oem"], &r["cutout"], &r["nav_mode"]), (&json!("samsung-oneui"), &json!("hole"), &json!("threebutton")));
        let r = go(&g, json!({"oem": "samsung-oneui", "cutout": "corner"})).expect("override");
        assert_eq!(r["cutout"], "corner");
        let r = go(&Guest::new(), json!({"oem": "pixel-baseline"})).expect("pixel");
        assert_eq!(r["commands"], json!([]), "on a device simee hasn't changed, a persona with no display facets changes nothing");
    }

    fn record_path(name: &str) -> (sim_core::scratch::Scratch, std::path::PathBuf) {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-display-profile-{name}"));
        let record = dir.join("display_profile.json");
        (dir, record)
    }

    #[test]
    fn a_persona_undoes_the_one_before_it_and_default_restores_what_the_image_had() {
        let (_dir, record) = record_path("personas");
        let g = Guest::new();
        let r = go_recorded(&g, json!({"oem": "samsung-oneui"}), &record).expect("samsung");
        assert_eq!((&r["cutout"], &r["nav_mode"]), (&json!("hole"), &json!("threebutton")));
        assert_eq!(r["previous"], json!({"cutout": "none", "nav_mode": "gesture"}), "what it read before the change");
        let r = go_recorded(&g, json!({"oem": "pixel-baseline"}), &record).expect("pixel");
        assert_eq!((&r["cutout"], &r["nav_mode"]), (&json!("none"), &json!("gesture")), "the hole and the bar are undone: {r}");
        assert_eq!(r["previous"], json!({"cutout": "hole", "nav_mode": "threebutton"}));
        assert!(!record.exists(), "back at the baseline, nothing left recorded");
        // The same, a change at a time: the first one's state is what `default` returns to.
        go_recorded(&g, json!({"nav_mode": "twobutton"}), &record).expect("two");
        go_recorded(&g, json!({"nav_mode": "threebutton"}), &record).expect("three");
        let r = go_recorded(&g, json!({"nav_mode": "default"}), &record).expect("default");
        assert_eq!(r["nav_mode"], "gesture", "the mode the image started with, not the framework's base: {r}");
        let _ = std::fs::remove_dir_all(record.parent().expect("dir"));
    }

    #[test]
    fn a_fresh_avd_gets_its_state_directory_and_a_corrupt_record_is_an_error() {
        let root = sim_core::scratch::Scratch::new("simee-display-profile-fresh");
        let record = root.join("simee").join("display_profile.json");
        let g = Guest::new();
        go_recorded(&g, json!({"nav_mode": "threebutton"}), &record).expect("a directory that doesn't exist yet");
        assert!(record.exists(), "the baseline is recorded");
        std::fs::write(&record, "not json").expect("corrupt it");
        let e = go_recorded(&g, json!({"nav_mode": "default"}), &record).expect_err("corrupt");
        assert!(e.contains("display_profile.json isn't simee's display profile record"), "{e}");
    }

    #[test]
    fn a_bad_value_is_refused_before_the_device() {
        assert!(parse(&json!({"cutout": "notch"})).expect_err("name").starts_with("`cutout` must be one of"));
        assert!(parse(&json!({"cutout": 3})).is_err());
        assert!(parse(&json!({"oem": "nokia"})).expect_err("persona").contains("samsung-oneui"));
        assert_eq!(parse(&json!({"force_dark": "yes"})), Err("`force_dark` must be true or false, not \"yes\"".into()));
    }

    #[test]
    fn an_overlay_the_image_lacks_or_that_never_applies_is_an_error() {
        let e = go(&Guest::new(), json!({"cutout": "waterfall"})).expect_err("not installed");
        assert!(e.contains("this system image has no"), "{e}");
        let g = Guest { stuck: true, ..Guest::new() };
        let e = go(&g, json!({"cutout": "hole"})).expect_err("stuck");
        assert_eq!(e, "cutout reads `none` after setting it `hole`");
    }

    #[test]
    fn an_older_guest_has_no_overlays_to_ask_for() {
        let g = Guest::new();
        let e = apply(&g, Some(28), &parse(&json!({"cutout": "hole"})).expect("parses"), Duration::ZERO, None).expect_err("API 28");
        assert_eq!(e, "display overlays and force dark need API 29+; this device is API 28");
        let r = apply(&g, Some(28), &Request::default(), Duration::ZERO, None).expect("read");
        assert_eq!((&r["cutout"], &r["force_dark"]), (&Value::Null, &Value::Null));
    }

    #[test]
    fn the_api_level_comes_from_the_guest_when_the_avd_does_not_say() {
        let g = Guest::new();
        apply(&g, None, &Request { force_dark: Some(true), ..Request::default() }, Duration::ZERO, None).expect("set");
        assert_eq!(g.log.borrow().first().map(String::as_str), Some("getprop ro.build.version.sdk"));
    }

    #[test]
    fn rotation_locks_to_a_side_and_reads_it_back() {
        let g = Guest::new();
        let r = rotation(&g, Some(true), Some(1)).expect("lock");
        assert_eq!((&r["locked"], &r["user_rotation"]), (&json!(true), &json!(1)));
        assert_eq!(g.log.borrow().clone(), ["settings put system user_rotation 1", "settings put system accelerometer_rotation 0"]);
        let r = rotation(&g, Some(false), None).expect("unlock");
        assert_eq!((&r["locked"], &r["user_rotation"]), (&json!(false), &json!(1)));
        assert!(r.get("note").is_none(), "an unlock alone asks for no side: {r}");
    }

    #[test]
    fn a_side_set_while_auto_rotate_is_on_says_it_turns_nothing() {
        let g = Guest::new();
        assert!(rotation(&g, Some(true), Some(1)).expect("locked").get("note").is_none());
        let r = rotation(&g, Some(false), Some(3)).expect("side alone");
        assert_eq!((&r["locked"], &r["user_rotation"]), (&json!(false), &json!(3)));
        assert!(r["note"].as_str().is_some_and(|n| n.contains("`lock: true`")), "{r}");
    }

    #[test]
    fn a_rotation_request_is_checked_before_the_device() {
        assert_eq!(rotation_request(&json!({})), Ok(None));
        assert_eq!(rotation_request(&json!({"lock": true})), Ok(Some((Some(true), None))));
        assert_eq!(rotation_request(&json!({"user_rotation": 3})), Ok(Some((None, Some(3)))));
        assert!(rotation_request(&json!({"user_rotation": 4})).expect_err("range").starts_with("`user_rotation` must be 0"));
        assert!(rotation_request(&json!({"lock": "yes"})).is_err());
    }
}
