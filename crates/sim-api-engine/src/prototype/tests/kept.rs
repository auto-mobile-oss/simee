//! `prototype_export {id}` (#2533): shown prototypes found by id, on fake CtrlProxies.

use sim_core::platform::Platform;

use crate::session::Session;

use super::*;

/// Shows `text` as prototype `home` on `device`.
fn show(device: &str, text: &str) {
    let (client, _) = fake(vec![], answering());
    let shared = device_state(device);
    let mut state = lock(&shared);
    state.adopt(device, client);
    let plan = parse(&json!({"action": "show", "spec": spec(text)})).unwrap();
    run(&mut state, device, plan, || Err("nothing to connect to".into()), 1).unwrap();
}

/// What the table resolves a named device to here: itself.
fn named(_: &mut Session, p: &Value) -> Result<(Platform, String), String> {
    Ok((Platform::Ios, p["device"].as_str().ok_or("no device")?.to_owned()))
}

fn within(devices: &[&str]) -> Value {
    json!({"devices": devices})
}

#[test]
fn a_shown_prototype_is_exported_by_its_id() {
    // Device ids no other test has, and every call kept to them: the records are the process's.
    const DEVICE: &str = "EEEE2533-0000-4000-8000-000000000001";
    let export = |more: Value| {
        let mut p = json!({"id": "home", "format": "embed", crate::WITHIN: within(&[DEVICE])});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        crate::prototype_export::call_with(named, &mut Session::default(), &p)
    };
    assert!(export(json!({})).unwrap_err().contains("Known prototypes: none"));
    show(DEVICE, "First words");
    show(DEVICE, "Second words");

    let latest = export(json!({})).unwrap();
    assert!(latest["source"].as_str().unwrap().contains("Second words"), "{latest}");
    assert_eq!((&latest["device"], &latest["revision"], &latest["revisions"]), (&json!(DEVICE), &json!(2), &json!([1, 2])));
    let first = export(json!({"revision": 1, "device": DEVICE.to_lowercase()})).unwrap();
    assert!(first["source"].as_str().unwrap().contains("First words"), "{first}");
    for (format, has) in [("web", "<!doctype html>"), ("compose", "@Composable"), ("swiftui", "import SwiftUI")] {
        let out = export(json!({"format": format})).unwrap();
        assert!(out["source"].as_str().unwrap().contains(has) && out.get("path").is_none(), "{format}");
        assert_eq!(out["frame"].as_str(), (format == "web").then_some("pixel-9"));
    }

    let e = export(json!({"revision": 9})).unwrap_err();
    assert!(e.starts_with("bad_request: ") && e.contains("\"home\" has no revision 9") && !e.contains(DEVICE), "{e}");
    let e = export(json!({"id": "../home"})).unwrap_err();
    assert!(e.contains("unknown prototype \"../home\"") && e.contains("Known prototypes: home"), "{e}");
    // Dismissed, it is still kept.
    lock(&device_state(DEVICE)).shown.clear();
    assert_eq!(export(json!({})).unwrap()["revision"], 2);
}

#[test]
fn an_id_on_several_devices_needs_one_named_and_one_out_of_reach_was_never_shown() {
    const MINE: &str = "EEEE2533-0000-4000-8000-000000000002";
    const OTHER: &str = "EEEE2533-0000-4000-8000-000000000003";
    show(MINE, "Mine");
    show(OTHER, "Theirs");
    let export = |device: Option<&str>, within: Value| {
        crate::prototype_export::call_with(
            named,
            &mut Session::default(),
            &json!({"id": "home", "format": "embed", "device": device, crate::WITHIN: within}),
        )
    };
    let e = export(None, within(&[MINE, OTHER])).unwrap_err();
    assert!(e.contains("name one with `device`") && e.contains(MINE) && e.contains(OTHER), "{e}");
    let one = export(Some(OTHER), within(&[MINE, OTHER])).unwrap();
    assert!(one["source"].as_str().unwrap().contains("Theirs"), "{one}");

    let mine = export(None, within(&[MINE])).unwrap();
    assert!(mine["source"].as_str().unwrap().contains("Mine"), "{mine}");
    let never = export(None, within(&[])).unwrap_err();
    assert_eq!(export(Some(OTHER), within(&[MINE])).unwrap_err(), never, "as an id nobody has shown");
    assert!(never.contains("Known prototypes: none") && !never.contains(OTHER), "{never}");
}
