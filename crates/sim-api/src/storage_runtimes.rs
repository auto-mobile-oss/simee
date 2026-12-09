//! `storage`'s `runtime_advice` (#2752): the host reads (`simctl runtime list -j`, `mount`,
//! `df -k`, the dyld cache directory, `sw_vers`) behind `sim_core::runtime_advice`'s decisions.
//! Read-only: it suggests and removes nothing. Off macOS there is nothing to read.

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::runtime_advice::{self as advice, Advice};
use sim_core::storage::{Item, Kind};

/// The advice, or `None` when the listing isn't about runtimes (Android only, or `kinds` leaves
/// them out). A read that failed is a note, never a guess.
pub(crate) fn for_listing(
    items: &[Item],
    platform: Option<Platform>,
    kinds: &[Kind],
    sized: bool,
    notes: &mut Vec<String>,
) -> Option<Vec<Advice>> {
    if platform == Some(Platform::Android) || !(kinds.is_empty() || kinds.contains(&Kind::Runtime)) {
        return None;
    }
    let mut facts = host_facts(sized, notes)?;
    // A runtime whose devices couldn't be told (`in_use: null`: a device set that wouldn't list)
    // may have some, so `no_devices` would be a guess.
    if items.iter().any(|i| i.kind == Some(Kind::Runtime) && i.platform == Some(Platform::Ios) && i.in_use.is_none()) {
        facts.devices_unknown = true;
        notes.push("runtime advice: a device set couldn't be listed, so runtimes no device uses are not named".into());
    }
    for d in items.iter().filter(|i| i.kind == Some(Kind::Device) && i.platform == Some(Platform::Ios)) {
        if let Some(r) = &d.depends_on {
            *facts.devices.entry(r.clone()).or_insert(0) += 1;
        }
    }
    Some(advice::advise(&facts))
}

/// The `runtime_advice` field's value.
pub(crate) fn to_json(a: &[Advice]) -> Value {
    json!(a)
}

#[cfg(target_os = "macos")]
fn host_facts(sized: bool, notes: &mut Vec<String>) -> Option<advice::Facts> {
    use std::process::Command;

    let run = |mut cmd: Command| cmd.output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let mut list = sim_apple_tooling::xcode_host::xcrun();
    list.args(["simctl", "runtime", "list", "-j"]);
    let images = match run(list).map(|t| sim_core::apple_runtime::parse_runtimes(&t)) {
        Some(Ok(i)) => i,
        Some(Err(e)) => {
            notes.push(format!("runtime advice: {e}"));
            return None;
        }
        None => {
            notes.push("runtime advice: `simctl runtime list -j` failed".into());
            return None;
        }
    };
    let mount = run(Command::new("/sbin/mount")).unwrap_or_else(|| {
        notes.push("runtime advice: `mount` failed, so mounted runtime images the list omits are not named".into());
        String::new()
    });
    let df = run({
        let mut c = Command::new("/bin/df");
        c.arg("-k");
        c
    })
    .unwrap_or_else(|| {
        notes.push("runtime advice: `df -k` failed, so mounted runtime images have no bytes".into());
        String::new()
    });
    let root = std::path::Path::new("/Library/Developer/CoreSimulator/Caches/dyld");
    let dyld_caches = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| advice::DyldCache {
            build: e.file_name().to_string_lossy().into_owned(),
            bytes: sized.then(|| crate::tooling::allocated(&e.path())),
        })
        .collect();
    let macos_build = run({
        let mut c = Command::new("/usr/bin/sw_vers");
        c.arg("-buildVersion");
        c
    })
    .map(|b| b.trim().to_owned())
    .filter(|b| !b.is_empty());
    Some(advice::Facts {
        images,
        mounts: advice::mounts(&mount, &df),
        devices: Default::default(),
        devices_unknown: false,
        dyld_caches,
        macos_build,
        arm64_host: cfg!(target_arch = "aarch64"),
    })
}

#[cfg(not(target_os = "macos"))]
fn host_facts(_sized: bool, _notes: &mut Vec<String>) -> Option<advice::Facts> {
    None
}
