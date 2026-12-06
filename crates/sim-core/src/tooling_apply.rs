//! What `tooling_stage`, `tooling_apply` and `tooling_rollback` (#862) decide before they touch a
//! file, as pure functions: whether the disk has room for a download, whether the policy's answer
//! lets the call go on, and whether a running device uses the target. `sim-api` reads the host and
//! does the work; the rules are here, tested without one.

use crate::apple_setup::quote;
use crate::tooling_policy::Decision;

/// Headroom left on the volume after a stage, beyond the estimate.
pub const MARGIN: u64 = 512 << 20;

/// Bytes a stage needs free on the SDK's volume for an archive of `archive` bytes. An estimate, on
/// the safe side: the archive itself, the unpacked package (system images unpack to several times
/// their size, though most of it is holes that take nothing, so twice is generous), and
/// [`MARGIN`].
pub fn space_needed(archive: u64) -> u64 {
    archive.saturating_mul(3).saturating_add(MARGIN)
}

/// What a simulator runtime disk image is assumed to take when nothing better is known: the
/// largest one measured (iOS 26.5, 10.6 GB, docs/research/tooling-updates.md), rounded up.
pub const RUNTIME_ESTIMATE: u64 = 11_000_000_000;

/// Bytes a runtime stage (#867) needs free where its disk image lands: the image (`estimate`, the
/// largest installed runtime of that OS when known, else [`RUNTIME_ESTIMATE`]) and [`MARGIN`].
/// Nothing unpacks: `simctl runtime add --move` later moves (or clones) the image in.
pub fn runtime_space_needed(estimate: Option<u64>) -> u64 {
    estimate.unwrap_or(RUNTIME_ESTIMATE).saturating_add(MARGIN)
}

/// What switching a system image (#869) leaves to rebuild. A golden's id hashes the image's
/// revision and files, so a switched image never matches the golden built from the old one: the
/// next `create` on it boots once to build a new one. A farm does that in its maintenance window,
/// not on a job's first `create`.
///
/// Only a fresh, never-booted AVD builds a golden (`emu_avd::Env::ensure_golden`, called from
/// `emu -create-avd`; `simee create` writes the config only); booting an existing AVD on its
/// own userdata builds nothing. So the rebuild creates a throwaway AVD on the image and deletes it: the golden stays, and no device a person
/// or a job uses is touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoldenPlan {
    /// Goldens of an older revision than the one now installed. The next golden build for the
    /// image removes them when it publishes; `tooling_cleanup` offers a golden only once its
    /// image is gone, so an in-place switch leaves them to the build.
    pub stale: Vec<String>,
    /// The system image package the throwaway AVD is created on.
    pub image: String,
    /// Whether a golden of the installed revision already exists (a rollback and re-apply):
    /// nothing to rebuild.
    pub current: bool,
}

/// What the rebuild covers. A golden's key includes the AVD's shape (screen, data partition size,
/// hardware keys, `boot.prop`) and `golden.ini` keeps only a hash of it, so the shape of a stale
/// golden can't be recovered. The throwaway AVD has the default shape, and the build removes every
/// golden of the image's package, whatever its shape.
pub const SHAPE_NOTE: &str = "covers the default shape only: a farm on another profile (a tablet, another screen or data size) adds its own `-create-avd` flags (`-lcd`, `-profile`, `-cores`, `-memory`) to the command, or its next `create` still pays a full first boot";

/// The throwaway AVD's name prefix: [`rebuild_name`] adds a suffix, so a leftover of an
/// interrupted run never makes the next one fail with "already exists".
pub const REBUILD_AVD: &str = "golden-rebuild";

/// A throwaway AVD name no other call has: [`REBUILD_AVD`], a dash and random hex (clock
/// nanoseconds when the OS gives no random bytes).
pub fn rebuild_name() -> String {
    let tail = crate::entropy::hex(4).unwrap_or_else(|_| {
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        format!("{:x}{:x}", d.as_secs(), d.subsec_nanos())
    });
    format!("{REBUILD_AVD}-{tail}")
}

impl GoldenPlan {
    /// `goldens`: `(id, revision)` of each golden built from `image`, the revision empty or `None`
    /// when not recorded (an older build); `installed` is the revision now installed. A golden
    /// recorded at `installed` isn't stale, and neither is one of unknown revision that is the
    /// only trace left: it is listed, since nothing says it matches. `None` when nothing was
    /// built from the image and no AVD uses it.
    pub fn new(image: &str, installed: &str, goldens: &[(String, Option<String>)], avds: usize) -> Option<Self> {
        let mut stale: Vec<String> =
            goldens.iter().filter(|(_, r)| r.as_deref().filter(|r| !r.is_empty()) != Some(installed)).map(|(id, _)| id.clone()).collect();
        stale.sort();
        stale.dedup();
        let current = goldens.iter().any(|(_, r)| r.as_deref() == Some(installed));
        (!goldens.is_empty() || avds > 0).then(|| Self { stale, image: image.to_owned(), current })
    }

    /// The image as `emu -sysdir` spells it: the package id's `;` as `/`.
    pub fn sysdir(&self) -> String {
        self.image.replace(';', "/")
    }

    /// The command that builds the golden: `None` when one of the installed revision exists.
    /// `emu -create-avd` makes a throwaway AVD `name` and builds the golden (`simee create` only
    /// writes the AVD's config), and `emu -delete-avd` removes the AVD at once. Both steps carry
    /// the AVD home and SDK the plan was computed for, since goldens live under the AVD home,
    /// and `-require-golden` makes the first exit non-zero when no golden comes of it.
    pub fn command(&self, avd_home: &str, sdk_root: &str, name: &str) -> Option<String> {
        let env = format!("ANDROID_AVD_HOME={} ANDROID_SDK_ROOT={}", quote(avd_home), quote(sdk_root));
        let name = quote(name);
        (!self.current).then(|| {
            format!("{env} emu -create-avd {name} -sysdir {} -require-golden && {env} emu -delete-avd {name}", quote(&self.sysdir()))
        })
    }
}

/// `Err` naming the numbers when `free` bytes can't take a stage that needs `need`. An unknown
/// `free` (no `statvfs` on this host) passes: the download itself fails if the disk fills.
pub fn check_space(free: Option<u64>, need: u64, what: &str) -> Result<(), String> {
    match free {
        Some(free) if free < need => Err(format!(
            "not enough disk space to stage {what}: it needs about {} free (the archive, the unpacked package and {} of margin) and {} is free",
            size(need),
            size(MARGIN),
            size(free)
        )),
        _ => Ok(()),
    }
}

/// [`check_space`] for a runtime's disk image (`step`: `stage` or `add`), which has no unpacked copy.
pub fn check_runtime_space(free: Option<u64>, need: u64, step: &str, what: &str) -> Result<(), String> {
    match free {
        Some(free) if free < need => Err(format!(
            "not enough disk space to {step} {what}: it needs about {} free (the runtime's disk image and {} of margin) and {} is free",
            size(need),
            size(MARGIN),
            size(free)
        )),
        _ => Ok(()),
    }
}

/// `1.5 GB`, `340 MB`: decimal units, one decimal above a gigabyte.
pub fn size(bytes: u64) -> String {
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        format!("{bytes} bytes")
    }
}

/// What the policy's answer means for a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Go on. `by_policy`: the class is `auto` and nobody was asked.
    Go { by_policy: bool },
    /// A person has to say yes first (`confirm: true`, the CLI prompt, the MCP confirmation);
    /// nothing is done until then. Why `auto` didn't apply, when it was asked for.
    NeedsPerson(Option<String>),
    /// Never: why.
    Refused(String),
}

/// Turns the policy's [`Decision`] and whether a person already said yes into what a call does.
/// A person's yes never overrides a refusal: `never` and a pin stay refused.
pub fn gate(decision: Decision, confirmed: bool) -> Gate {
    match decision {
        Decision::Allow => Gate::Go { by_policy: true },
        Decision::Ask(_) if confirmed => Gate::Go { by_policy: false },
        Decision::Ask(why) => Gate::NeedsPerson(why),
        Decision::Refuse(why) => Gate::Refused(why),
    }
}

/// Whether a running device uses what a switch would replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Use {
    Idle,
    /// Devices (adb serials, AVD names) that use it.
    Busy(Vec<String>),
    /// Nothing says either way (platform-tools; a stock emulator that advertises nothing).
    Unknown,
}

/// The inventory's `in_use` (`null` when not detected) and `in_use_by`.
pub fn use_of(in_use: Option<bool>, by: &[String]) -> Use {
    match in_use {
        Some(true) => Use::Busy(by.to_vec()),
        Some(false) => Use::Idle,
        None => Use::Unknown,
    }
}

/// Whether a switch may go on now. A busy target never does; an unknown one does only for `now`
/// (a person or the policy accepted that), never to satisfy `when: idle`, which promises that
/// nothing uses it.
pub fn may_switch(u: &Use, wait_for_idle: bool) -> bool {
    match u {
        Use::Idle => true,
        Use::Busy(_) => false,
        Use::Unknown => !wait_for_idle,
    }
}

/// The sentence for a switch that can't go on, `None` when it can.
pub fn blocked(u: &Use, wait_for_idle: bool) -> Option<String> {
    match u {
        Use::Busy(by) if by.is_empty() => Some("a running device uses it".into()),
        Use::Busy(by) => Some(format!("in use by {}", by.join(", "))),
        Use::Unknown if wait_for_idle => Some("nothing says whether a device uses it, so `when: idle` can't promise it is idle".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_counts_the_archive_its_unpacked_copy_and_a_margin() {
        assert_eq!(space_needed(0), MARGIN);
        assert_eq!(space_needed(1_000_000_000), 3_000_000_000 + MARGIN);
        assert_eq!(space_needed(u64::MAX), u64::MAX);
    }

    #[test]
    fn a_runtime_stage_needs_its_image_and_a_margin() {
        assert_eq!(runtime_space_needed(Some(3_753_865_700)), 3_753_865_700 + MARGIN);
        assert_eq!(runtime_space_needed(None), RUNTIME_ESTIMATE + MARGIN);
        assert_eq!(runtime_space_needed(Some(u64::MAX)), u64::MAX);
        let e = check_runtime_space(Some(1_000_000_000), runtime_space_needed(None), "stage", "tvos:24K122").expect_err("no room");
        assert!(e.contains("stage tvos:24K122") && e.contains("11.5 GB") && e.contains("1.0 GB is free"), "{e}");
        assert_eq!(check_runtime_space(None, 1, "add", "x"), Ok(()));
    }

    #[test]
    fn too_little_space_is_refused_with_the_numbers_and_unknown_space_passes() {
        let need = space_needed(1_870_000_000);
        let e = check_space(Some(2_000_000_000), need, "system-images;android-36").expect_err("no room");
        assert!(e.contains("system-images;android-36") && e.contains("6.1 GB") && e.contains("2.0 GB is free"), "{e}");
        assert_eq!(check_space(Some(need), need, "x"), Ok(()), "exactly enough");
        assert_eq!(check_space(None, need, "x"), Ok(()));
    }

    #[test]
    fn a_golden_plan_rebuilds_on_a_throwaway_avd_never_on_a_users() {
        const IMG: &str = "system-images;android-36;google_apis;arm64-v8a";
        let g = |id: &str, r: Option<&str>| (id.to_owned(), r.map(str::to_owned));
        assert_eq!(GoldenPlan::new(IMG, "3", &[], 0), None);
        let p = GoldenPlan::new(IMG, "3", &[g("g2", Some("2")), g("g1", None), g("g2", Some("2"))], 1).expect("plan");
        assert_eq!(p.stale, ["g1", "g2"]);
        let c = p.command("/avd", "/sdk", "golden-rebuild-ab12").expect("rebuild");
        // A new AVD is the only thing that builds a golden; the command names none of the farm's.
        let env = "ANDROID_AVD_HOME=/avd ANDROID_SDK_ROOT=/sdk";
        assert_eq!(
            c,
            format!(
                "{env} emu -create-avd golden-rebuild-ab12 -sysdir system-images/android-36/google_apis/arm64-v8a -require-golden && {env} emu -delete-avd golden-rebuild-ab12"
            )
        );
        assert!(!c.contains("boot") && !c.contains("shutdown"), "booting an existing AVD builds nothing: {c}");
        // No AVD on the image still rebuilds: the golden is the point, not the AVDs.
        assert!(GoldenPlan::new(IMG, "3", &[g("g2", Some("2"))], 0).and_then(|p| p.command("/a", "/s", "n")).is_some());
    }

    #[test]
    fn a_golden_already_at_the_installed_revision_is_not_stale_and_needs_no_rebuild() {
        // A rollback and a re-apply: the golden built before the first switch matches again.
        let g = |id: &str, r: &str| (id.to_owned(), Some(r.to_owned()));
        let p = GoldenPlan::new("img", "3", &[g("old", "2"), g("new", "3")], 2).expect("plan");
        assert_eq!(p.stale, ["old"]);
        assert_eq!(p.command("/a", "/s", "n"), None);
        let q = GoldenPlan::new("img", "3", &[g("new", "3")], 0).expect("plan");
        assert!(q.stale.is_empty() && q.command("/a", "/s", "n").is_none());
    }

    #[test]
    fn the_command_quotes_a_home_and_sdk_with_spaces() {
        let p = GoldenPlan::new("system-images;android-36;google_apis;arm64-v8a", "3", &[("g".into(), None)], 0).expect("plan");
        let c = p.command("/Users/a b/.android/avd", "/Users/it's/sdk", "n").expect("rebuild");
        let env = r"ANDROID_AVD_HOME='/Users/a b/.android/avd' ANDROID_SDK_ROOT='/Users/it'\''s/sdk' emu";
        assert_eq!(c.matches(env).count(), 2, "{c}");
    }

    #[test]
    fn each_rebuild_gets_its_own_throwaway_name() {
        let (a, b) = (rebuild_name(), rebuild_name());
        assert_ne!(a, b);
        assert!(a.starts_with("golden-rebuild-") && a.len() > REBUILD_AVD.len() + 1, "{a}");
    }

    #[test]
    fn sizes_read_in_decimal_units() {
        assert_eq!([size(12), size(340_000_000), size(1_500_000_000)], ["12 bytes", "340 MB", "1.5 GB"]);
    }

    #[test]
    fn a_persons_yes_lifts_an_ask_but_never_a_refusal() {
        let ask = || Decision::Ask(Some("no lock".into()));
        assert_eq!(gate(Decision::Allow, false), Gate::Go { by_policy: true });
        assert_eq!(gate(ask(), false), Gate::NeedsPerson(Some("no lock".into())));
        assert_eq!(gate(ask(), true), Gate::Go { by_policy: false });
        assert_eq!(gate(Decision::Refuse("pinned".into()), true), Gate::Refused("pinned".into()));
    }

    #[test]
    fn a_busy_target_never_switches_and_an_unknown_one_not_for_idle() {
        let busy = use_of(Some(true), &["emulator-5554".into()]);
        assert_eq!(busy, Use::Busy(vec!["emulator-5554".into()]));
        assert!(!may_switch(&busy, false) && !may_switch(&busy, true));
        assert_eq!(blocked(&busy, false).as_deref(), Some("in use by emulator-5554"));
        let idle = use_of(Some(false), &[]);
        assert!(may_switch(&idle, true) && blocked(&idle, true).is_none());
        let unknown = use_of(None, &[]);
        assert!(may_switch(&unknown, false) && blocked(&unknown, false).is_none());
        assert!(!may_switch(&unknown, true) && blocked(&unknown, true).is_some());
        assert_eq!(blocked(&Use::Busy(vec![]), false).as_deref(), Some("a running device uses it"));
    }
}
