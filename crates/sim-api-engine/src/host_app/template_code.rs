//! The compiled code of simee's own template apps (#5729): every prototype has the code of the template it was stamped
//! from, so it is compiled once and used by all of them. As with the boot image it is compiled over, a server makes it
//! once a run needed it and `install` makes it first, no other run waits for it, and one without it only starts slower.
//!
//! It is made from the template this simee stamps from and from a spec of simee's own (`sample.json`, with most of what a
//! prototype can show), never from the app that asked for it. Any other app runs as before.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use emu_hostart::app_code;
use emu_hostart::image::{Made, Store};

use super::{Host, Ready, WorkDir, app, cache};

const SAMPLE: &str = include_str!("sample.json");

fn store(host: &Host) -> Result<Store, String> {
    app_code::store(cache(host).join("app-code"), host.support()?.isa).map_err(|e| e.to_string())
}

/// Has `ready` use its app's compiled code, if there is any for the boot image it starts from.
pub(super) fn find(ready: &mut Ready, host: &Host) {
    ready.code = None;
    if ready.image.is_some()
        && let Ok(Some(dexes)) = app_code::dexes(&ready.apk)
        && let Ok(store) = store(host)
    {
        ready.code = app_code::find(&ready.host(), &store, &dexes);
    }
}

/// The app's dex files and the template that has the same, when they could be compiled and aren't.
fn wanted(ready: &Ready) -> Option<(String, PathBuf)> {
    if ready.image.is_none() || ready.code.is_some() {
        return None;
    }
    let dexes = app_code::dexes(&ready.apk).ok().flatten()?;
    let same = |t: &PathBuf| app_code::dexes(t).is_ok_and(|d| d.as_ref() == Some(&dexes));
    let template = crate::prototype_stamp::templates().into_iter().find(same)?;
    Some((dexes, template))
}

/// Compiles it before the run that asked to have things installed. The answer is why it isn't there.
pub(super) fn now(ready: &mut Ready, host: &Host) -> Option<String> {
    // The boot image may be a new one.
    find(ready, host);
    let (dexes, template) = wanted(ready)?;
    crate::progress::call_progress("compiling the prototype template, so that prototypes start faster");
    let made = store(host).and_then(|s| make(ready, &dexes, &template, &s, &host.work_root, &crate::progress::call_canceled));
    match made {
        Ok(Made::Image(_)) => find(ready, host),
        Ok(Made::Busy) => return Some("another simee is compiling it".into()),
        Ok(Made::Skipped(why)) | Err(why) => return Some(why),
    }
    None
}

/// In a server: compiles it on a thread of its own, when `ready` had none.
pub(super) fn later(ready: Arc<Ready>, host: &Host) {
    static MAKING: AtomicBool = AtomicBool::new(false);
    if !crate::long_lived() || ready.image.is_none() || ready.code.is_some() {
        return;
    }
    let Ok(store) = store(host) else { return };
    if MAKING.swap(true, Ordering::Relaxed) {
        return;
    }
    let work_root = host.work_root.clone();
    let made = std::thread::Builder::new().name("template-code".into()).spawn(move || {
        if let Some((dexes, template)) = wanted(&ready)
            && let Err(why) = make(&ready, &dexes, &template, &store, &work_root, &crate::shutdown::shutting_down)
            && !crate::shutdown::shutting_down()
        {
            eprintln!("simee: the prototype template isn't compiled for host ART: {why}");
        }
        MAKING.store(false, Ordering::Relaxed);
    });
    if made.is_err() {
        MAKING.store(false, Ordering::Relaxed);
    }
}

fn make(
    ready: &Ready,
    dexes: &str,
    template: &Path,
    store: &Store,
    work_root: &Path,
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Made, String> {
    let work = WorkDir::new(work_root)?;
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    let with = app::Host { canceled, ..ready.host() };
    let sample = || crate::prototype_stamp::unsigned(SAMPLE, template).map_err(emu_hostart::Error::Setup);
    app_code::make(&with, &ready.stubs, store, dexes, &sample, &dir).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    fn types(v: &Value, into: &mut BTreeSet<String>) {
        match v {
            Value::Object(o) => {
                into.extend(o.get("type").and_then(Value::as_str).map(str::to_owned));
                o.values().for_each(|v| types(v, into));
            }
            Value::Array(a) => a.iter().for_each(|v| types(v, into)),
            _ => {}
        }
    }

    /// What it doesn't show isn't compiled, and starts slower in every prototype that has it.
    #[test]
    fn the_sample_is_a_valid_spec_with_what_prototypes_are_made_of() {
        let spec: Value = serde_json::from_str(super::SAMPLE).expect("JSON");
        crate::prototype::load_spec(&spec, true).expect("valid");
        let mut found = BTreeSet::new();
        types(&spec["root"], &mut found);
        for t in [
            "topAppBar",
            "bottomNav",
            "tabBar",
            "bottomSheet",
            "dialog",
            "list",
            "listItem",
            "scroll",
            "stack",
            "column",
            "row",
            "box",
            "flow",
            "grid",
            "card",
            "carousel",
            "pager",
            "text",
            "icon",
            "image",
            "button",
            "iconButton",
            "fab",
            "chip",
            "badge",
            "divider",
            "progress",
            "chart",
            "textField",
            "searchBar",
            "switch",
            "checkbox",
            "radioGroup",
            "segmentedButton",
            "select",
            "slider",
        ] {
            assert!(found.contains(t), "{t}");
        }
    }
}
