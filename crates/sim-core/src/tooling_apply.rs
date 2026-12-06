//! What `tooling_stage`, `tooling_apply` and `tooling_rollback` (#862) decide before they touch a
//! file, as pure functions: whether the disk has room for a download, whether the policy's answer
//! lets the call go on, and whether a running device uses the target. `sim-api` reads the host and
//! does the work; the rules are here, tested without one.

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

/// What switching a system image (#869) leaves to rebuild: the goldens built from the old
/// revision and the AVDs that will rebuild them. A golden's id hashes the image's revision and
/// files, so a switched image never matches the old golden: the next `create` on it boots once
/// to build a new one. A farm does that in its maintenance window, not on a job's first `create`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoldenPlan {
    /// Goldens of the replaced revision (removed by `tooling_cleanup` or the next build).
    pub stale: Vec<String>,
    /// The AVDs on the image: each `simee boot <avd> && simee shutdown <avd>` rebuilds the golden
    /// once for all of them (the first build wins; the rest clone it).
    pub avds: Vec<String>,
}

impl GoldenPlan {
    /// `None` when nothing was built from the image and no AVD uses it: nothing to rebuild.
    pub fn new(mut stale: Vec<String>, mut avds: Vec<String>) -> Option<Self> {
        stale.sort();
        stale.dedup();
        avds.sort();
        avds.dedup();
        (!stale.is_empty() || !avds.is_empty()).then_some(Self { stale, avds })
    }

    /// The one command that rebuilds the golden, naming the first AVD (`None` without an AVD:
    /// the next `create` on the image builds it).
    pub fn command(&self) -> Option<String> {
        self.avds.first().map(|a| format!("simee boot {a} && simee shutdown {a}"))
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
    fn a_golden_plan_names_stale_goldens_and_one_rebuild() {
        assert_eq!(GoldenPlan::new(vec![], vec![]), None);
        let p = GoldenPlan::new(vec!["g2".into(), "g1".into(), "g1".into()], vec!["b".into(), "a".into()]).expect("plan");
        assert_eq!(
            (p.stale.as_slice(), p.avds.as_slice()),
            (["g1".to_owned(), "g2".to_owned()].as_slice(), ["a".to_owned(), "b".to_owned()].as_slice())
        );
        assert_eq!(p.command().as_deref(), Some("simee boot a && simee shutdown a"));
        assert_eq!(GoldenPlan::new(vec!["g".into()], vec![]).and_then(|p| p.command()), None);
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
