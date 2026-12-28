//! Android's side of iOS's settings methods (#159): `appearance` as `cmd uimode night`, `privacy` as
//! runtime permissions (`pm grant|revoke`) or, for an app built before them, app-ops (`appops
//! set`), `content_size` as `settings put system font_scale`, and `display_density` as `wm density`
//! / `wm size`. The mappings from iOS's names, the commands, and the reading of what the device
//! prints back. No I/O: `sim-api`'s `android_settings.rs` runs the commands over adb.
//!
//! The iOS↔Android mapping is in docs/api.md ("Android settings").

use std::collections::BTreeMap;

use crate::debug::CONTENT_SIZES;
use crate::device::{PrivacyAction, PrivacyState};

/// One shell command, as its words: adb's `exec` quotes each for the guest's shell.
pub type Argv = Vec<String>;

fn argv(words: &[&str]) -> Argv {
    words.iter().map(|w| (*w).to_owned()).collect()
}

// ---------------------------------------------------------------------------------------------
// appearance

/// `appearance`'s mode on Android: `cmd uimode night`'s `no`, `yes` and `auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Night {
    Light,
    Dark,
    Auto,
}

impl Night {
    /// `appearance`'s `mode`: light, dark, or (Android only) auto, which follows the time of day.
    pub fn parse(mode: &str) -> Result<Night, String> {
        match mode {
            "light" => Ok(Night::Light),
            "dark" => Ok(Night::Dark),
            "auto" => Ok(Night::Auto),
            other => Err(format!("unknown mode `{other}` (light, dark or auto)")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Night::Light => "light",
            Night::Dark => "dark",
            Night::Auto => "auto",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Night::Light => "no",
            Night::Dark => "yes",
            Night::Auto => "auto",
        }
    }

    /// The command that sets it.
    pub fn set(self) -> Argv {
        argv(&["cmd", "uimode", "night", self.word()])
    }
}

/// The command that reads the night mode back.
pub fn night_get() -> Argv {
    argv(&["cmd", "uimode", "night"])
}

/// `cmd uimode night`'s answer ("Night mode: yes") as `appearance`'s mode name: light, dark, auto,
/// or what the device said when it is none of them (`custom`, a schedule set in Settings, API 30+).
pub fn parse_night(out: &str) -> Option<String> {
    let word = out.lines().find_map(|l| l.trim().strip_prefix("Night mode:"))?.trim();
    Some(
        match word {
            "no" => "light",
            "yes" => "dark",
            "auto" => "auto",
            other if !other.is_empty() => other,
            _ => return None,
        }
        .to_owned(),
    )
}

// ---------------------------------------------------------------------------------------------
// content_size

/// The font scale each of iOS's Dynamic Type sizes (in [`CONTENT_SIZES`]' order) becomes. iOS's
/// default, large, is Android's 1.0; Android's own steps follow (0.85 Small, 1.15 Large, 1.3
/// Largest, and API 34's 1.5, 1.8 and 2.0), and the four largest accessibility sizes share 2.0,
/// the most Android's settings offer and the end of API 34's non-linear font scaling.
pub const FONT_SCALES: [f64; 12] = [0.8, 0.85, 0.9, 1.0, 1.15, 1.3, 1.5, 1.8, 2.0, 2.0, 2.0, 2.0];

/// The font scale with no setting: the system's default.
pub const DEFAULT_FONT_SCALE: f64 = 1.0;

/// What `content_size` sets on Android.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontSize {
    /// One of iOS's sizes, by index in [`CONTENT_SIZES`].
    Category(usize),
    /// The system's own default: the setting removed.
    Reset,
}

impl FontSize {
    /// `content_size`'s `size`: an iOS size name, its index 0-11, or `reset`.
    pub fn parse(size: &str) -> Result<FontSize, String> {
        if size == "reset" {
            return Ok(FontSize::Reset);
        }
        crate::debug::content_size(size)
            .and_then(|i| usize::try_from(i).ok())
            .map(FontSize::Category)
            .ok_or_else(|| format!("unknown size `{size}` ({}, 0-11, or reset)", CONTENT_SIZES.join(", ")))
    }

    /// The iOS size name it asks for; `None` for a reset.
    pub fn name(self) -> Option<&'static str> {
        match self {
            FontSize::Category(i) => Some(CONTENT_SIZES[i]),
            FontSize::Reset => None,
        }
    }

    /// The scale it puts in place.
    pub fn scale(self) -> f64 {
        match self {
            FontSize::Category(i) => FONT_SCALES[i],
            FontSize::Reset => DEFAULT_FONT_SCALE,
        }
    }

    /// The command that sets it.
    pub fn set(self) -> Argv {
        match self {
            FontSize::Category(i) => {
                let mut cmd = argv(&["settings", "put", "system", "font_scale"]);
                cmd.push(FONT_SCALES[i].to_string());
                cmd
            }
            FontSize::Reset => argv(&["settings", "delete", "system", "font_scale"]),
        }
    }
}

/// `argv` (a `settings`, `pm` or `appops` command built here) for user `user`. All three act on user 0
/// when told nothing, which is no driver's on Android Automotive (#5129).
pub fn for_user(argv: Argv, user: u32) -> Argv {
    // `settings` takes the user before its verb, the others after it.
    let at = match argv.first().map(String::as_str) {
        _ if user == 0 => return argv,
        Some("settings") => 1,
        Some("pm" | "appops") => 2,
        _ => return argv,
    };
    let mut out = argv;
    out.splice(at..at, ["--user".to_owned(), user.to_string()]);
    out
}

/// The command that reads the font scale back.
pub fn font_scale_get() -> Argv {
    argv(&["settings", "get", "system", "font_scale"])
}

/// `settings get system font_scale`'s answer: the scale, or `None` when nothing is set (`null`).
pub fn parse_font_scale(out: &str) -> Result<Option<f64>, String> {
    match out.trim() {
        "null" | "" => Ok(None),
        word => word.parse::<f64>().map(Some).map_err(|_| format!("font_scale reads `{word}`, not a number")),
    }
}

/// Every iOS size that has `scale`, smallest first: more than one where sizes share a scale.
pub fn sizes_of_scale(scale: f64) -> Vec<&'static str> {
    FONT_SCALES.iter().zip(CONTENT_SIZES).filter(|(s, _)| (**s - scale).abs() < 1e-6).map(|(_, n)| *n).collect()
}

/// The iOS size a font scale is (the smallest of those that share it), if it is one of them.
pub fn size_of_scale(scale: f64) -> Option<&'static str> {
    FONT_SCALES.iter().position(|s| (s - scale).abs() < 1e-6).map(|i| CONTENT_SIZES[i])
}

// ---------------------------------------------------------------------------------------------
// display_density

/// The densities `display_density` accepts: below 72 or above 1000 dpi nothing draws usefully.
pub const DPI_RANGE: std::ops::RangeInclusive<u32> = 72..=1000;
/// Each side of a size `display_density` accepts, in pixels.
pub const SIDE_RANGE: std::ops::RangeInclusive<u32> = 100..=8192;

/// What `display_density` changes; `None` leaves that one alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub dpi: Option<u32>,
    pub size: Option<(u32, u32)>,
    pub reset: bool,
}

/// A size as `wm size` writes it, `<width>x<height>`.
pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

impl Display {
    /// Checks a request: reset alone, or a density and a size each in range.
    pub fn new(dpi: Option<u64>, resolution: Option<&str>, reset: bool) -> Result<Display, String> {
        if reset && (dpi.is_some() || resolution.is_some()) {
            return Err("`display_density` reset takes no `dpi` or `resolution`: it puts both back".into());
        }
        let dpi = dpi
            .map(|d| {
                u32::try_from(d)
                    .ok()
                    .filter(|d| DPI_RANGE.contains(d))
                    .ok_or_else(|| format!("`dpi` must be {}-{}, not {d}", DPI_RANGE.start(), DPI_RANGE.end()))
            })
            .transpose()?;
        let size = resolution
            .map(|r| {
                let (w, h) = parse_size(r).ok_or_else(|| format!("`resolution` is <width>x<height> in pixels, not `{r}`"))?;
                if SIDE_RANGE.contains(&w) && SIDE_RANGE.contains(&h) {
                    Ok((w, h))
                } else {
                    Err(format!("each side of `resolution` must be {}-{} pixels, not {w}x{h}", SIDE_RANGE.start(), SIDE_RANGE.end()))
                }
            })
            .transpose()?;
        Ok(Display { dpi, size, reset })
    }

    /// The commands that make the change, in order (none for a read).
    pub fn commands(&self) -> Vec<Argv> {
        let mut out = Vec::new();
        if self.reset {
            out.push(argv(&["wm", "density", "reset"]));
            out.push(argv(&["wm", "size", "reset"]));
        }
        if let Some(dpi) = self.dpi {
            out.push(vec!["wm".into(), "density".into(), dpi.to_string()]);
        }
        if let Some((w, h)) = self.size {
            out.push(vec!["wm".into(), "size".into(), format!("{w}x{h}")]);
        }
        out
    }
}

/// The commands that read the density and size back.
pub fn display_get() -> [Argv; 2] {
    [argv(&["wm", "density"]), argv(&["wm", "size"])]
}

/// What `wm density` and `wm size` print: the panel's own values and the overrides in force.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct DisplayState {
    /// The density in force: the override, else the physical one.
    pub dpi: Option<u32>,
    pub physical_dpi: Option<u32>,
    pub override_dpi: Option<u32>,
    /// The size in force, `<width>x<height>`: the override, else the physical one.
    pub resolution: Option<String>,
    pub physical_resolution: Option<String>,
    pub override_resolution: Option<String>,
}

fn field<'a>(out: &'a str, label: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(label)).map(str::trim)
}

/// `wm density`'s and `wm size`'s answers ("Physical density: 420", "Override density: 300",
/// "Physical size: 1080x2400", "Override size: 720x1600").
pub fn parse_display(density: &str, size: &str) -> DisplayState {
    let dpi = |label| field(density, label).and_then(|v| v.parse().ok());
    let res = |label| field(size, label).and_then(parse_size).map(|(w, h)| format!("{w}x{h}"));
    let (physical_dpi, override_dpi) = (dpi("Physical density:"), dpi("Override density:"));
    let (physical_resolution, override_resolution) = (res("Physical size:"), res("Override size:"));
    DisplayState {
        dpi: override_dpi.or(physical_dpi),
        physical_dpi,
        override_dpi,
        resolution: override_resolution.clone().or_else(|| physical_resolution.clone()),
        physical_resolution,
        override_resolution,
    }
}

impl DisplayState {
    /// Why the state isn't what `want` set, if it isn't.
    pub fn mismatch(&self, want: &Display) -> Option<String> {
        if want.reset && (self.override_dpi.is_some() || self.override_resolution.is_some()) {
            return Some(format!(
                "an override is still in force after the reset (density {:?}, size {:?})",
                self.override_dpi, self.override_resolution
            ));
        }
        if let Some(d) = want.dpi.filter(|d| self.dpi != Some(*d)) {
            return Some(format!("the density reads {:?} after setting {d}", self.dpi));
        }
        if let Some((w, h)) = want.size {
            let set = format!("{w}x{h}");
            if self.resolution.as_deref() != Some(set.as_str()) {
                return Some(format!("the size reads {:?} after setting {set}", self.resolution));
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// privacy

const P: &str = "android.permission.";

/// The iOS service names that have an Android equivalent, as `privacy` accepts them.
pub const SERVICES: &[&str] =
    &["all", "camera", "microphone", "location", "location-always", "contacts", "calendar", "photos", "notifications"];

/// The first API level with runtime permissions (Android 6.0): an app that targets an older one
/// has them all from install, and only its app-ops can take one away.
pub const RUNTIME_PERMISSIONS_API: u32 = 23;
/// The API level that split background location off (Android 10).
pub const BACKGROUND_LOCATION_API: u32 = 29;
/// The API level that split photos and videos off storage and made notifications a permission
/// (Android 13).
pub const MEDIA_API: u32 = 33;
/// The API level that added limited photo access (Android 14).
pub const SELECTED_PHOTOS_API: u32 = 34;

/// One service's Android permissions on a device at `api`, in grant order (background location
/// after foreground). `all` is every service's.
pub fn service_permissions(service: &str, api: u32) -> Result<Vec<String>, String> {
    let names: Vec<&str> = match service {
        "camera" => vec!["CAMERA"],
        "microphone" => vec!["RECORD_AUDIO"],
        "location" => vec!["ACCESS_FINE_LOCATION", "ACCESS_COARSE_LOCATION"],
        "location-always" if api >= BACKGROUND_LOCATION_API => {
            vec!["ACCESS_FINE_LOCATION", "ACCESS_COARSE_LOCATION", "ACCESS_BACKGROUND_LOCATION"]
        }
        "location-always" => vec!["ACCESS_FINE_LOCATION", "ACCESS_COARSE_LOCATION"],
        "contacts" => vec!["READ_CONTACTS", "WRITE_CONTACTS"],
        "calendar" => vec!["READ_CALENDAR", "WRITE_CALENDAR"],
        "photos" if api >= SELECTED_PHOTOS_API => vec!["READ_MEDIA_IMAGES", "READ_MEDIA_VIDEO", "READ_MEDIA_VISUAL_USER_SELECTED"],
        "photos" if api >= MEDIA_API => vec!["READ_MEDIA_IMAGES", "READ_MEDIA_VIDEO"],
        "photos" => vec!["READ_EXTERNAL_STORAGE"],
        "notifications" if api >= MEDIA_API => vec!["POST_NOTIFICATIONS"],
        "notifications" => {
            return Err(format!(
                "notifications became a permission in API {MEDIA_API} (Android 13); on API {api} an app may post them unless the user \
                 turns them off in Settings"
            ));
        }
        "all" => {
            let mut all = Vec::new();
            for s in SERVICES.iter().filter(|s| **s != "all") {
                for p in service_permissions(s, api).unwrap_or_default() {
                    if !all.contains(&p) {
                        all.push(p);
                    }
                }
            }
            // Background location after every foreground permission.
            all.sort_by_key(|p| p.ends_with("BACKGROUND_LOCATION"));
            return Ok(all);
        }
        other if crate::device::privacy_service(other).is_some() => {
            return Err(format!(
                "`{other}` has no Android equivalent; on Android `privacy` takes {} or a permission's full name \
                 (android.permission.CAMERA)",
                SERVICES.join(", ")
            ));
        }
        other => return Err(format!("unknown privacy service `{other}` ({} or a permission's full name)", SERVICES.join(", "))),
    };
    Ok(names.into_iter().map(|n| format!("{P}{n}")).collect())
}

/// Whether `name` is written as a permission's full name (`android.permission.CAMERA`, or an
/// app's own `com.example.permission.X`).
pub fn is_permission_name(name: &str) -> bool {
    name.contains('.')
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// The app-op that goes with a permission, where one does (`appops set`'s name for it).
pub fn app_op(permission: &str) -> Option<&'static str> {
    Some(match permission.strip_prefix(P)? {
        "CAMERA" => "CAMERA",
        "RECORD_AUDIO" => "RECORD_AUDIO",
        "ACCESS_FINE_LOCATION" => "FINE_LOCATION",
        "ACCESS_COARSE_LOCATION" => "COARSE_LOCATION",
        "READ_CONTACTS" => "READ_CONTACTS",
        "WRITE_CONTACTS" => "WRITE_CONTACTS",
        "READ_CALENDAR" => "READ_CALENDAR",
        "WRITE_CALENDAR" => "WRITE_CALENDAR",
        "READ_EXTERNAL_STORAGE" => "READ_EXTERNAL_STORAGE",
        "READ_MEDIA_IMAGES" => "READ_MEDIA_IMAGES",
        "READ_MEDIA_VIDEO" => "READ_MEDIA_VIDEO",
        "POST_NOTIFICATIONS" => "POST_NOTIFICATION",
        _ => return None,
    })
}

/// What `dumpsys package <package>` says of an app's permissions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Package {
    pub target_sdk: Option<u32>,
    /// Every permission the app's manifest asks for.
    pub requested: Vec<String>,
    /// Each permission's `granted=` (install permissions and one user's runtime ones).
    pub granted: BTreeMap<String, bool>,
    /// That user's runtime permissions, in `dumpsys` order.
    pub runtime: Vec<String>,
    /// Each runtime permission's `flags=[ USER_SET|USER_FIXED ]`, where it has any.
    pub flags: BTreeMap<String, Vec<String>>,
}

impl Package {
    /// Whether the app targets an API before runtime permissions, so `pm grant|revoke` can't
    /// change what it holds and its app-ops are what take a permission away.
    pub fn legacy(&self) -> bool {
        self.target_sdk.is_some_and(|t| t < RUNTIME_PERMISSIONS_API)
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The command that reads an app's permissions.
pub fn package_get(package: &str) -> Argv {
    argv(&["dumpsys", "package", package])
}

/// `dumpsys package <package>`'s answer for user 0, or why it names no such app.
pub fn parse_package(out: &str, package: &str) -> Result<Package, String> {
    parse_package_for(out, package, 0)
}

/// [`parse_package`] with the runtime permissions of `user`, those under its `User <n>:` line.
pub fn parse_package_for(out: &str, package: &str, user: u32) -> Result<Package, String> {
    if !out.contains(&format!("Package [{package}]")) {
        return Err(format!("no package `{package}` on the device"));
    }
    #[derive(PartialEq)]
    enum Section {
        None,
        Requested,
        Granted,
    }
    let mut pkg = Package::default();
    // The user whose lines these are; `None` before any `User <n>:` line.
    let mut at_user = None;
    let (mut section, mut depth, mut runtime_seen, mut in_runtime) = (Section::None, 0, false, false);
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if section != Section::None && indent(line) <= depth {
            section = Section::None;
            in_runtime = false;
        }
        if section == Section::None {
            if pkg.target_sdk.is_none() {
                pkg.target_sdk = t.split_whitespace().find_map(|w| w.strip_prefix("targetSdk=")).and_then(|v| v.parse().ok());
            }
            if let Some(n) = t.strip_prefix("User ").and_then(|r| r.split_once(':')).and_then(|(n, _)| n.parse::<u32>().ok()) {
                at_user = Some(n);
            }
            let next = match t {
                "requested permissions:" => Section::Requested,
                "install permissions:" => Section::Granted,
                "runtime permissions:" if !runtime_seen && at_user.is_none_or(|n| n == user) => {
                    runtime_seen = true;
                    in_runtime = true;
                    Section::Granted
                }
                _ => Section::None,
            };
            if next != Section::None {
                (section, depth) = (next, indent(line));
            }
            continue;
        }
        let name = t.split([':', ',', ' ']).next().unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        match section {
            Section::Requested => {
                if !pkg.requested.iter().any(|r| r == name) {
                    pkg.requested.push(name.to_owned());
                }
            }
            Section::Granted => {
                if let Some(g) = t.split_once("granted=").map(|(_, v)| v.starts_with("true")) {
                    pkg.granted.entry(name.to_owned()).or_insert(g);
                }
                if in_runtime && !pkg.runtime.iter().any(|r| r == name) {
                    pkg.runtime.push(name.to_owned());
                    let flags: Vec<String> = t
                        .split_once("flags=[")
                        .and_then(|(_, v)| v.split_once(']'))
                        .map(|(v, _)| v.split('|').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect())
                        .unwrap_or_default();
                    if !flags.is_empty() {
                        pkg.flags.insert(name.to_owned(), flags);
                    }
                }
            }
            Section::None => {}
        }
    }
    Ok(pkg)
}

/// A runtime permission's state from its `granted=` and flags: not granted with a user or policy
/// decision on it (`USER_SET`, `USER_FIXED`, `POLICY_FIXED`, `SYSTEM_FIXED`) is denied, with none
/// not determined (the app's next request prompts).
pub fn permission_state(granted: Option<bool>, flags: &[String]) -> PrivacyState {
    const DECIDED: [&str; 4] = ["USER_SET", "USER_FIXED", "POLICY_FIXED", "SYSTEM_FIXED"];
    match granted {
        Some(true) => PrivacyState::Granted,
        _ if flags.iter().any(|f| DECIDED.contains(&f.as_str())) => PrivacyState::Denied,
        _ => PrivacyState::NotDetermined,
    }
}

/// The command that reads one app-op of an app.
pub fn app_op_get(package: &str, op: &str) -> Argv {
    argv(&["appops", "get", package, op])
}

/// `appops get <package> <op>`'s answer as the mode in force: the uid's mode ("Uid mode: CAMERA:
/// ignore") where one is set, as it overrides the package's ("CAMERA: allow; time=…"), else the
/// package's; `default` when the app has no entry ("No operations.").
pub fn parse_app_op(out: &str, op: &str) -> Option<String> {
    let mode_of = |rest: &str| rest.split([';', ' ']).find(|w| !w.is_empty()).map(str::to_owned);
    let prefix = format!("{op}:");
    let mut package_mode = None;
    for line in out.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Uid mode:").map(str::trim).and_then(|r| r.strip_prefix(&prefix)) {
            return mode_of(rest);
        }
        if package_mode.is_none() {
            package_mode = line.strip_prefix(&prefix).and_then(mode_of);
        }
    }
    package_mode.or_else(|| out.contains("No operations.").then(|| "default".to_owned()))
}

/// One `privacy` call's change: the commands, and what each permission or app-op should read after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Privacy {
    pub commands: Vec<Argv>,
    /// The permissions changed, each with the `granted` it should read after.
    pub permissions: Vec<String>,
    /// The app-ops changed, each with the mode it should read after.
    pub app_ops: Vec<(String, String)>,
}

/// The change `action` makes to `wanted` for `package`: the ones it requests, through `pm`
/// (`deny` and `reset` also set or clear the `user-set user-fixed` flags); for an app that
/// targets an API before runtime permissions, their app-ops instead. A read changes nothing.
pub fn privacy(package: &str, action: PrivacyAction, wanted: &[String], pkg: &Package, label: &str) -> Result<Privacy, String> {
    if action == PrivacyAction::Read {
        return Ok(Privacy { commands: Vec::new(), permissions: Vec::new(), app_ops: Vec::new() });
    }
    let grant = action == PrivacyAction::Grant;
    let mut asked: Vec<String> = wanted.iter().filter(|w| pkg.requested.contains(w)).cloned().collect();
    if asked.is_empty() {
        return Err(format!("`{package}` doesn't request {label} ({}), so there is nothing to grant or revoke", wanted.join(", ")));
    }
    if !grant {
        // Background location goes before the foreground permissions it depends on.
        asked.reverse();
    }
    if pkg.legacy() {
        let mode = match action {
            PrivacyAction::Grant => "allow",
            PrivacyAction::Reset => "default",
            _ => "ignore",
        };
        let mut ops: Vec<(String, String)> = Vec::new();
        for op in asked.iter().filter_map(|p| app_op(p)) {
            if !ops.iter().any(|(o, _)| o == op) {
                ops.push((op.to_owned(), mode.to_owned()));
            }
        }
        if ops.is_empty() {
            return Err(format!(
                "`{package}` targets API {} (before runtime permissions), so only app-ops can change what it holds, and {} has none",
                pkg.target_sdk.unwrap_or_default(),
                asked.join(", ")
            ));
        }
        let commands = ops.iter().map(|(op, mode)| argv(&["appops", "set", package, op, mode])).collect();
        return Ok(Privacy { commands, permissions: Vec::new(), app_ops: ops });
    }
    let verb = if grant { "grant" } else { "revoke" };
    let flags = match action {
        PrivacyAction::Deny => Some("set-permission-flags"),
        PrivacyAction::Reset => Some("clear-permission-flags"),
        _ => None,
    };
    let mut commands = Vec::new();
    for p in &asked {
        commands.push(argv(&["pm", verb, package, p]));
        if let Some(f) = flags {
            commands.push(argv(&["pm", f, package, p, "user-set", "user-fixed"]));
        }
    }
    Ok(Privacy { commands, permissions: asked, app_ops: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(a: &Argv) -> String {
        a.join(" ")
    }

    #[test]
    fn appearance_maps_to_uimode_and_reads_back() {
        assert_eq!(words(&Night::parse("dark").expect("dark").set()), "cmd uimode night yes");
        assert_eq!(words(&Night::parse("light").expect("light").set()), "cmd uimode night no");
        assert_eq!(words(&Night::parse("auto").expect("auto").set()), "cmd uimode night auto");
        assert_eq!(Night::parse("sepia"), Err("unknown mode `sepia` (light, dark or auto)".into()));
        assert_eq!(words(&night_get()), "cmd uimode night");
        assert_eq!(parse_night("Night mode: yes\n").as_deref(), Some("dark"));
        assert_eq!(parse_night("Night mode: no").as_deref(), Some("light"));
        assert_eq!(parse_night("Night mode: auto").as_deref(), Some("auto"));
        assert_eq!(parse_night("Night mode: custom").as_deref(), Some("custom"));
        assert_eq!(parse_night("cmd: Can't find service: uimode"), None);
        for n in [Night::Light, Night::Dark, Night::Auto] {
            assert_eq!(Night::parse(n.name()), Ok(n));
            assert_eq!(parse_night(&format!("Night mode: {}", n.word())).as_deref(), Some(n.name()));
        }
    }

    #[test]
    fn commands_name_a_user_that_isnt_the_first() {
        let on = |line: &str, user| words(&for_user(argv(&line.split(' ').collect::<Vec<_>>()), user));
        assert_eq!(on("settings put system font_scale 1", 10), "settings --user 10 put system font_scale 1");
        assert_eq!(on("pm grant a.b android.permission.CAMERA", 10), "pm grant --user 10 a.b android.permission.CAMERA");
        assert_eq!(on("appops get a.b CAMERA", 10), "appops get --user 10 a.b CAMERA");
        assert_eq!(on("pm grant a.b android.permission.CAMERA", 0), "pm grant a.b android.permission.CAMERA");
    }

    #[test]
    fn runtime_permissions_are_the_users_asked_for() {
        let two = "Packages:\n  Package [a.b] (1):\n    versionCode=1 targetSdk=34\n    requested permissions:\n      p.CAMERA\n    \
                   User 0: ceDataInode=1 installed=true\n      runtime permissions:\n        p.CAMERA: granted=true\n    \
                   User 10: ceDataInode=2 installed=true\n      runtime permissions:\n        p.CAMERA: granted=false, flags=[ USER_SET ]\n";
        let granted = |user| parse_package_for(two, "a.b", user).expect("package").granted.get("p.CAMERA").copied();
        assert_eq!((granted(0), granted(10), granted(11)), (Some(true), Some(false), None));
        assert_eq!(parse_package_for(two, "a.b", 10).expect("package").flags["p.CAMERA"], ["USER_SET"]);
    }

    #[test]
    fn content_sizes_map_to_rising_font_scales_with_large_at_one() {
        assert_eq!(FONT_SCALES.len(), CONTENT_SIZES.len());
        assert!(FONT_SCALES.windows(2).all(|w| w[0] <= w[1]), "scales never fall as sizes grow");
        assert_eq!(FontSize::parse("large").map(FontSize::scale), Ok(1.0));
        assert_eq!(FontSize::parse("3"), Ok(FontSize::Category(3)));
        assert_eq!(words(&FontSize::parse("extra-extra-large").expect("xxl").set()), "settings put system font_scale 1.3");
        assert_eq!(words(&FontSize::parse("0").expect("xs").set()), "settings put system font_scale 0.8");
        assert_eq!(words(&FontSize::parse("large").expect("l").set()), "settings put system font_scale 1");
        assert_eq!(words(&FontSize::parse("reset").expect("reset").set()), "settings delete system font_scale");
        assert!(FontSize::parse("12").expect_err("12").starts_with("unknown size `12` (extra-small, "));
        assert!(FontSize::parse("huge").is_err());
        assert_eq!(parse_font_scale("1.3\n"), Ok(Some(1.3)));
        assert_eq!(parse_font_scale("null"), Ok(None));
        assert!(parse_font_scale("big").is_err());
        assert_eq!(size_of_scale(1.15), Some("extra-large"));
        assert_eq!(size_of_scale(2.0), Some("accessibility-large"), "the smallest size that shares a scale");
        assert_eq!(size_of_scale(1.1), None);
        // Each size's scale, written and read back, is that size (or the smallest that shares it).
        for (i, name) in CONTENT_SIZES.iter().enumerate() {
            let set = FontSize::Category(i).set();
            let back = parse_font_scale(set.last().expect("scale")).expect("parses").expect("a scale");
            let named = size_of_scale(back).expect("a size");
            assert!(named == *name || FONT_SCALES[i] == 2.0, "{name} reads back as {named}");
        }
    }

    #[test]
    fn display_requests_are_checked_and_become_wm_commands() {
        let d = Display::new(Some(320), Some("720x1600"), false).expect("both");
        assert_eq!(d.commands().iter().map(words).collect::<Vec<_>>(), ["wm density 320", "wm size 720x1600"]);
        let r = Display::new(None, None, true).expect("reset");
        assert_eq!(r.commands().iter().map(words).collect::<Vec<_>>(), ["wm density reset", "wm size reset"]);
        assert!(Display::new(None, None, false).expect("read").commands().is_empty());
        assert!(Display::new(Some(320), None, true).expect_err("reset and dpi").contains("reset takes no"));
        assert_eq!(Display::new(Some(20), None, false), Err("`dpi` must be 72-1000, not 20".into()));
        assert_eq!(Display::new(Some(u64::MAX), None, false), Err(format!("`dpi` must be 72-1000, not {}", u64::MAX)));
        assert!(Display::new(None, Some("720by1600"), false).expect_err("format").contains("<width>x<height>"));
        assert!(Display::new(None, Some("50x1600"), false).expect_err("small").contains("100-8192"));
    }

    #[test]
    fn wm_output_reads_as_physical_override_and_in_force() {
        let s = parse_display("Physical density: 420\nOverride density: 320\n", "Physical size: 1080x2400\nOverride size: 720x1600\n");
        assert_eq!(
            s,
            DisplayState {
                dpi: Some(320),
                physical_dpi: Some(420),
                override_dpi: Some(320),
                resolution: Some("720x1600".into()),
                physical_resolution: Some("1080x2400".into()),
                override_resolution: Some("720x1600".into()),
            }
        );
        let d = Display::new(Some(320), Some("720x1600"), false).expect("both");
        assert_eq!(s.mismatch(&d), None);
        assert!(s.mismatch(&Display::new(None, None, true).expect("reset")).expect("override left").contains("still in force"));
        assert!(s.mismatch(&Display::new(Some(300), None, false).expect("300")).expect("wrong").contains("reads Some(320)"));
        let plain = parse_display("Physical density: 420", "Physical size: 1080x2400");
        assert_eq!((plain.dpi, plain.override_dpi, plain.resolution.as_deref()), (Some(420), None, Some("1080x2400")));
        assert_eq!(plain.mismatch(&Display::new(None, None, true).expect("reset")), None);
        assert_eq!(parse_display("", ""), DisplayState::default());
    }

    #[test]
    fn privacy_services_map_to_permissions_by_api() {
        let at = |s: &str, api| service_permissions(s, api).expect(s);
        assert_eq!(at("camera", 30), ["android.permission.CAMERA"]);
        assert_eq!(at("microphone", 30), ["android.permission.RECORD_AUDIO"]);
        assert_eq!(at("location", 34), ["android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION"]);
        assert_eq!(at("location-always", 29).last().map(String::as_str), Some("android.permission.ACCESS_BACKGROUND_LOCATION"));
        assert_eq!(at("location-always", 28), at("location", 28), "no background permission before API 29");
        assert_eq!(at("contacts", 30), ["android.permission.READ_CONTACTS", "android.permission.WRITE_CONTACTS"]);
        assert_eq!(at("calendar", 30), ["android.permission.READ_CALENDAR", "android.permission.WRITE_CALENDAR"]);
        assert_eq!(at("photos", 32), ["android.permission.READ_EXTERNAL_STORAGE"]);
        assert_eq!(at("photos", 33), ["android.permission.READ_MEDIA_IMAGES", "android.permission.READ_MEDIA_VIDEO"]);
        assert_eq!(at("photos", 34).len(), 3);
        assert_eq!(at("notifications", 33), ["android.permission.POST_NOTIFICATIONS"]);
        assert!(service_permissions("notifications", 32).expect_err("before 33").contains("API 33"));
        let all = at("all", 34);
        assert!(all.contains(&"android.permission.POST_NOTIFICATIONS".to_owned()) && all.len() == 13, "{all:?}");
        assert_eq!(all.last().map(String::as_str), Some("android.permission.ACCESS_BACKGROUND_LOCATION"));
        assert!(!at("all", 30).contains(&"android.permission.POST_NOTIFICATIONS".to_owned()));
        assert!(service_permissions("motion", 34).expect_err("iOS only").contains("`motion` has no Android equivalent"));
        assert!(service_permissions("nope", 34).expect_err("unknown").starts_with("unknown privacy service `nope`"));
        // Every service but `all` names permissions that have an app-op, but background location.
        for s in SERVICES {
            for p in service_permissions(s, 34).expect(s) {
                assert!(app_op(&p).is_some() || p.ends_with("BACKGROUND_LOCATION") || p.ends_with("USER_SELECTED"), "{p}");
            }
        }
        assert!(is_permission_name("android.permission.CAMERA") && is_permission_name("com.example.permission.X"));
        assert!(!is_permission_name("camera") && !is_permission_name("a.b;rm") && !is_permission_name(".x"));
    }

    const DUMPSYS: &str = "Packages:
  Package [com.example.app] (1a2b3c):
    userId=10123
    versionCode=1 minSdk=24 targetSdk=34
    requested permissions:
      android.permission.INTERNET
      android.permission.CAMERA
      android.permission.ACCESS_FINE_LOCATION
      android.permission.ACCESS_COARSE_LOCATION
      android.permission.READ_MEDIA_IMAGES: restricted=true
    install permissions:
      android.permission.INTERNET: granted=true
    User 0: ceDataInode=1 installed=true hidden=false
      gids=[3003]
      runtime permissions:
        android.permission.CAMERA: granted=false, flags=[ USER_SENSITIVE_WHEN_GRANTED|USER_SENSITIVE_WHEN_DENIED]
        android.permission.ACCESS_FINE_LOCATION: granted=true, flags=[ USER_SET ]
        android.permission.ACCESS_COARSE_LOCATION: granted=true
    User 10: ceDataInode=0 installed=true
      runtime permissions:
        android.permission.CAMERA: granted=true
";

    #[test]
    fn dumpsys_package_reads_requested_and_granted_for_user_zero() {
        let pkg = parse_package(DUMPSYS, "com.example.app").expect("package");
        assert_eq!(pkg.target_sdk, Some(34));
        assert!(!pkg.legacy());
        assert_eq!(pkg.requested.len(), 5);
        assert!(pkg.requested.contains(&"android.permission.READ_MEDIA_IMAGES".to_owned()));
        assert_eq!(pkg.granted.get("android.permission.CAMERA"), Some(&false), "user 0's, not user 10's");
        assert_eq!(pkg.granted.get("android.permission.ACCESS_FINE_LOCATION"), Some(&true));
        assert_eq!(pkg.granted.get("android.permission.INTERNET"), Some(&true));
        assert_eq!(parse_package("Unable to find package: x\n", "x"), Err("no package `x` on the device".into()));
    }

    #[test]
    fn dumpsys_package_reads_runtime_flags_and_states() {
        let pkg = parse_package(DUMPSYS, "com.example.app").expect("package");
        assert_eq!(
            pkg.flags.get("android.permission.CAMERA").map(Vec::as_slice),
            Some(&["USER_SENSITIVE_WHEN_GRANTED".to_owned(), "USER_SENSITIVE_WHEN_DENIED".to_owned()][..])
        );
        assert_eq!(pkg.flags.get("android.permission.ACCESS_FINE_LOCATION").map(Vec::as_slice), Some(&["USER_SET".to_owned()][..]));
        assert_eq!(pkg.flags.get("android.permission.ACCESS_COARSE_LOCATION"), None, "no flags= field");
        assert_eq!(pkg.flags.get("android.permission.INTERNET"), None, "install permissions carry no user flags");
        assert_eq!(
            pkg.runtime,
            ["android.permission.CAMERA", "android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION"],
            "user 0's runtime permissions, in order"
        );
        let f = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(permission_state(Some(true), &f(&["USER_FIXED"])), PrivacyState::Granted);
        assert_eq!(permission_state(Some(false), &f(&["USER_SET", "USER_FIXED"])), PrivacyState::Denied);
        assert_eq!(permission_state(Some(false), &f(&["USER_SET"])), PrivacyState::Denied, "denied once");
        assert_eq!(permission_state(Some(false), &f(&["POLICY_FIXED"])), PrivacyState::Denied);
        assert_eq!(permission_state(Some(false), &f(&["USER_SENSITIVE_WHEN_GRANTED"])), PrivacyState::NotDetermined);
        assert_eq!(permission_state(None, &[]), PrivacyState::NotDetermined);
    }

    #[test]
    fn deny_and_reset_set_and_clear_the_user_flags() {
        let pkg = parse_package(DUMPSYS, "com.example.app").expect("package");
        let cam = service_permissions("camera", 34).expect("cam");
        let deny = privacy("com.example.app", PrivacyAction::Deny, &cam, &pkg, "camera").expect("deny");
        assert_eq!(
            deny.commands.iter().map(words).collect::<Vec<_>>(),
            [
                "pm revoke com.example.app android.permission.CAMERA",
                "pm set-permission-flags com.example.app android.permission.CAMERA user-set user-fixed"
            ]
        );
        let reset = privacy("com.example.app", PrivacyAction::Reset, &cam, &pkg, "camera").expect("reset");
        assert_eq!(
            reset.commands.iter().map(words).collect::<Vec<_>>(),
            [
                "pm revoke com.example.app android.permission.CAMERA",
                "pm clear-permission-flags com.example.app android.permission.CAMERA user-set user-fixed"
            ]
        );
        assert_eq!(reset.permissions, ["android.permission.CAMERA"]);
        // A read changes nothing, and an app that requests none of them reads as empty.
        let read = privacy("com.example.app", PrivacyAction::Read, &cam, &pkg, "camera").expect("read");
        assert!(read.commands.is_empty() && read.permissions.is_empty());
        let mic = service_permissions("microphone", 34).expect("mic");
        assert!(privacy("com.example.app", PrivacyAction::Read, &mic, &pkg, "microphone").expect("empty").commands.is_empty());
        // A legacy app: deny is its app-op ignored, reset its app-op back to default.
        let old = Package { target_sdk: Some(22), ..pkg };
        let d = privacy("com.example.app", PrivacyAction::Deny, &cam, &old, "camera").expect("legacy deny");
        assert_eq!(d.commands.iter().map(words).collect::<Vec<_>>(), ["appops set com.example.app CAMERA ignore"]);
        let r = privacy("com.example.app", PrivacyAction::Reset, &cam, &old, "camera").expect("legacy reset");
        assert_eq!(r.commands.iter().map(words).collect::<Vec<_>>(), ["appops set com.example.app CAMERA default"]);
    }

    #[test]
    fn appops_output_reads_the_mode_in_force() {
        assert_eq!(parse_app_op("Uid mode: CAMERA: ignore\nCAMERA: allow; time=+1m ago\n", "CAMERA").as_deref(), Some("ignore"));
        assert_eq!(parse_app_op("CAMERA: allow; time=+1m ago; duration=+2s\n", "CAMERA").as_deref(), Some("allow"));
        assert_eq!(parse_app_op("FINE_LOCATION: foreground\n", "FINE_LOCATION").as_deref(), Some("foreground"));
        assert_eq!(parse_app_op("No operations.\n", "CAMERA").as_deref(), Some("default"));
        assert_eq!(parse_app_op("Error: Unknown operation string: NOPE\n", "NOPE"), None);
        assert_eq!(words(&app_op_get("a.b", "CAMERA")), "appops get a.b CAMERA");
    }

    #[test]
    fn a_privacy_change_uses_pm_or_for_a_legacy_app_its_app_ops() {
        let pkg = parse_package(DUMPSYS, "com.example.app").expect("package");
        let loc = service_permissions("location-always", 34).expect("loc");
        let grant = privacy("com.example.app", PrivacyAction::Grant, &loc, &pkg, "location-always").expect("grant");
        assert_eq!(
            grant.commands.iter().map(words).collect::<Vec<_>>(),
            [
                "pm grant com.example.app android.permission.ACCESS_FINE_LOCATION",
                "pm grant com.example.app android.permission.ACCESS_COARSE_LOCATION"
            ],
            "only what the app requests"
        );
        let revoke = privacy("com.example.app", PrivacyAction::Revoke, &loc, &pkg, "location-always").expect("revoke");
        assert_eq!(revoke.permissions.first().map(String::as_str), Some("android.permission.ACCESS_COARSE_LOCATION"), "reverse order");
        let mic = service_permissions("microphone", 34).expect("mic");
        let e = privacy("com.example.app", PrivacyAction::Grant, &mic, &pkg, "microphone").expect_err("not requested");
        assert!(e.contains("doesn't request microphone (android.permission.RECORD_AUDIO)"), "{e}");

        let old = Package { target_sdk: Some(22), ..pkg.clone() };
        assert!(old.legacy());
        let r = privacy("com.example.app", PrivacyAction::Revoke, &service_permissions("camera", 34).expect("cam"), &old, "camera")
            .expect("legacy");
        assert_eq!(r.commands.iter().map(words).collect::<Vec<_>>(), ["appops set com.example.app CAMERA ignore"]);
        assert_eq!(r.app_ops, [("CAMERA".to_owned(), "ignore".to_owned())]);
        assert!(r.permissions.is_empty());
        let custom = Package { requested: vec!["com.x.permission.Y".into()], ..old };
        let e = privacy("a", PrivacyAction::Grant, &["com.x.permission.Y".into()], &custom, "com.x.permission.Y").expect_err("no op");
        assert!(e.contains("only app-ops"), "{e}");
    }
}
