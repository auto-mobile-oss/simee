//! `storage`, `reclaim` and `storage_mark` over fake trees and a fake host: no device is touched.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::*;

const DAY: u64 = 86_400;
const NOW: u64 = 1_800_000_000;

fn temp(tag: &str) -> sim_core::scratch::Scratch {
    let root = sim_core::scratch::Scratch::new(&format!("simee-storage-{tag}"));
    fs::create_dir_all(&root).expect("root");
    root
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, body).expect("write");
}

fn item(source: &str, id: &str, bytes: u64) -> Item {
    let (kind, platform) = match source {
        "avd" | "orphan_avd_dir" | "dangling_ini" => (Kind::Device, Some(Platform::Android)),
        "sim_device" => (Kind::Device, Some(Platform::Ios)),
        "system_image" => (Kind::Image, Some(Platform::Android)),
        "sim_runtime" => (Kind::Runtime, Some(Platform::Ios)),
        "recording" => (Kind::Recording, None),
        _ => (Kind::Cache, Some(Platform::Android)),
    };
    Item {
        platform,
        kind: Some(kind),
        source: source.into(),
        id: id.into(),
        name: id.into(),
        path: Some(format!("/x/{id}")),
        bytes: Some(bytes),
        last_used_unix: Some(NOW - 30 * DAY),
        in_use: Some(false),
        ..Item::default()
    }
}

/// A host where devices, stubs, recordings and images go, recording what was asked.
#[derive(Default)]
struct Fake {
    calls: Vec<String>,
    fail: Vec<String>,
    /// What a trim plan finds on each device (#2751): piece names; none means nothing to trim.
    trims: BTreeMap<String, Vec<&'static str>>,
    /// What a dedupe plan replaces (#2750): `(device, rel, source device)`, 1000 bytes each.
    dedupes: Vec<(&'static str, &'static str, &'static str)>,
    /// Devices whose dedupe a boot stops after its first file.
    stops: Vec<&'static str>,
}

impl Host for Fake {
    fn delete_device(&mut self, item: &Item) -> Result<(), String> {
        self.calls.push(format!("delete {}", item.id));
        if self.fail.contains(&item.id) { Err(format!("{} is running; shut it down first", item.id)) } else { Ok(()) }
    }
    fn remove_stub(&mut self, item: &Item) -> Result<u64, String> {
        self.calls.push(format!("stub {}", item.id));
        Ok(item.bytes.unwrap_or(0))
    }
    fn remove_leftover(&mut self, item: &Item) -> Result<u64, String> {
        self.calls.push(format!("leftover {}", item.id));
        Ok(item.bytes.unwrap_or(0))
    }
    fn delete_recording(&mut self, item: &Item) -> Result<(), String> {
        self.calls.push(format!("recording {}", item.id));
        Ok(())
    }
    fn trim_plan(&mut self, item: &Item) -> Result<crate::storage_trim::Plan, String> {
        if self.fail.contains(&item.id) {
            return Err("its data directory can't be read".into());
        }
        let names = self.trims.get(&item.id).cloned().unwrap_or_default();
        let found = sim_core::device_trim::PIECES
            .iter()
            .filter(|p| names.contains(&p.name))
            .map(|piece| crate::storage_trim::Found { piece, entries: vec![], bytes: 100 })
            .collect();
        Ok(crate::storage_trim::Plan { slim: names.contains(&"poster_store"), found })
    }
    fn trim(&mut self, item: &Item, planned: &[String]) -> Result<u64, String> {
        self.calls.push(format!("trim {} {}", item.id, planned.join(",")));
        Ok(100 * planned.len() as u64)
    }
    fn dedupe_plan(&mut self, items: &[&Item]) -> crate::storage_dedupe::Plan {
        let mut plan = crate::storage_dedupe::Plan::default();
        for i in items {
            if self.fail.contains(&i.id) {
                plan.unreadable.insert(i.id.clone(), "its data directory can't be read".into());
            } else {
                plan.dirs.insert(i.id.clone(), std::path::PathBuf::from(i.path.as_deref().unwrap_or_default()));
            }
        }
        plan.replacements = self
            .dedupes
            .iter()
            .map(|(device, rel, source)| sim_core::device_dedupe::Replacement {
                device: (*device).into(),
                rel: (*rel).into(),
                source_device: (*source).into(),
                source_rel: (*rel).into(),
                size: 1000,
                hash: "h".into(),
                meta: String::new(),
            })
            .collect();
        plan
    }
    fn dedupe(&mut self, item: &Item, plan: &crate::storage_dedupe::Plan) -> Result<crate::storage_dedupe::Outcome, String> {
        self.calls.push(format!("dedupe {}", item.id));
        let s = plan.summary(&item.id).unwrap_or_default();
        if self.stops.contains(&item.id.as_str()) {
            let stopped = format!("stopped after 1 of its {} files: device {} isn't shut down (its state booting)", s.files, item.id);
            return Ok(crate::storage_dedupe::Outcome { files: 1, bytes: 1000, left: None, stopped: Some(stopped), kept: Vec::new() });
        }
        let left = (item.id == "UDID-2").then(|| "1 of its 2 files was left as it was (first: changed)".to_owned());
        Ok(crate::storage_dedupe::Outcome { files: s.files, bytes: s.bytes, left, stopped: None, kept: Vec::new() })
    }
    fn cleanup(&mut self, platform: Platform, ids: &[String]) -> Result<Vec<Value>, String> {
        self.calls.push(format!("cleanup {} {}", platform.as_str(), ids.join(",")));
        Ok(ids
            .iter()
            .map(|id| {
                if id == "pinned" {
                    json!({"id": id, "status": "kept", "reason": "pinned"})
                } else {
                    json!({"id": id, "status": "deleted", "freed_bytes": 7})
                }
            })
            .collect())
    }
}

fn world() -> Vec<Item> {
    let mut running = item("avd", "running", 50);
    running.in_use = Some(true);
    let mut kept = item("sim_device", "KEPT", 60);
    kept.kept = true;
    let mut linked = item("sim_device", "WATCH", 70);
    linked.linked = vec!["pair".into()];
    let mut stub = item("orphan_avd_dir", "stub.avd", 4096);
    stub.broken = Some("stub".into());
    let mut used = item("system_image", "img36", 4000);
    used.used_by = vec!["avd:pixel".into()];
    let mut lane = item("avd", "lane-1", 2000);
    lane.created_by = Some("lane".into());
    vec![
        item("avd", "pixel", 3000),
        lane,
        item("sim_device", "UDID-1", 800),
        running,
        kept,
        linked,
        stub,
        used,
        item("system_image", "img35", 1500),
        item("sim_runtime", "iOS-26", 8000),
        item("system_image", "pinned", 10),
        item("recording", "rec-1", 5),
    ]
}

fn opts(p: Value) -> Options {
    reclaim_options(&p).expect("options")
}

/// `trim` (#2751) is a rule of its own: alone it selects, and it must be a boolean.
#[test]
fn trim_is_a_rule_that_selects_alone() {
    let o = opts(json!({"trim": true}));
    assert!(o.rule.trim && o.dry_run);
    assert!(reclaim_options(&json!({"trim": "yes"})).is_err());
    assert!(reclaim_options(&json!({"trim": false})).expect_err("no rule").contains("`trim`"), "the refusal names it");
}

/// `dedupe` (#2750) is a rule of its own too, and never one run with `trim`.
#[test]
fn dedupe_is_a_rule_that_selects_alone_and_not_with_trim() {
    let o = opts(json!({"dedupe": true}));
    assert!(o.rule.dedupe && !o.rule.trim && o.dry_run);
    assert!(reclaim_options(&json!({"dedupe": "yes"})).is_err());
    assert!(reclaim_options(&json!({"dedupe": false})).expect_err("no rule").contains("`dedupe`"), "the refusal names it");
    let e = reclaim_options(&json!({"dedupe": true, "trim": true})).expect_err("two runs");
    assert!(e.contains("trim first"), "{e}");
}

#[test]
fn options_need_a_rule_default_to_a_dry_run_and_check_types() {
    let o = opts(json!({"unused_days": 14}));
    assert!(o.dry_run && !o.confirm && o.plan_token.is_none());
    assert_eq!(o.rule.unused_days, Some(14));
    assert!(reclaim_options(&json!({})).expect_err("no rule").contains("name `items` or a rule"));
    assert!(reclaim_options(&json!({"kinds": ["vm"], "broken": true})).is_err());
    assert!(reclaim_options(&json!({"kinds": "device", "broken": true})).is_err());
    assert!(reclaim_options(&json!({"created_by": "Lane X"})).is_err());
    assert!(reclaim_options(&json!({"unused_days": "two weeks"})).is_err());
    assert!(reclaim_options(&json!({"broken": "yes"})).is_err());
    let o = opts(json!({"orphaned": true, "kinds": ["image", "runtime"], "platform": "ios", "dry_run": false, "plan_token": "t"}));
    assert_eq!((o.rule.kinds, o.rule.platform, o.dry_run), (vec![Kind::Image, Kind::Runtime], Some(Platform::Ios), false));
    assert!(executes(&json!({"dry_run": false})) && !executes(&json!({})) && !executes(&json!({"dry_run": true})));
}

#[test]
fn reclaim_refuses_a_key_it_doesnt_know() {
    // A misspelled rule key ignored would widen the rule: `kind` dropped selects every kind.
    let e = reclaim_options(&json!({"unused_days": 14, "kind": ["device"]})).expect_err("unknown key");
    assert!(e.contains("`kind`") && e.contains("`kinds`"), "{e}");
    let e = reclaim_options(&json!({"broken": true, "orphan": true})).expect_err("unknown key");
    assert!(e.contains("`orphan`"), "{e}");
    assert!(reclaim_options(&json!({"broken": true, "kind": null})).is_err(), "a null unknown key is still unknown");
    assert!(reclaim_options(&json!(["broken"])).is_err(), "parameters are an object");
    // Every key the method documents is known, nulls included (the CLI sends them).
    let all = json!({"items": null, "unused_days": 3, "orphaned": null, "broken": true, "created_by": null, "kinds": null,
        "platform": null, "trim": null, "dedupe": null, "dry_run": true, "plan_token": null, "confirm": false});
    assert!(reclaim_options(&all).is_ok());
    // The CLI says its device set on every call (#409): the default set's passes, another can't
    // narrow a reclaim and is refused rather than ignored.
    assert!(reclaim_options(&json!({"broken": true, "set": ""})).is_ok());
    let e = reclaim_options(&json!({"unused_days": 14, "set": "/farm"})).expect_err("a set can't narrow it");
    assert!(e.contains("every device set") && e.contains("/farm"), "{e}");
}

#[test]
fn reclaim_checks_every_parameter_before_it_refuses_a_set_and_only_an_ios_rule_is_refused() {
    // A set is refused only for a rule that could select iOS devices (#4186).
    let set = "/farm";
    assert!(reclaim_options(&json!({"platform": "android", "orphaned": true, "set": set})).is_ok());
    assert!(reclaim_options(&json!({"items": ["pixel"], "set": set})).is_ok(), "named items alone");
    assert!(reclaim_options(&json!({"items": ["pixel"], "unused_days": 3, "set": set})).is_err(), "a rule beside the names");
    assert!(reclaim_options(&json!({"platform": "ios", "orphaned": true, "set": set})).is_err());
    assert!(reclaim_options(&json!({"orphaned": true, "set": set})).is_err(), "no platform could be iOS too");
    // A bad parameter is named first, not the set.
    let e = reclaim_options(&json!({"orphan": true, "set": set})).expect_err("unknown key");
    assert!(e.contains("`orphan`"), "{e}");
    let e = reclaim_options(&json!({"unused_days": "x", "set": set})).expect_err("bad days");
    assert!(e.contains("unused_days"), "{e}");
    let e = reclaim_options(&json!({"set": set})).expect_err("nothing selected");
    assert!(e.contains("nothing selected"), "{e}");
}

/// Items for which every suggestion selects something, and each would select more without its
/// `kinds`: old images and runtimes, a recording, a device whose image is gone.
fn suggested_world() -> Vec<Item> {
    let mut gone = item("avd", "gone-image", 900);
    gone.depends_on_installed = Some(false);
    let mut world = world();
    world.push(gone);
    world
}

#[test]
fn every_suggestion_fed_back_to_reclaim_selects_exactly_what_it_named() {
    let items = suggested_world();
    let suggestions = model::suggestions(&items, NOW);
    assert_eq!(suggestions.len(), 4, "{suggestions:?}");
    for s in &suggestions {
        // Through JSON, as the `storage` answer carries it to the CLI and to an MCP client.
        let rule = serde_json::to_value(s).expect("json")["rule"].clone();
        let plan = reclaim(&items, &[], &opts(rule.clone()), NOW, &mut Fake::default());
        let selected: Vec<&str> = plan["selected"].as_array().expect("selected").iter().filter_map(|i| i["id"].as_str()).collect();
        assert_eq!(
            (plan["count"].as_u64(), plan["reclaimable_bytes"].as_u64()),
            (Some(s.count as u64), Some(s.bytes)),
            "{s:?}: {selected:?}"
        );
        assert_eq!(plan["rule"], rule, "the plan names the rule it was given");
        assert!(s.title.starts_with(&format!("Remove {} ", s.count)), "{s:?}");
    }
    // Each selects only its kinds: without them the old images, runtime and recording would be
    // "unused", and gone-image "orphaned" beside the images.
    let picks = |title: &str| {
        let s = suggestions.iter().find(|s| s.title.contains(title)).expect(title);
        let mut ids: Vec<String> = model::select(&items, &opts(serde_json::to_value(&s.rule).expect("json")).rule, NOW)
            .selected
            .iter()
            .map(|&i| items[i].id.clone())
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(picks("not used in 2 weeks"), ["UDID-1", "gone-image", "lane-1", "pixel"]);
    assert_eq!(picks("no device uses"), ["iOS-26", "img35", "pinned"]);
    assert_eq!(picks("is gone"), ["gone-image"]);
    assert_eq!(picks("broken"), ["stub.avd"]);
}

#[test]
fn a_dry_run_lists_what_goes_and_what_is_kept_and_deletes_nothing() {
    let items = world();
    let mut host = Fake::default();
    let r = reclaim(&items, &[], &opts(json!({"unused_days": 14, "kinds": ["device"]})), NOW, &mut host);
    assert!(host.calls.is_empty());
    let ids: Vec<&str> = r["selected"].as_array().expect("selected").iter().filter_map(|i| i["id"].as_str()).collect();
    // The stub is `broken`'s to select: a rule about use leaves it out.
    assert_eq!(ids, vec!["pixel", "lane-1", "UDID-1"]);
    let kept: Vec<(&str, &str)> =
        r["kept"].as_array().expect("kept").iter().map(|k| (k["id"].as_str().unwrap_or(""), k["why"].as_str().unwrap_or(""))).collect();
    assert_eq!(kept.iter().map(|k| k.0).collect::<Vec<_>>(), vec!["running", "KEPT", "WATCH"]);
    assert!(kept[0].1.starts_with("in use") && kept[1].1.starts_with("kept") && kept[2].1.contains("link"));
    assert_eq!(r["reclaimable_bytes"], 3000 + 2000 + 800);
    assert_eq!(r["selected"][0]["action"], "delete");
    let stubs = reclaim(&items, &[], &opts(json!({"broken": true})), NOW, &mut host);
    assert_eq!(stubs["selected"][0]["action"], "remove_stub");
    assert!(r["next"].as_str().expect("next").contains(r["plan_token"].as_str().expect("token")));
}

#[test]
fn a_run_needs_the_reviewed_token_and_a_yes() {
    let items = world();
    let rule = json!({"orphaned": true});
    let mut host = Fake::default();
    let token = reclaim(&items, &[], &opts(rule.clone()), NOW, &mut host)["plan_token"].as_str().expect("token").to_owned();
    let with = |extra: Value| {
        let mut p = rule.clone();
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        opts(p)
    };
    // No token: a rule's run deletes nothing.
    let r = reclaim(&items, &[], &with(json!({"dry_run": false, "confirm": true})), NOW, &mut host);
    assert_eq!(r["executed"], false);
    // A token another selection hashes to: replanned.
    let r = reclaim(&items, &[], &with(json!({"dry_run": false, "confirm": true, "plan_token": "0000000000000000"})), NOW, &mut host);
    assert_eq!((r["status"].as_str(), r["executed"].as_bool()), (Some("replanned"), Some(false)));
    // The token without a yes: asks.
    let r = reclaim(&items, &[], &with(json!({"dry_run": false, "plan_token": token})), NOW, &mut host);
    assert_eq!(r["needs_confirmation"], true);
    assert!(host.calls.is_empty(), "{:?}", host.calls);
    // Both: runs, images and runtimes through the tooling cleanup, per platform.
    let r = reclaim(&items, &[], &with(json!({"dry_run": false, "plan_token": token, "confirm": true})), NOW, &mut host);
    assert_eq!(host.calls, vec!["cleanup android img35,pinned", "cleanup ios iOS-26"]);
    assert_eq!(r["executed"], true);
    assert_eq!(r["done"], 2);
    assert_eq!(r["freed_bytes"], 14);
    let pinned = r["results"].as_array().expect("results").iter().find(|x| x["id"] == "pinned").expect("pinned").clone();
    assert_eq!((pinned["status"].as_str(), pinned["reason"].as_str()), (Some("kept"), Some("pinned")));
}

/// A trim (#2751) keeps its devices: the plan sizes each by its pieces, a device with nothing to
/// trim or unreadable data is kept, the run needs the token and trims only what the plan named.
#[test]
fn a_trim_plans_each_devices_pieces_and_runs_only_with_its_token() {
    let mut items = world();
    let mut empty = item("sim_device", "EMPTY", 900);
    empty.path = Some("/x/EMPTY".into());
    items.push(empty);
    items.push(item("sim_device", "BROKEN", 900));
    let mut host = Fake {
        trims: BTreeMap::from([("UDID-1".to_owned(), vec!["diagnostics", "caches", "poster_store"])]),
        fail: vec!["BROKEN".into()],
        ..Fake::default()
    };
    let plan = reclaim(&items, &[], &opts(json!({"trim": true})), NOW, &mut host);
    let selected = plan["selected"].as_array().expect("selected");
    assert_eq!(selected.len(), 1, "{plan}");
    assert_eq!((selected[0]["id"].as_str(), selected[0]["action"].as_str()), (Some("UDID-1"), Some("trim")));
    assert_eq!(selected[0]["trim"]["profile"], "slim");
    assert_eq!(plan["reclaimable_bytes"], 300, "what the trim frees, not the device's 800");
    let why = |id: &str| plan["kept"].as_array().expect("kept").iter().find(|k| k["id"] == id).map(|k| k["why"].to_string());
    assert!(why("EMPTY").expect("EMPTY").contains("nothing regenerable"), "{plan}");
    assert!(why("BROKEN").expect("BROKEN").contains("can't be read"), "{plan}");
    assert!(why("KEPT").is_some() && why("WATCH").is_some(), "kept and linked devices stay out");
    assert!(why("pixel").is_none() && plan["selected"].to_string().find("pixel").is_none(), "AVDs aren't trimmed");
    let token = plan["plan_token"].as_str().expect("token").to_owned();
    // A rule's run without the token trims nothing.
    let r = reclaim(&items, &[], &opts(json!({"trim": true, "dry_run": false, "confirm": true})), NOW, &mut host);
    assert_eq!(r["executed"], false);
    assert!(host.calls.is_empty(), "{:?}", host.calls);
    // The device would lose another piece now (its profile changed): replanned, nothing trimmed.
    host.trims.insert("UDID-1".into(), vec!["diagnostics", "caches"]);
    let run = json!({"trim": true, "dry_run": false, "confirm": true, "plan_token": token});
    let r = reclaim(&items, &[], &opts(run.clone()), NOW, &mut host);
    assert_eq!(r["status"], "replanned");
    assert!(host.calls.is_empty(), "{:?}", host.calls);
    host.trims.insert("UDID-1".into(), vec!["diagnostics", "caches", "poster_store"]);
    let r = reclaim(&items, &[], &opts(run), NOW, &mut host);
    assert_eq!(host.calls, vec!["trim UDID-1 diagnostics,caches,poster_store"]);
    assert_eq!((r["done"].as_u64(), r["freed_bytes"].as_u64()), (Some(1), Some(300)));
    assert_eq!(r["results"][0]["status"], "trimmed");
}

/// A dedupe (#2750) keeps its devices: the plan sizes each by the files it replaces, a device
/// that is only a source is selected (it must stay shut down) and frees nothing, one with no
/// identical file or unreadable files is kept, and the run needs the token.
#[test]
fn a_dedupe_plans_across_devices_and_runs_only_with_its_token() {
    let mut items = world();
    items.push(item("sim_device", "UDID-2", 900));
    items.push(item("sim_device", "LONE", 900));
    items.push(item("sim_device", "BROKEN", 900));
    let mut host = Fake {
        dedupes: vec![("UDID-2", "Poster/a", "UDID-1"), ("UDID-2", "MobileAsset/b", "UDID-1")],
        fail: vec!["BROKEN".into()],
        ..Fake::default()
    };
    let plan = reclaim(&items, &[], &opts(json!({"dedupe": true})), NOW, &mut host);
    let selected = plan["selected"].as_array().expect("selected");
    let ids: Vec<(&str, &str)> = selected.iter().map(|s| (s["id"].as_str().unwrap_or(""), s["action"].as_str().unwrap_or(""))).collect();
    assert_eq!(ids, [("UDID-1", "dedupe"), ("UDID-2", "dedupe")], "{plan}");
    assert_eq!((selected[0]["dedupe"]["source_of"].as_u64(), selected[0]["dedupe"]["bytes"].as_u64()), (Some(2), Some(0)));
    assert_eq!((selected[1]["dedupe"]["files"].as_u64(), selected[1]["dedupe"]["bytes"].as_u64()), (Some(2), Some(2000)));
    assert_eq!(plan["reclaimable_bytes"], 2000, "the files replaced, not the devices' sizes");
    assert!(plan["dedupe_note"].as_str().expect("note").contains("frees nothing"));
    let why = |id: &str| plan["kept"].as_array().expect("kept").iter().find(|k| k["id"] == id).map(|k| k["why"].to_string());
    assert!(why("LONE").expect("LONE").contains("no file on it is identical"), "{plan}");
    assert!(why("BROKEN").expect("BROKEN").contains("couldn't be read"), "{plan}");
    assert!(why("KEPT").is_some() && why("WATCH").is_some(), "kept and linked devices stay out");
    let token = plan["plan_token"].as_str().expect("token").to_owned();
    let r = reclaim(&items, &[], &opts(json!({"dedupe": true, "dry_run": false, "confirm": true})), NOW, &mut host);
    assert_eq!(r["executed"], false, "a rule's run takes the token");
    assert!(host.calls.is_empty(), "{:?}", host.calls);
    // Another file would be replaced now: replanned, nothing replaced.
    host.dedupes.push(("UDID-2", "uuidtext/c", "UDID-1"));
    let run = json!({"dedupe": true, "dry_run": false, "confirm": true, "plan_token": token});
    let r = reclaim(&items, &[], &opts(run.clone()), NOW, &mut host);
    assert_eq!(r["status"], "replanned");
    assert!(host.calls.is_empty(), "{:?}", host.calls);
    host.dedupes.pop();
    let r = reclaim(&items, &[], &opts(run), NOW, &mut host);
    assert_eq!(host.calls, vec!["dedupe UDID-1", "dedupe UDID-2"]);
    assert_eq!((r["done"].as_u64(), r["freed_bytes"].as_u64()), (Some(2), Some(2000)));
    assert!(r["results"].as_array().expect("results").iter().all(|x| x["status"] == "deduped"), "{r}");
    // A file left as it was is said, and the device still counts as deduped.
    let two = r["results"].as_array().expect("results").iter().find(|x| x["id"] == "UDID-2").expect("UDID-2").clone();
    assert!(two["reason"].as_str().expect("reason").contains("left as it was"), "{two}");
    // A boot that stops a device partway: `stopped`, with the bytes already replaced and why.
    host.stops.push("UDID-2");
    let token = reclaim(&items, &[], &opts(json!({"dedupe": true})), NOW, &mut host)["plan_token"].clone();
    let r = reclaim(&items, &[], &opts(json!({"dedupe": true, "dry_run": false, "confirm": true, "plan_token": token})), NOW, &mut host);
    let two = r["results"].as_array().expect("results").iter().find(|x| x["id"] == "UDID-2").expect("UDID-2").clone();
    assert_eq!((two["status"].as_str(), two["freed_bytes"].as_u64()), (Some("stopped"), Some(1000)), "{two}");
    assert!(two["reason"].as_str().expect("reason").contains("stopped after 1 of its 2 files"), "{two}");
    assert_eq!((r["done"].as_u64(), r["freed_bytes"].as_u64()), (Some(1), Some(1000)), "a stopped device isn't done; its bytes count");
}

#[test]
fn named_items_run_without_a_token_but_never_past_a_protection() {
    let items = world();
    let mut host = Fake { fail: vec!["UDID-1".into()], ..Fake::default() };
    let o = opts(json!({"items": ["stub.avd", "rec-1", "pixel", "UDID-1", "running", "KEPT", "WATCH", "img36", "gone"],
        "dry_run": false, "confirm": true}));
    let r = reclaim(&items, &[], &o, NOW, &mut host);
    // Stubs, then recordings, then devices; protected items never reach the host.
    assert_eq!(host.calls, vec!["stub stub.avd", "recording rec-1", "delete pixel", "delete UDID-1"]);
    assert_eq!(r["unknown"], json!(["gone"]));
    let status: Vec<(&str, &str)> = r["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|x| (x["id"].as_str().unwrap_or(""), x["status"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(status, vec![("stub.avd", "deleted"), ("rec-1", "deleted"), ("pixel", "deleted"), ("UDID-1", "failed")]);
    assert_eq!(r["freed_bytes"], 4096 + 5 + 3000);
    assert_eq!(r["kept"].as_array().expect("kept").len(), 4);
}

#[test]
fn created_by_selects_scratch_devices_only() {
    let items = world();
    let r = reclaim(&items, &[], &opts(json!({"created_by": "lane"})), NOW, &mut Fake::default());
    assert_eq!(r["count"], 1);
    assert_eq!(r["selected"][0]["id"], "lane-1");
}

#[test]
fn stubs_and_dangling_inis_are_found_and_only_removed_while_still_broken() {
    let root = temp("stubs");
    let home = root.join("avd");
    // A stub (an empty lock file and empty directories), directories that hold something (a real
    // AVD no .ini points at, a window-state file, snapshots), a dangling .ini and a good one.
    write(&home.join("stub.avd/multiinstance.lock"), "");
    fs::create_dir_all(home.join("stub.avd/cache/x")).expect("cache");
    write(&home.join("unregistered.avd/config.ini"), "hw.ramSize=2048\n");
    write(&home.join("window.avd/emulator-user.ini"), "window.x=0\n");
    fs::create_dir_all(home.join("snap.avd/snapshots/default_boot")).expect("snapshots");
    fs::create_dir_all(home.join("data.avd/data")).expect("data");
    // A moved AVD home: a stale `path=` (its directory gone with the old home), a good `path.rel=`.
    write(&home.join("moved.ini"), &format!("path={}\npath.rel=avd/moved.avd\n", root.join("old-home/avd/moved.avd").display()));
    write(&home.join("moved.avd/config.ini"), "hw.ramSize=2048\n");
    // On a disk that isn't mounted: can't be told, so not a stub.
    write(&home.join("ext.ini"), &format!("path={}\npath.rel=avd/ext.avd\n", root.join("Volumes/Ext/avd/ext.avd").display()));
    write(&home.join("gone.ini"), &format!("path={}\n", home.join("gone.avd").display()));
    write(&home.join("pixel.ini"), &format!("path={}\n", home.join("pixel.avd").display()));
    write(&home.join("pixel.avd/config.ini"), "hw.ramSize=2048\n");
    write(&home.join("rel.ini"), "path.rel=avd/rel.avd\n");

    assert!(model::broken_avd_dir(&avd_dir_facts(&home.join("stub.avd"))).is_some());
    for dir in ["unregistered.avd", "window.avd", "snap.avd", "data.avd", "moved.avd"] {
        assert!(model::broken_avd_dir(&avd_dir_facts(&home.join(dir))).is_none(), "{dir}");
    }
    let mut dangling = dangling_inis(&home);
    dangling.sort_by(|a, b| a.id.cmp(&b.id));
    let ids: Vec<&str> = dangling.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, vec!["gone.ini", "rel.ini"]);
    // In use is the inventory's to say (`gather` copies the AVD's running check): unknown here.
    assert!(dangling.iter().all(|i| i.broken.is_some() && i.in_use.is_none() && i.kind == Some(Kind::Device)));

    // A dangling .ini goes; once its target exists it doesn't.
    let gone = dangling[0].clone();
    assert_eq!(remove_stub(&gone).expect("removed"), gone.bytes.unwrap_or(0));
    assert!(!home.join("gone.ini").exists());
    fs::create_dir_all(home.join("rel.avd")).expect("rel");
    assert!(remove_stub(&dangling[1]).expect_err("target is back").contains("exists now"));
    // Removing re-checks with the same rule: the moved home's .ini and the unmounted one are refused.
    let ini = |id: &str| Item { source: "dangling_ini".into(), path: Some(home.join(id).display().to_string()), ..stub_of(&home, id) };
    assert!(remove_stub(&ini("moved.ini")).expect_err("present").contains("exists now"));
    assert!(remove_stub(&ini("ext.ini")).expect_err("unknown").contains("can't be told"));
    assert!(home.join("moved.ini").exists() && home.join("ext.ini").exists());
    assert!(home.join("rel.ini").exists());

    let stub = |id: &str| stub_of(&home, id);
    // A directory that holds anything isn't a stub; one outside its home is refused.
    for dir in ["unregistered.avd", "window.avd", "snap.avd", "data.avd"] {
        assert!(remove_stub(&stub(dir)).expect_err("holds something").contains("not a stub"), "{dir}");
        assert!(home.join(dir).exists());
    }
    let outside = Item { home: Some(root.display().to_string()), ..stub("stub.avd") };
    assert!(remove_stub(&outside).expect_err("outside").contains("isn't directly in"));
    remove_stub(&stub("stub.avd")).expect("stub removed");
    assert!(!home.join("stub.avd").exists() && home.join("unregistered.avd").exists() && home.join("pixel.avd").exists());
    // A symlinked stub is never followed.
    let elsewhere = root.join("elsewhere.avd");
    fs::create_dir_all(&elsewhere).expect("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, home.join("link.avd")).expect("symlink");
    assert!(remove_stub(&stub("link.avd")).is_err());
    assert!(elsewhere.exists());
    fs::remove_dir_all(root).ok();
}

fn stub_of(home: &Path, id: &str) -> Item {
    Item {
        source: "orphan_avd_dir".into(),
        id: id.into(),
        path: Some(home.join(id).display().to_string()),
        home: Some(home.display().to_string()),
        broken: Some("stub".into()),
        ..Item::default()
    }
}

/// An AVD item whose directory is `<root>/<name>.avd`, with the given snapshots (name, bytes).
fn avd_with_snapshots(root: &Path, name: &str, snaps: &[(&str, usize)]) -> Item {
    let dir = root.join(format!("{name}.avd"));
    write(&dir.join("config.ini"), "hw.lcd.width=1080\n");
    for (snap, n) in snaps {
        write(&dir.join("snapshots").join(snap).join("ram.bin"), &"x".repeat(*n));
    }
    // A stray file in snapshots/ is not a snapshot.
    if !snaps.is_empty() {
        write(&dir.join("snapshots/notes.txt"), "not a snapshot");
    }
    Item { path: Some(dir.to_string_lossy().into_owned()), home: Some(root.to_string_lossy().into_owned()), ..item("avd", name, 1_000_000) }
}

#[test]
fn an_avds_snapshots_are_listed_with_sizes_and_its_state() {
    let root = temp("snap-list");
    let mut running = avd_with_snapshots(&root, "busy", &[("quick", 100)]);
    running.in_use = Some(true);
    running.in_use_by = vec!["emulator-5554".into()];
    let mut kept = avd_with_snapshots(&root, "golden-ish", &[("a", 10)]);
    kept.kept = true;
    let none = avd_with_snapshots(&root, "plain", &[]);
    let items = vec![avd_with_snapshots(&root, "pixel", &[("default_boot", 4096), ("pre-login", 8192)]), running, kept, none];
    let snaps = avd_snapshots(&items, true);
    let ids: Vec<&str> = snaps.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["pixel/default_boot", "pixel/pre-login", "busy/quick", "golden-ish/a"], "no file, no AVD without snapshots/");
    let first = &snaps[0];
    assert_eq!((first.kind, first.platform, first.source.as_str()), (Some(Kind::Snapshot), Some(Platform::Android), "avd_snapshot"));
    assert!(first.bytes.is_some_and(|b| b >= 4096), "sized: {:?}", first.bytes);
    assert_eq!(first.depends_on.as_deref(), Some("pixel"));
    assert!(first.last_used_unix.is_some(), "its directory's time");
    assert_eq!(snaps[2].in_use, Some(true), "a running AVD's snapshot is in use");
    assert!(model::protection(&snaps[2]).is_some_and(|w| w.contains("emulator-5554")));
    assert!(snaps[3].kept && model::protection(&snaps[3]).is_some(), "a kept AVD keeps its snapshots");
    assert!(avd_snapshots(&items, false).iter().all(|i| i.bytes.is_none()), "sizes: false measures nothing");
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_rule_never_selects_a_snapshot_only_a_named_one_goes() {
    let root = temp("snap-select");
    let avd = avd_with_snapshots(&root, "pixel", &[("old", 4096), ("older", 4096)]);
    let plain = avd_snapshots(std::slice::from_ref(&avd), true);
    // Each rule's own condition holds for the snapshot, so only the snapshot gate can refuse it.
    type Tweak = fn(&mut Item);
    let cases: [(Value, Tweak); 5] = [
        (json!({"unused_days": 1}), |i| i.last_used_unix = Some(NOW - 90 * DAY)),
        (json!({"unused_days": 0, "kinds": ["snapshot"], "platform": "android"}), |i| i.last_used_unix = Some(NOW - 90 * DAY)),
        (json!({"orphaned": true}), |i| i.depends_on_installed = Some(false)),
        (json!({"created_by": "test"}), |i| i.created_by = Some("test".into())),
        (json!({"broken": true}), |i| i.broken = Some("empty".into())),
    ];
    for (rule, tweak) in cases {
        let mut items = plain.clone();
        items.iter_mut().for_each(tweak);
        // The same tweak on a golden is selected, so the rule would take the snapshot but for the gate.
        let mut golden = item("golden", "g", 10);
        golden.kind = Some(Kind::Snapshot);
        tweak(&mut golden);
        let with_golden = [items.clone(), vec![golden]].concat();
        let plan = reclaim(&with_golden, &[], &opts(rule.clone()), NOW, &mut Fake::default());
        let ids: Vec<&str> = plan["selected"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str()).collect();
        assert!(ids.contains(&"g"), "{rule}: the rule does select a golden: {ids:?}");
        assert!(ids.iter().all(|id| !id.contains('/')), "{rule}: {ids:?}");
    }
    let mut items = plain;
    items.push(avd);
    let by_name = reclaim(&items, &[], &opts(json!({"items": ["pixel/old"]})), NOW, &mut Fake::default());
    let ids: Vec<&str> = by_name["selected"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["pixel/old"], "{by_name}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_snapshot_goes_with_its_avd_and_is_not_counted_twice() {
    let root = temp("snap-twice");
    let avd = avd_with_snapshots(&root, "pixel", &[("old", 4096)]);
    let mut items = avd_snapshots(std::slice::from_ref(&avd), true);
    let snap_bytes = items[0].bytes.expect("sized");
    items.push(avd);
    let both = reclaim(&items, &[], &opts(json!({"items": ["pixel", "pixel/old"]})), NOW, &mut Fake::default());
    let ids: Vec<&str> = both["selected"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["pixel"], "{both}");
    assert_eq!(both["reclaimable_bytes"], 1_000_000, "the AVD's bytes only");
    assert_eq!((both["kept"][0]["id"].as_str(), both["kept"][0]["why"].as_str()), (Some("pixel/old"), Some("goes with its AVD pixel")));
    let alone = reclaim(&items, &[], &opts(json!({"items": ["pixel/old"]})), NOW, &mut Fake::default());
    assert_eq!(alone["reclaimable_bytes"], snap_bytes);
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_snapshot_of_an_advertised_emulator_is_never_removed() {
    let root = temp("snap-advert");
    let avd = avd_with_snapshots(&root, "pixel", &[("old", 10)]);
    let snap = avd_snapshots(std::slice::from_ref(&avd), false).remove(0);
    let running = root.join("running");
    write(
        &running.join(format!("pid_{}.ini", std::process::id())),
        &format!("port.serial=5554\nport.adb=5555\navd.name=pixel\navd.dir={}\nemulator=simee\n", root.join("pixel.avd").display()),
    );
    let err = remove_avd_snapshot_in(&snap, Some(&running)).expect_err("a -read-only boot holds no lock, but advertises");
    assert!(err.contains("running"), "{err}");
    assert!(root.join("pixel.avd/snapshots/old/ram.bin").exists());
    fs::remove_file(running.join(format!("pid_{}.ini", std::process::id()))).expect("gone");
    assert!(remove_avd_snapshot_in(&snap, Some(&running)).is_ok(), "no advertisement, no lock: it goes");
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_named_snapshot_is_removed_and_its_neighbors_stay() {
    let root = temp("snap-remove");
    let avd = avd_with_snapshots(&root, "pixel", &[("old", 4096), ("keep", 4096)]);
    let items = avd_snapshots(std::slice::from_ref(&avd), true);
    let dir = root.join("pixel.avd/snapshots");
    let rule = json!({"items": ["pixel/old"]});
    let plan = reclaim(&items, &[], &opts(rule.clone()), NOW, &mut Fake::default());
    assert!(dir.join("old").exists(), "a dry run removes nothing");
    let token = plan["plan_token"].as_str().expect("token").to_owned();
    let mut p = rule;
    p["dry_run"] = json!(false);
    p["confirm"] = json!(true);
    p["plan_token"] = json!(token);
    let done = reclaim(&items, &[], &opts(p), NOW, &mut Fake::default());
    assert_eq!(done["results"][0]["status"], "deleted", "{done}");
    assert_eq!(done["results"][0]["action"], "delete_snapshot");
    assert!(done["freed_bytes"].as_u64().is_some_and(|b| b >= 4096), "{done}");
    assert!(!dir.join("old").exists() && dir.join("keep/ram.bin").exists() && root.join("pixel.avd/config.ini").exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn removing_a_snapshot_checks_the_path_again() {
    let root = temp("snap-recheck");
    let avd = avd_with_snapshots(&root, "pixel", &[("s", 10)]);
    let mut snap = avd_snapshots(std::slice::from_ref(&avd), false).remove(0);
    snap.path = Some(root.join("pixel.avd/config.ini").to_string_lossy().into_owned());
    assert!(remove_avd_snapshot(&snap).is_err_and(|e| e.contains("snapshots")), "a file outside snapshots/");
    snap.path = Some(root.join("pixel.avd/snapshots").to_string_lossy().into_owned());
    assert!(remove_avd_snapshot(&snap).is_err(), "the snapshots directory itself isn't a snapshot");
    std::os::unix::fs::symlink(&root, root.join("pixel.avd/snapshots/link")).expect("link");
    snap.path = Some(root.join("pixel.avd/snapshots/link").to_string_lossy().into_owned());
    assert!(remove_avd_snapshot(&snap).is_err_and(|e| e.contains("plain directory")), "a symlink is never followed");
    assert!(root.join("pixel.avd/config.ini").exists() && root.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn snapshot_totals_stay_apart_from_the_grand_total() {
    let mut a = item("avd", "pixel", 1_000);
    a.path = None;
    let mut s = item("avd", "pixel/old", 400);
    (s.source, s.kind) = ("avd_snapshot".into(), Some(Kind::Snapshot));
    let v = listing(&[a, s], &[], NOW);
    assert_eq!(v["totals"]["avd_snapshot"]["bytes"], 400);
    assert_eq!(v["totals"]["device"]["bytes"], 1_000);
    assert_eq!(v["bytes"], 1_000, "the snapshot's bytes are inside its AVD's already");
}

#[test]
fn a_pinned_runtime_is_used_and_not_reclaimable_and_a_broken_pin_file_pins_all() {
    let inv = json!({"kind": "sim_runtime", "id": "iOS-18-6", "platform": "ios", "version": "18.6", "revision": "22G86"});
    let other = json!({"kind": "sim_runtime", "id": "iOS-26", "platform": "ios", "version": "26.0", "revision": "23A1"});
    let raw = [&inv, &other];
    let pins = sim_apple_tooling::project_pins::parse("runtimes = [\"ios 18.6\"]").expect("pins");
    let mut items = vec![item("sim_runtime", "iOS-18-6", 8000), item("sim_runtime", "iOS-26", 8000)];
    pin_runtimes(&mut items, &raw, &Ok(pins));
    assert!(!items[0].used_by.is_empty() && items[1].used_by.is_empty());
    assert!(model::protection(&items[0]).expect("protected").contains("tooling.toml"));
    assert_eq!(model::protection(&items[1]), None);

    let mut items = vec![item("sim_runtime", "iOS-18-6", 8000), item("sim_runtime", "iOS-26", 8000)];
    pin_runtimes(&mut items, &raw, &Err("tooling.toml (isn't valid TOML)".into()));
    assert!(items.iter().all(|i| model::protection(i).is_some()));
    let mut avd = vec![item("avd", "pixel", 1)];
    pin_runtimes(&mut avd, &raw, &Err("x".into()));
    assert!(avd[0].used_by.is_empty(), "only runtimes");
}

/// #4172: the default set's devices are listed by its path; `links` is asked of it once, with no
/// `set`, which would record it as a custom set.
#[test]
fn links_are_asked_of_the_default_set_once_and_never_by_its_path() {
    let home = Path::new("/Users/me");
    let default = "/Users/me/Library/Developer/CoreSimulator/Devices".to_owned();
    let farm = "/farm/sims".to_owned();
    let queries = link_queries(&[default.clone(), farm.clone()], Some(home));
    assert_eq!(queries, [json!({}), json!({"set": farm})]);
    assert_eq!(link_queries(&[default], Some(home)), [json!({})]);
    assert_eq!(link_queries(&[], None), [json!({})]);
}

#[test]
fn a_home_scanned_only_for_protection_has_no_stubs_removed() {
    let inv = json!({"avd_homes": [
        {"path": "/env", "sources": ["env"], "exists": true, "reference_only": false},
        {"path": "/default", "sources": ["default"], "exists": true, "reference_only": true},
        {"path": "/gone", "sources": ["registry"], "exists": false, "reference_only": false},
        {"path": "/reg", "sources": ["registry"], "exists": true},
    ]});
    assert_eq!(stub_homes(&inv), ["/env", "/reg"]);
}

/// What `recordings` asks of its session, over a store in `root`; `live` is the recording being written.
struct Recorder {
    root: std::path::PathBuf,
    live: String,
}

impl sim_api_core::Methods for Recorder {
    /// `recording`, as it answers for a take whose process died.
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        assert_eq!(method, "recording");
        let id = params["id"].as_str().expect("id");
        assert_ne!(id, self.live, "it is being written");
        let store = sim_recording::recording::RecordingStore::new(&self.root);
        store.update("pixel", id, |m| m.state = sim_recording::recording::State::Partial).map_err(|e| e.to_string())?;
        Ok(Value::Null)
    }

    fn resolve(&mut self, _params: &Value) -> Result<(Platform, String), String> {
        Err("no device".into())
    }
}

impl crate::Ctx for Recorder {
    fn android_env(&mut self) -> emu_avd::Env {
        unreachable!("recordings need no Android tools")
    }

    fn state_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn recordings_root(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.root.clone())
    }

    fn has_live_owner(&self, _: &sim_recording::recording::RecordingStore, _: &str, id: &str) -> bool {
        id == self.live
    }
}

/// #6298: a recording a client holds is protected and says by whom; released, it can go.
#[test]
fn a_held_recording_is_not_selected_and_says_whose_hold_it_is() {
    use sim_recording::recording::{Clock, Device, Origin, RecordingStore, State};
    let root = temp("held");
    let store = RecordingStore::new(root.path());
    let make = || {
        let device = Device { id: "pixel".into(), ..Device::default() };
        let made = store.create(device, Origin::default(), Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000)).expect("create");
        let id = made.manifest.id;
        let done = |m: &mut sim_recording::recording::Manifest| {
            m.state = State::Complete;
            m.keep = false;
        };
        store.update("pixel", &id, done).expect("update");
        id
    };
    let (held, live) = (make(), make());
    let hold = store.hold("pixel", &held, None, Some("web player")).expect("hold");
    store.hold("pixel", &live, None, None).expect("hold");
    let mut s = Recorder { root: root.path().to_owned(), live: live.clone() };
    let mut why = |id: &str| {
        let items = recordings(&mut s, true).expect("recordings");
        model::protection(items.iter().find(|i| i.id == id).expect("item"))
    };
    let text = why(&held).expect("protected");
    assert!(text.contains("in use by hold `web player` until 20") && !text.contains(&hold.id), "{text}");
    assert_eq!(why(&live).as_deref(), Some("in use"), "it is being written, which is what counts");
    store.release("pixel", &held, &hold.id).expect("release");
    assert_eq!(why(&held), None);
}

/// #6298: the hold on a take whose process died ends too, though nothing but `storage` or `reclaim` looks at it.
#[test]
fn a_hold_on_a_crashed_take_begins_to_run_out() {
    use sim_recording::recording::{Clock, Device, Origin, RecordingStore, State};
    let root = temp("held-crashed");
    let store = RecordingStore::new(root.path());
    let make = || {
        let device = Device { id: "pixel".into(), ..Device::default() };
        let made = store.create(device, Origin::default(), Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000)).expect("create");
        store.hold("pixel", &made.manifest.id, None, None).expect("hold");
        made.manifest.id
    };
    let (dead, live) = (make(), make());
    let items = recordings(&mut Recorder { root: root.path().to_owned(), live: live.clone() }, true).expect("recordings");
    let by = |id: &str| items.iter().find(|i| i.id == id).expect("item").in_use_by.join(", ");
    assert!(by(&dead).contains(" until 20"), "an end that comes: {}", by(&dead));
    assert_eq!(by(&live), "");
    let state = |id: &str| store.open("pixel", id).expect("open").manifest.state;
    assert_eq!((state(&dead), state(&live)), (State::Partial, State::Recording));
    assert!(store.holds("pixel", &dead).expect("holds").active[0].until_unix_ms().is_some());
    assert_eq!(store.holds("pixel", &live).expect("holds").active[0].until_unix_ms(), None);
}
