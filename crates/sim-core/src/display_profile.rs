//! Android's display profile (#2484): the display-cutout and navigation-bar overlays
//! (`cmd overlay`), an OEM persona's display facets as data, force dark (`debug.hwui.force_dark`)
//! and the rotation lock (`accelerometer_rotation`, `user_rotation`). The commands, the reading of
//! `cmd overlay list` and the settings, and the persona table are pure; running them is
//! `sim-api`'s `android_display_profile`.

use crate::android_settings::Argv;

/// The first API level with `cmd overlay enable-exclusive --category` and force dark.
pub const API_OVERLAYS: u32 = 29;
/// The property force dark is.
pub const FORCE_DARK_PROP: &str = "debug.hwui.force_dark";

/// A group of overlays of which one is in force at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Cutout,
    Nav,
}

const CUTOUT_PREFIX: &str = "com.android.internal.display.cutout.emulation.";
const NAV_PREFIX: &str = "com.android.internal.systemui.navbar.";

/// Cutout values: `none` is no overlay, the rest are AOSP's emulation overlays.
pub const CUTOUTS: [&str; 6] = ["none", "corner", "double", "hole", "tall", "waterfall"];
/// Navigation values: `default` is no overlay (the image's own mode), `gesture` is `gestural`.
pub const NAV_MODES: [&str; 4] = ["default", "gesture", "threebutton", "twobutton"];

impl Group {
    pub fn name(self) -> &'static str {
        match self {
            Group::Cutout => "cutout",
            Group::Nav => "nav_mode",
        }
    }

    pub fn values(self) -> &'static [&'static str] {
        match self {
            Group::Cutout => &CUTOUTS,
            Group::Nav => &NAV_MODES,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Group::Cutout => CUTOUT_PREFIX,
            Group::Nav => NAV_PREFIX,
        }
    }

    /// The overlay package `value` enables; `None` for the value that is no overlay.
    pub fn package(self, value: &str) -> Option<String> {
        match (self, value) {
            (_, "none" | "default") => None,
            (Group::Nav, "gesture") => Some(format!("{NAV_PREFIX}gestural")),
            _ => Some(format!("{}{value}", self.prefix())),
        }
    }

    /// `value` checked against the group's names.
    pub fn check(self, value: &str) -> Result<(), String> {
        if self.values().contains(&value) {
            Ok(())
        } else {
            Err(format!("`{}` must be one of {}, not `{value}`", self.name(), self.values().join(", ")))
        }
    }
}

/// One line of `cmd overlay list android`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overlay {
    pub name: String,
    pub enabled: bool,
}

/// The overlays `cmd overlay list` shows as `[x]` (enabled) or `[ ]` (disabled); `---` rows
/// (can't be enabled) and the package headings are not listed.
pub fn parse_overlays(out: &str) -> Vec<Overlay> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            let (enabled, rest) = l.strip_prefix("[x]").map(|r| (true, r)).or_else(|| l.strip_prefix("[ ]").map(|r| (false, r)))?;
            Some(Overlay { name: rest.split_whitespace().next()?.to_owned(), enabled })
        })
        .collect()
}

fn enabled_in(group: Group, overlays: &[Overlay]) -> Vec<&str> {
    overlays.iter().filter(|o| o.enabled && o.name.starts_with(group.prefix())).map(|o| o.name.as_str()).collect()
}

/// The group's value in force: its value name, `other` for an overlay this doesn't name, and the
/// no-overlay value when none is enabled.
pub fn current(group: Group, overlays: &[Overlay]) -> String {
    let on = enabled_in(group, overlays);
    let [only] = on.as_slice() else {
        return if on.is_empty() { group.values()[0].to_owned() } else { "other".to_owned() };
    };
    let name = &only[group.prefix().len()..];
    // Gestural overlays come in back-sensitivity variants (`gestural_wide_back`).
    let name = if group == Group::Nav && (name == "gestural" || name.starts_with("gestural_")) { "gesture" } else { name };
    if group.values().contains(&name) { name.to_owned() } else { "other".to_owned() }
}

/// The installed overlay that gives `value`: its package, or for gesture navigation the first
/// gestural variant when the plain one isn't shipped. `None` for the no-overlay value and for a
/// value the image lacks.
fn installed(group: Group, overlays: &[Overlay], value: &str) -> Option<String> {
    let pkg = group.package(value)?;
    let has = |name: &str| overlays.iter().any(|o| o.name == name);
    if has(&pkg) {
        return Some(pkg);
    }
    let variant = format!("{pkg}_");
    (group == Group::Nav && value == "gesture")
        .then(|| overlays.iter().find(|o| o.name.starts_with(&variant)))
        .flatten()
        .map(|o| o.name.clone())
}

/// The values the image can select: the no-overlay one and each value with an installed overlay.
pub fn available(group: Group, overlays: &[Overlay]) -> Vec<&'static str> {
    group.values().iter().copied().filter(|v| group.package(v).is_none() || installed(group, overlays, v).is_some()).collect()
}

fn words(w: &[&str]) -> Argv {
    w.iter().map(|s| (*s).to_owned()).collect()
}

/// The overlay packages enabled in `group`, sorted: what simee records before its first change
/// to the group, so `default` can put them back.
pub fn enabled(group: Group, overlays: &[Overlay]) -> Vec<String> {
    let mut on: Vec<String> = enabled_in(group, overlays).into_iter().map(str::to_owned).collect();
    on.sort();
    on
}

/// Whether `value` is in force. `default` with a `baseline` (the packages enabled before simee's
/// first change) means exactly those; without one, no overlay of the group.
pub fn in_force(group: Group, overlays: &[Overlay], value: &str, baseline: Option<&[String]>) -> bool {
    match (value, baseline) {
        ("default", Some(b)) => {
            let mut b = b.to_vec();
            b.sort();
            enabled(group, overlays) == b
        }
        _ => current(group, overlays) == value,
    }
}

/// The commands that leave exactly `value` of `group` enabled; none when it already is. `default`
/// puts back `baseline`, the packages enabled before simee's first change to the group (without
/// one, it disables every overlay of the group: the framework's own base, which is not always the
/// mode the image booted with). An error when the image has no such overlay (`available` lists
/// what it has).
pub fn overlay_commands(group: Group, overlays: &[Overlay], value: &str, baseline: Option<&[String]>) -> Result<Vec<Argv>, String> {
    group.check(value)?;
    // Already in force (a gestural variant is gesture navigation): nothing to run.
    if in_force(group, overlays, value, baseline) {
        return Ok(Vec::new());
    }
    let targets: Vec<String> = match (value, baseline) {
        ("default", Some(b)) => b.to_vec(),
        _ => installed(group, overlays, value).into_iter().collect(),
    };
    if targets.is_empty()
        && let Some(pkg) = group.package(value)
    {
        return Err(format!("this system image has no `{pkg}` overlay (it has: {})", available(group, overlays).join(", ")));
    }
    let mut cmds = Vec::new();
    if let Some((first, rest)) = targets.split_first() {
        cmds.push(words(&["cmd", "overlay", "enable-exclusive", "--category", first]));
        cmds.extend(rest.iter().map(|pkg| words(&["cmd", "overlay", "enable", pkg])));
    }
    for pkg in enabled_in(group, overlays).into_iter().filter(|p| !targets.iter().any(|t| t == p)) {
        cmds.push(words(&["cmd", "overlay", "disable", pkg]));
    }
    Ok(cmds)
}

/// `setprop` for force dark; read back with `getprop`.
pub fn force_dark_command(on: bool) -> Argv {
    words(&["setprop", FORCE_DARK_PROP, if on { "true" } else { "false" }])
}

pub fn force_dark_read() -> Argv {
    words(&["getprop", FORCE_DARK_PROP])
}

/// Whether `getprop debug.hwui.force_dark` says on.
pub fn parse_force_dark(out: &str) -> bool {
    out.trim() == "true"
}

/// An OEM persona's display facets: what an app on that vendor's phones sees of the display that
/// an overlay can reproduce. Not the vendor's SystemUI, keyboard or background-kill policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Persona {
    pub id: &'static str,
    pub name: &'static str,
    pub cutout: Option<&'static str>,
    pub nav_mode: Option<&'static str>,
}

const fn persona(id: &'static str, name: &'static str, cutout: Option<&'static str>, nav_mode: Option<&'static str>) -> Persona {
    Persona { id, name, cutout, nav_mode }
}

/// The personas, with the display facets AutoMobile's catalog gives them (`OemPersonas.ts`): a
/// punch-hole cutout for the vendors that ship one, One UI's three-button bar. A persona with no
/// display facet changes nothing.
pub const PERSONAS: [Persona; 13] = [
    persona("pixel-baseline", "Pixel (stock Android)", None, None),
    persona("samsung-oneui", "Samsung One UI", Some("hole"), Some("threebutton")),
    persona("xiaomi-hyperos", "Xiaomi HyperOS", Some("hole"), None),
    persona("oneplus-oxygenos", "OnePlus OxygenOS", Some("hole"), None),
    persona("oppo-coloros", "Oppo ColorOS", Some("hole"), None),
    persona("motorola", "Motorola", None, None),
    persona("huawei-emui", "Huawei EMUI", None, None),
    persona("vivo-funtouch", "Vivo Funtouch OS", None, None),
    persona("realme-ui", "Realme UI", None, None),
    persona("meizu-flyme", "Meizu Flyme", None, None),
    persona("asus-zenui", "Asus ZenUI", None, None),
    persona("sony-xperia", "Sony Xperia", None, None),
    persona("tecno-hios", "Tecno HiOS", None, None),
];

/// The persona called `id`, or an error listing the ids.
pub fn find_persona(id: &str) -> Result<Persona, String> {
    PERSONAS
        .iter()
        .find(|p| p.id == id)
        .copied()
        .ok_or_else(|| format!("`oem` must be one of {}, not `{id}`", PERSONAS.map(|p| p.id).join(", ")))
}

/// The rotation lock: auto-rotate off (`accelerometer_rotation 0`) holds the display at
/// `user_rotation` (0 upright, 1 90°, 2 180°, 3 270°, clockwise).
pub fn rotation_commands(lock: Option<bool>, user_rotation: Option<u8>) -> Vec<Argv> {
    let mut cmds = Vec::new();
    // The turn first, so locking beside it lands on the asked side.
    if let Some(r) = user_rotation {
        cmds.push(words(&["settings", "put", "system", "user_rotation", &r.to_string()]));
    }
    if let Some(l) = lock {
        cmds.push(words(&["settings", "put", "system", "accelerometer_rotation", if l { "0" } else { "1" }]));
    }
    cmds
}

pub fn rotation_reads() -> [Argv; 2] {
    [words(&["settings", "get", "system", "accelerometer_rotation"]), words(&["settings", "get", "system", "user_rotation"])]
}

/// `(locked, user_rotation)` from the two settings' text; each `None` when unset (`null`) or unreadable.
pub fn parse_rotation(lock_out: &str, user_out: &str) -> (Option<bool>, Option<u8>) {
    let locked = match lock_out.trim() {
        "0" => Some(true),
        "1" => Some(false),
        _ => None,
    };
    (locked, user_out.trim().parse::<u8>().ok().filter(|r| *r < 4))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "android\n[ ] com.android.internal.display.cutout.emulation.corner\n[x] com.android.internal.display.cutout.emulation.hole\n\
        [ ] com.android.internal.display.cutout.emulation.tall\n[x] com.android.internal.systemui.navbar.gestural_wide_back\n\
        [ ] com.android.internal.systemui.navbar.threebutton\n--- com.android.internal.systemui.navbar.twobutton\n[x] com.example.other\n";

    fn argv(c: &Argv) -> String {
        c.join(" ")
    }

    #[test]
    fn the_overlay_list_reads_enabled_and_disabled_rows_only() {
        let o = parse_overlays(LIST);
        assert_eq!(o.len(), 6, "the heading and the `---` row are not overlays: {o:?}");
        assert!(o.iter().any(|o| o.name.ends_with("cutout.emulation.hole") && o.enabled));
        assert!(o.iter().any(|o| o.name.ends_with("emulation.tall") && !o.enabled));
    }

    #[test]
    fn the_value_in_force_is_named_and_variants_fold_in() {
        let o = parse_overlays(LIST);
        assert_eq!(current(Group::Cutout, &o), "hole");
        assert_eq!(current(Group::Nav, &o), "gesture", "gestural_wide_back is gesture navigation");
        assert_eq!(current(Group::Cutout, &[]), "none");
        assert_eq!(current(Group::Nav, &[]), "default");
        let two = parse_overlays(
            "[x] com.android.internal.display.cutout.emulation.hole\n[x] com.android.internal.display.cutout.emulation.tall\n",
        );
        assert_eq!(current(Group::Cutout, &two), "other");
    }

    #[test]
    fn only_installed_values_are_available() {
        let o = parse_overlays(LIST);
        assert_eq!(available(Group::Cutout, &o), ["none", "corner", "hole", "tall"]);
        assert_eq!(
            available(Group::Nav, &o),
            ["default", "gesture", "threebutton"],
            "the gestural variant counts; twobutton is `---`: not on this image"
        );
    }

    #[test]
    fn a_change_enables_exclusively_and_disables_the_rest() {
        let o = parse_overlays(LIST);
        let c = overlay_commands(Group::Cutout, &o, "tall", None).expect("tall");
        assert_eq!(
            c.iter().map(argv).collect::<Vec<_>>(),
            [
                "cmd overlay enable-exclusive --category com.android.internal.display.cutout.emulation.tall",
                "cmd overlay disable com.android.internal.display.cutout.emulation.hole"
            ]
        );
        let c = overlay_commands(Group::Cutout, &o, "none", None).expect("none");
        assert_eq!(c.iter().map(argv).collect::<Vec<_>>(), ["cmd overlay disable com.android.internal.display.cutout.emulation.hole"]);
        let c = overlay_commands(Group::Nav, &o, "threebutton", None).expect("threebutton");
        assert_eq!(c.len(), 2, "enable, then disable the gestural variant: {c:?}");
    }

    #[test]
    fn default_puts_back_the_recorded_baseline_or_clears_the_group() {
        // The image booted with three-button navigation; simee then turned gestures on.
        let o = parse_overlays("[ ] com.android.internal.systemui.navbar.threebutton\n[x] com.android.internal.systemui.navbar.gestural\n");
        let baseline = vec!["com.android.internal.systemui.navbar.threebutton".to_owned()];
        let c = overlay_commands(Group::Nav, &o, "default", Some(&baseline)).expect("restore");
        assert_eq!(
            c.iter().map(argv).collect::<Vec<_>>(),
            [
                "cmd overlay enable-exclusive --category com.android.internal.systemui.navbar.threebutton",
                "cmd overlay disable com.android.internal.systemui.navbar.gestural"
            ]
        );
        let c = overlay_commands(Group::Nav, &o, "default", None).expect("no record");
        assert_eq!(c.iter().map(argv).collect::<Vec<_>>(), ["cmd overlay disable com.android.internal.systemui.navbar.gestural"]);
        let back =
            parse_overlays("[x] com.android.internal.systemui.navbar.threebutton\n[ ] com.android.internal.systemui.navbar.gestural\n");
        assert_eq!(overlay_commands(Group::Nav, &back, "default", Some(&baseline)), Ok(Vec::new()));
        assert!(in_force(Group::Nav, &back, "default", Some(&baseline)) && !in_force(Group::Nav, &back, "default", None));
    }

    #[test]
    fn what_is_already_in_force_runs_nothing() {
        let o = parse_overlays(LIST);
        assert_eq!(overlay_commands(Group::Cutout, &o, "hole", None), Ok(Vec::new()));
        assert_eq!(overlay_commands(Group::Cutout, &parse_overlays("[ ] x\n"), "none", None), Ok(Vec::new()));
        assert_eq!(overlay_commands(Group::Nav, &o, "gesture", None), Ok(Vec::new()), "a gestural variant is gesture navigation");
    }

    #[test]
    fn a_value_the_image_lacks_or_nobody_names_is_an_error() {
        let o = parse_overlays(LIST);
        let e = overlay_commands(Group::Cutout, &o, "waterfall", None).expect_err("not installed");
        assert!(
            e.contains("has no `com.android.internal.display.cutout.emulation.waterfall` overlay")
                && e.contains("none, corner, hole, tall"),
            "{e}"
        );
        let e = overlay_commands(Group::Cutout, &o, "notch; reboot", None).expect_err("unnamed");
        assert!(e.starts_with("`cutout` must be one of none, corner"), "{e}");
    }

    #[test]
    fn personas_are_data_and_unknown_ones_list_the_ids() {
        assert_eq!(find_persona("samsung-oneui").map(|p| (p.cutout, p.nav_mode)), Ok((Some("hole"), Some("threebutton"))));
        assert_eq!(find_persona("pixel-baseline").map(|p| (p.cutout, p.nav_mode)), Ok((None, None)));
        assert!(find_persona("nokia").expect_err("unknown").contains("pixel-baseline, samsung-oneui"));
        for p in PERSONAS {
            assert!(p.cutout.is_none_or(|c| CUTOUTS.contains(&c)) && p.nav_mode.is_none_or(|n| NAV_MODES.contains(&n)), "{}", p.id);
        }
    }

    #[test]
    fn rotation_sets_the_side_then_the_lock_and_reads_both_back() {
        let c = rotation_commands(Some(true), Some(1));
        assert_eq!(
            c.iter().map(argv).collect::<Vec<_>>(),
            ["settings put system user_rotation 1", "settings put system accelerometer_rotation 0"]
        );
        assert_eq!(
            rotation_commands(Some(false), None).iter().map(argv).collect::<Vec<_>>(),
            ["settings put system accelerometer_rotation 1"]
        );
        assert!(rotation_commands(None, None).is_empty());
        assert_eq!(parse_rotation("0\n", "3\n"), (Some(true), Some(3)));
        assert_eq!(parse_rotation("1\n", "null\n"), (Some(false), None));
        assert_eq!(parse_rotation("null", "7"), (None, None));
    }

    #[test]
    fn force_dark_is_a_property() {
        assert_eq!(argv(&force_dark_command(true)), "setprop debug.hwui.force_dark true");
        assert!(parse_force_dark("true\n") && !parse_force_dark("\n"));
    }
}
