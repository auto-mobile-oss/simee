use serde_json::{Value, json};
use sim_android::wear::End;
use sim_core::form_factor::FormFactor;
use sim_core::link::{LinkKind, Role};
use sim_core::platform::Platform;
use sim_guest::wear::PairingProgress;

use super::*;
use crate::links::records::fake::FakeRecords;

fn avds() -> FakeRecords {
    FakeRecords::with(&[
        (Platform::Android, "pixel", FormFactor::Phone, true),
        (Platform::Android, "pixel2", FormFactor::Phone, true),
        (Platform::Android, "wear", FormFactor::Watch, true),
        (Platform::Android, "wear2", FormFactor::Watch, true),
    ])
}

/// `link` of a phone and a watch, as `links.rs` calls it.
fn pair(h: &mut FakeRecords, phone: &str, watch: &str) -> Result<Value, String> {
    let devs = [
        h.device(Platform::Android, phone).expect("a value").expect("a value"),
        h.device(Platform::Android, watch).expect("a value").expect("a value"),
    ];
    link(h, &devs, &[Role::Phone, Role::Watch], &json!({}))
}

fn listed(h: &mut FakeRecords) -> Vec<Value> {
    records::links(h, None, Some(LinkKind::WatchPhone), None).expect("links")
}

fn forwards_of(h: &FakeRecords, dev: &str) -> Vec<u16> {
    h.forwards.iter().filter(|(d, ..)| d == dev).map(|(_, p, _)| *p).collect()
}

#[test]
fn a_pair_is_bridged_paired_and_saved_on_both_devices() {
    let mut h = avds();
    let made = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    assert_eq!(made["kind"], "watch-phone");
    assert_eq!(made["mechanism"], "adb-forward");
    assert_eq!((made["state"].as_str(), made["reason"].as_str()), (Some("active"), Some("paired and connected")), "{made}");
    assert_eq!(made["phone_port"], 49152);
    assert_eq!(h.wear_calls, ["bridge pixel wear 49152", "handshake pixel wear"]);
    for dev in ["pixel", "wear"] {
        let copy = h.copy(Platform::Android, dev);
        assert_eq!(copy.len(), 1, "{dev} keeps the pair");
        assert_eq!(copy[0].params.phone_port, Some(49152));
        assert_eq!(copy[0].params.node.as_deref(), Some("wear-node"));
        assert_eq!(copy[0].params.companion.as_deref(), Some(sim_guest::wear::PIXEL_COMPANION));
        assert_eq!(copy[0].rev, 1);
    }
    let all = listed(&mut h);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["id"], made["id"]);
    assert_eq!(all[0]["state"], "active");
    let members: Vec<(&str, &str)> = all[0]["members"]
        .as_array()
        .expect("a value")
        .iter()
        .map(|m| (m["role"].as_str().expect("a value"), m["device"].as_str().expect("a value")))
        .collect();
    assert_eq!(members, [("phone", "pixel"), ("watch", "wear")], "phone first");
}

#[test]
fn linking_again_returns_the_pair_without_pairing_again() {
    let mut h = avds();
    let first = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    let again = pair(&mut h, "pixel", "wear").expect("again")["link"].clone();
    assert_eq!(first["id"], again["id"]);
    assert_eq!(h.wear_calls.iter().filter(|c| c.starts_with("handshake")).count(), 1, "{:?}", h.wear_calls);
    assert_eq!(h.copy(Platform::Android, "pixel")[0].rev, 1, "nothing changed, nothing written again");
}

#[test]
fn a_pair_waiting_for_consent_stays_pending_and_says_what_to_do() {
    let mut h = avds();
    h.handshake = Some(Ok((vec![PairingProgress::Started, PairingProgress::Consent], End::Consent)));
    let made = pair(&mut h, "pixel", "wear").expect("pending is not a failure")["link"].clone();
    assert_eq!(made["state"], "pending", "{made}");
    assert_eq!(made["reason"], "waiting for consent");
    assert_eq!(made["needs"], "consent on pixel");
    assert_eq!(h.copy(Platform::Android, "wear").len(), 1, "saved, so it can finish");
    // Read later, with no handshake in hand, the phone doesn't list the watch yet.
    let later = &listed(&mut h)[0];
    assert_eq!(later["state"], "pending");
    // The person consents: the phone lists the watch connected.
    h.connected.push(("pixel".into(), "wear-node".into()));
    assert_eq!(listed(&mut h)[0]["state"], "active");
}

#[test]
fn a_failed_pairing_takes_its_bridge_down_and_saves_nothing() {
    let mut h = avds();
    h.handshake = Some(Ok((vec![PairingProgress::Started, PairingProgress::Failure], End::Finished(PairingProgress::Failure))));
    let e = pair(&mut h, "pixel", "wear").expect_err("failure");
    assert!(e.contains("reported FAILURE") && e.contains("nothing was linked"), "{e}");
    assert!(h.files.is_empty() && h.forwards.is_empty() && h.reverses.is_empty(), "left as found");
    h.handshake = Some(Err("the companion isn't installed on pixel".into()));
    let e = pair(&mut h, "pixel", "wear").expect_err("handshake error");
    assert!(e.starts_with("pairing wear with pixel failed: the companion isn't installed"), "{e}");
    assert!(h.files.is_empty() && h.forwards.is_empty());
}

#[test]
fn old_play_services_and_stopped_devices_are_refused_before_anything_changes() {
    let mut h = avds();
    h.facts.insert("wear".into(), WearFacts { api: 34, play_store: false, gms: Some(1) });
    let e = pair(&mut h, "pixel", "wear").expect_err("old gms");
    assert!(e.starts_with("pixel and wear can't be paired:") && e.contains("is older than"), "{e}");
    h.dev_mut("pixel").running = false;
    let e = pair(&mut h, "pixel", "wear").expect_err("phone down");
    assert_eq!(e, "pairing needs both devices running: boot pixel first (the phone first)");
    assert!(h.wear_calls.is_empty() && h.files.is_empty() && h.forwards.is_empty());
}

#[test]
fn a_watch_has_one_phone_and_each_pair_has_its_own_port() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("first");
    let e = pair(&mut h, "pixel2", "wear").expect_err("one phone");
    assert!(e.contains("already linked to pixel") && e.contains("a watch has one phone"), "{e}");
    let second = pair(&mut h, "pixel", "wear2").expect("a phone may have several watches")["link"].clone();
    assert_eq!(second["phone_port"], 49153, "another pair's port is never reused");
    let third = pair(&mut h, "pixel2", "wear2").expect_err("wear2 is pixel's");
    assert!(third.contains("already linked to pixel"));
    assert_eq!(listed(&mut h).len(), 2);
}

#[test]
fn a_device_that_stops_leaves_the_pair_broken_until_it_boots() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.dev_mut("wear").running = false;
    let l = &listed(&mut h)[0];
    assert_eq!((l["state"].as_str(), l["reason"].as_str()), (Some("broken"), Some("wear isn't running")), "{l}");
    assert_eq!(l["needs"], "start wear");
    h.dev_mut("wear").running = true;
    assert_eq!(listed(&mut h)[0]["state"], "active");
    h.devs.retain(|d| d.id != "wear");
    let l = &listed(&mut h)[0];
    assert_eq!((l["state"].as_str(), l["reason"].as_str()), (Some("broken"), Some("wear no longer exists")), "{l}");
}

#[test]
fn a_restart_loses_the_bridge_and_the_reconciler_rebuilds_it_on_the_saved_port() {
    let mut h = avds();
    let id = pair(&mut h, "pixel", "wear").expect("pair")["link"]["id"].clone();
    // The adb server restarts: forwards and reverses are gone, the files are not.
    h.forwards.clear();
    h.reverses.clear();
    let l = &listed(&mut h)[0];
    assert_eq!(l["state"], "broken", "{l}");
    assert!(l["reason"].as_str().expect("a value").starts_with("bridge down"), "{l}");
    let said = reconcile_all(&mut h);
    assert_eq!(said, ["rebuilt the bridge of pixel and wear on host port 49152"]);
    assert_eq!(forwards_of(&h, "pixel"), [49152]);
    let l = &listed(&mut h)[0];
    assert_eq!((l["id"].clone(), l["state"].as_str()), (id, Some("active")), "{l}");
    assert!(reconcile_all(&mut h).is_empty(), "nothing to do when the bridge is up");
    assert_eq!(h.wear_calls.iter().filter(|c| c.starts_with("handshake")).count(), 1, "no companion step on a rebuild");
}

#[test]
fn a_rebuild_moves_to_a_free_port_when_the_saved_one_was_taken() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.forwards.clear();
    h.reverses.clear();
    // Another program took the pair's port while the adb server was away.
    h.forwards.push(("other".into(), 49152, 1234));
    assert_eq!(reconcile_all(&mut h), ["rebuilt the bridge of pixel and wear on host port 49153"]);
    assert_eq!(h.copy(Platform::Android, "wear")[0].params.phone_port, Some(49153));
    assert_eq!(h.copy(Platform::Android, "pixel")[0].rev, 2, "both copies were written");
    assert_eq!(listed(&mut h)[0]["state"], "active");
}

#[test]
fn only_a_boot_with_both_devices_running_rebuilds() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.forwards.clear();
    h.reverses.clear();
    h.dev_mut("pixel").running = false;
    assert!(reconcile_all(&mut h).is_empty(), "the phone first: the watch waits for it");
    h.dev_mut("pixel").running = true;
    assert_eq!(reconcile_all(&mut h).len(), 1);
}

#[test]
fn link_status_rebuilds_a_lost_bridge_and_says_so() {
    let mut h = avds();
    let id = pair(&mut h, "pixel", "wear").expect("pair")["link"]["id"].as_str().expect("a value").to_owned();
    h.forwards.clear();
    let r = records::find(&mut h, &id).expect("record");
    let out = records::status(&mut h, &r).expect("status");
    assert_eq!(out["link"]["state"], "active", "{out}");
    assert_eq!(out["rebuilt"], "rebuilt the bridge of pixel and wear on host port 49152");
    let checks: Vec<(&str, bool)> = out["checks"]
        .as_array()
        .expect("a value")
        .iter()
        .map(|c| (c["name"].as_str().expect("a value"), c["ok"].as_bool().expect("a value")))
        .collect();
    assert!(checks.contains(&("watch connected", true)) && checks.contains(&("forward pixel:49152", true)), "{checks:?}");
}

#[test]
fn unlinking_running_devices_takes_the_bridge_down_and_removes_both_copies() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    let r = records::every(&mut h).expect("a value").remove(0);
    let (unlinked, teardown) = records::unlink(&mut h, std::slice::from_ref(&r)).expect("unlink");
    assert_eq!(unlinked, [json!(r.id)]);
    assert_eq!(teardown, [json!({"id": r.id})]);
    assert!(
        h.wear_calls.last().expect("a value").starts_with(&format!("unbridge pixel wear 49152 {} []", sim_guest::wear::PIXEL_COMPANION))
    );
    assert!(h.files.is_empty() && h.forwards.is_empty() && h.reverses.is_empty());
    assert!(listed(&mut h).is_empty());
}

#[test]
fn unlinking_keeps_the_phones_companion_while_it_has_another_pair() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("first");
    pair(&mut h, "pixel", "wear2").expect("second");
    let r = records::every(&mut h).expect("a value").remove(0);
    records::unlink(&mut h, &[r]).expect("unlink");
    assert!(h.wear_calls.last().expect("a value").ends_with("[49153]"), "{:?}", h.wear_calls.last());
    assert_eq!(listed(&mut h).len(), 1);
}

#[test]
fn unlinking_with_a_stopped_phone_leaves_a_tombstone_its_boot_applies() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.dev_mut("pixel").running = false;
    let r = records::every(&mut h).expect("a value").remove(0);
    let (unlinked, teardown) = records::unlink(&mut h, std::slice::from_ref(&r)).expect("unlink");
    assert_eq!((unlinked.len(), teardown[0].get("error")), (1, None));
    assert!(h.copy(Platform::Android, "wear").is_empty(), "the running watch's copy is gone");
    let left = h.copy(Platform::Android, "pixel");
    assert_eq!(left.len(), 1, "the stopped phone's is a tombstone");
    assert!(left[0].is_tombstone() && left[0].rev == r.rev + 1);
    assert!(listed(&mut h).is_empty() && records::every(&mut h).expect("a value").is_empty(), "a tombstone is not a link");
    let pixel = h.device(Platform::Android, "pixel").expect("a value").expect("a value");
    assert!(records::of_device(&mut h, &pixel).expect("a value").is_empty());

    // Its port stays reserved until the phone boots and the tombstone is applied.
    let p2 = pair(&mut h, "pixel2", "wear2").expect("another pair")["link"].clone();
    assert_eq!(p2["phone_port"], 49153);

    h.dev_mut("pixel").running = true;
    let said = reconcile_all(&mut h);
    assert_eq!(said, [format!("took down pixel's half of the removed link {}", r.id)]);
    assert!(h.wear_calls.iter().any(|c| c.starts_with(&format!("unbridge pixel - 49152 {}", sim_guest::wear::PIXEL_COMPANION))));
    assert!(h.copy(Platform::Android, "pixel").is_empty(), "the tombstone is dropped");
    assert!(reconcile_all(&mut h).is_empty());
}

#[test]
fn a_tombstone_never_blocks_pairing_the_same_devices_again() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.dev_mut("pixel").running = false;
    let r = records::every(&mut h).expect("a value").remove(0);
    records::unlink(&mut h, std::slice::from_ref(&r)).expect("unlink");
    h.dev_mut("pixel").running = true;
    let again = pair(&mut h, "pixel", "wear").expect("again")["link"].clone();
    assert_ne!(again["id"], json!(r.id), "a new link, not the removed one");
}

#[test]
fn a_pair_survives_a_server_restart() {
    let mut h = avds();
    let made = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    // A restart keeps the files and loses everything else (the live state the guests and adb held).
    let mut after = h.restarted();
    let l = listed(&mut after);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["id"], made["id"]);
    assert_eq!(l[0]["state"], "broken", "the bridge died with the server's adb");
    reconcile_all(&mut after);
    after.connected.push(("pixel".into(), "wear-node".into()));
    after.nodes.insert("wear".into(), "wear-node".into());
    assert_eq!(listed(&mut after)[0]["state"], "active");
}

#[test]
fn two_records_naming_one_port_move_the_later_pair_on() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("first");
    pair(&mut h, "pixel", "wear2").expect("second");
    // A copy edited by hand: the second pair names the first's port.
    let second = records::every(&mut h).expect("a value").remove(1);
    let mut moved = second.clone();
    moved.params.phone_port = Some(49152);
    moved.rev += 1;
    let devs: Vec<Dev> = ["pixel", "wear2"].iter().map(|d| h.device(Platform::Android, d).expect("a value").expect("a value")).collect();
    records::save(&mut h, &moved, &devs).expect("saved");
    h.forwards.clear();
    h.reverses.clear();
    let said = reconcile_all(&mut h);
    assert!(said.iter().all(|l| l.starts_with("rebuilt the bridge")), "{said:?}");
    let ports: Vec<Option<u16>> = records::every(&mut h).expect("a value").iter().map(|r| r.params.phone_port).collect();
    assert_ne!(ports[0], ports[1], "{ports:?}");
}

#[test]
fn unlinking_holds_every_members_lock_in_one_order() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    h.held.clear();
    let r = records::every(&mut h).expect("a value").remove(0);
    records::unlink(&mut h, std::slice::from_ref(&r)).expect("unlink");
    assert_eq!(h.held, ["pixel", "wear"]);
}

#[test]
fn a_reconcile_that_lost_the_race_to_an_unlink_brings_nothing_back() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    let stale = records::every(&mut h).expect("a value").remove(0);
    // The adb server restarted, so the pair looks owed a rebuild; then an unlink took the pair away.
    h.forwards.clear();
    h.reverses.clear();
    records::unlink(&mut h, std::slice::from_ref(&stale)).expect("unlink");
    h.wear_calls.clear();
    assert_eq!(reconcile(&mut h, &stale), Ok(None));
    assert!(h.wear_calls.is_empty() && h.files.is_empty() && h.forwards.is_empty(), "{:?} {:?}", h.wear_calls, h.files);
}

#[test]
fn an_unlink_with_a_stale_record_takes_down_the_port_the_pair_moved_to() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    let stale = records::every(&mut h).expect("a value").remove(0);
    h.forwards.clear();
    h.reverses.clear();
    h.forwards.push(("other".into(), 49152, 1234));
    assert_eq!(reconcile_all(&mut h).len(), 1);
    assert_eq!(h.copy(Platform::Android, "wear")[0].params.phone_port, Some(49153));
    let (unlinked, _) = records::unlink(&mut h, std::slice::from_ref(&stale)).expect("unlink");
    assert_eq!(unlinked, [json!(stale.id)]);
    assert!(h.wear_calls.last().expect("a value").starts_with("unbridge pixel wear 49153"), "{:?}", h.wear_calls.last());
}

/// A phone without the Play Store: the account-free path's.
fn rooted(h: &mut FakeRecords, phone: &str) {
    h.facts.insert(phone.into(), WearFacts { api: 34, play_store: false, gms: Some(244_000_000) });
}

#[test]
fn a_google_apis_phone_pairs_without_a_companion() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    let made = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    assert_eq!(h.wear_calls, ["prepare pixel", "bridge pixel wear 49152", "verify pixel wear"], "no handshake");
    assert_eq!((made["state"].as_str(), made["pairing"].as_str()), (Some("active"), Some("account-free")), "{made}");
    let saved = &h.copy(Platform::Android, "wear")[0];
    assert!(saved.params.direct && saved.params.companion.is_none());
    assert_eq!((saved.params.phone_port, saved.params.node.as_deref()), (Some(49152), Some("wear-node")));
    assert_eq!(listed(&mut h)[0]["state"], "active");
}

#[test]
fn linking_an_account_free_pair_again_prepares_again_and_pairs_once() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    let first = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    let again = pair(&mut h, "pixel", "wear").expect("again")["link"].clone();
    assert_eq!(first["id"], again["id"]);
    assert_eq!(h.wear_calls.iter().filter(|c| c.starts_with("verify")).count(), 1, "{:?}", h.wear_calls);
    assert_eq!(h.copy(Platform::Android, "pixel")[0].rev, 1);
}

#[test]
fn a_phone_that_cannot_serve_says_why_and_the_companion_path_says_what_it_lacks() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    h.direct_facts.insert(
        "pixel".into(),
        sim_guest::wear_direct::Facts { play_store: false, gms: true, root: false, sqlite: true, wearable_module: true },
    );
    let e = pair(&mut h, "pixel", "wear").expect_err("no root, no Play Store");
    assert!(e.contains("no Google Play Store") && e.contains("without a companion: pixel gives no root"), "{e}");
    assert!(h.wear_calls.is_empty() && h.files.is_empty(), "nothing was started or saved");
}

#[test]
fn a_phone_with_the_play_store_pairs_through_the_companion_as_before() {
    let mut h = avds();
    pair(&mut h, "pixel", "wear").expect("pair");
    assert_eq!(h.wear_calls, ["bridge pixel wear 49152", "handshake pixel wear"]);
    assert!(!h.copy(Platform::Android, "pixel")[0].params.direct);
}

#[test]
fn an_account_free_pair_that_does_not_connect_is_taken_down_and_not_saved() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    h.direct_fail = Some("pixel lists 0 peer(s)".into());
    let e = pair(&mut h, "pixel", "wear").expect_err("never connects");
    assert!(e.contains("without a companion failed: pixel lists 0 peer(s)"), "{e}");
    let n = h.wear_calls.len();
    assert!(h.wear_calls[n - 2].starts_with("unbridge pixel wear 49152"), "{:?}", h.wear_calls);
    assert!(h.files.is_empty() && h.forwards.is_empty() && h.reverses.is_empty());
    // The row this call wrote has no record that owns it: it goes.
    assert!(h.wear_calls.iter().any(|c| c == "remove pixel"), "{:?}", h.wear_calls);
    assert!(!h.serving.contains(&"pixel".to_owned()));
}

#[test]
fn a_failed_verify_leaves_the_row_another_watch_serves_through() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    pair(&mut h, "pixel", "wear").expect("first");
    h.direct_fail = Some("never".into());
    pair(&mut h, "pixel", "wear2").expect_err("second never connects");
    assert!(!h.wear_calls.iter().any(|c| c.starts_with("remove")), "{:?}", h.wear_calls);
    assert!(h.serving.contains(&"pixel".to_owned()));
}

#[test]
fn a_phone_that_cannot_be_prepared_leaves_no_bridge() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    h.prepare_fail = Some("the connection table can't be read".into());
    let e = pair(&mut h, "pixel", "wear").expect_err("no serving");
    assert!(e.contains("making pixel serve wear without a companion failed: the connection table can't be read"), "{e}");
    assert!(h.wear_calls.is_empty() && h.files.is_empty() && h.forwards.is_empty() && h.reverses.is_empty());
}

#[test]
fn unlinking_the_last_account_free_pair_takes_the_serving_away_and_not_before() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    pair(&mut h, "pixel", "wear").expect("first");
    pair(&mut h, "pixel", "wear2").expect("second");
    let all = records::every(&mut h).expect("a value");
    records::unlink(&mut h, &all[..1]).expect("unlink the first");
    assert!(!h.wear_calls.iter().any(|c| c.starts_with("remove")), "the second watch still needs the row: {:?}", h.wear_calls);
    assert_eq!(h.serving, ["pixel"]);
    let rest = records::every(&mut h).expect("a value");
    records::unlink(&mut h, &rest).expect("unlink the last");
    assert_eq!(h.wear_calls.last().map(String::as_str), Some("remove pixel"));
    assert!(h.serving.is_empty() && listed(&mut h).is_empty());
    // No companion's data to clear: the unbridge names the older companion, which has none to clear.
    assert!(h.wear_calls.iter().any(|c| c.starts_with("unbridge") && c.contains(sim_guest::wear::LEGACY_COMPANION)));
}

#[test]
fn unlinking_with_a_stopped_phone_removes_the_serving_when_it_boots() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    pair(&mut h, "pixel", "wear").expect("pair");
    h.dev_mut("pixel").running = false;
    let r = records::every(&mut h).expect("a value").remove(0);
    records::unlink(&mut h, std::slice::from_ref(&r)).expect("unlink");
    assert_eq!(h.serving, ["pixel"], "a stopped phone keeps its row until it boots");
    h.dev_mut("pixel").running = true;
    reconcile_all(&mut h);
    assert!(h.serving.is_empty());
    assert!(h.copy(Platform::Android, "pixel").is_empty());
}

#[test]
fn an_account_free_pairs_status_has_no_companion_check_and_is_rebuilt_after_a_reboot() {
    let mut h = avds();
    rooted(&mut h, "pixel");
    let made = pair(&mut h, "pixel", "wear").expect("pair")["link"].clone();
    h.forwards.clear();
    let r = records::find(&mut h, made["id"].as_str().expect("a value")).expect("record");
    let out = status(&mut h, &r).expect("status");
    assert!(out["rebuilt"].as_str().is_some_and(|m| m.contains("rebuilt the bridge")), "{out}");
    let names: Vec<&str> = out["checks"].as_array().expect("a value").iter().map(|c| c["name"].as_str().expect("a value")).collect();
    assert!(!names.contains(&"companion installed") && names.contains(&"watch connected"), "{names:?}");
    assert!(!h.wear_calls.iter().any(|c| c.starts_with("prepare") && c != "prepare pixel"));
    assert_eq!(h.wear_calls.iter().filter(|c| c.starts_with("prepare")).count(), 1, "no re-root on a rebuild");
}

fn play_phone(companion_installed: bool, debug_boot: Result<(), String>) -> sim_guest::wear_direct::PlayFacts {
    sim_guest::wear_direct::PlayFacts { companion_installed, gms: true, wearable_module: true, serving: false, debug_boot }
}

#[test]
fn a_play_phone_without_the_companion_is_set_up_in_one_debug_boot_and_paired_account_free() {
    let mut h = avds();
    h.play_facts.insert("pixel".into(), play_phone(false, Ok(())));
    let out = pair(&mut h, "pixel", "wear").expect("pair");
    assert_eq!(out["link"]["state"], "active", "{out}");
    assert!(out["note"].as_str().is_some_and(|n| n.contains("one debug boot")), "{out}");
    // The setup comes before the bridge: its reboots take the phone's forwards down.
    assert_eq!(h.wear_calls, ["debug-boot pixel", "play-prepare pixel", "bridge pixel wear 49152", "verify pixel wear"]);
    let copy = h.copy(Platform::Android, "pixel");
    assert!(copy[0].params.direct && copy[0].params.companion.is_none());
    // A second watch on the same phone needs no second debug boot, and says nothing of one.
    let again = pair(&mut h, "pixel", "wear2").expect("second watch");
    assert!(again.get("note").is_none(), "{again}");
    assert_eq!(h.wear_calls.iter().filter(|c| c.starts_with("debug-boot")).count(), 1, "{:?}", h.wear_calls);
}

#[test]
fn a_play_phones_debug_boot_rebuilds_the_bridges_of_its_other_watches() {
    let mut h = avds();
    // The first watch pairs through its companion; the second has none on the phone.
    h.play_facts.insert("pixel".into(), play_phone(true, Ok(())));
    pair(&mut h, "pixel", "wear").expect("first watch");
    assert_eq!(forwards_of(&h, "pixel"), [49152]);
    h.play_facts.insert("pixel".into(), play_phone(false, Ok(())));
    let out = pair(&mut h, "pixel", "wear2").expect("second watch");
    assert!(out["note"].as_str().is_some_and(|n| n.contains("one debug boot")), "{out}");
    assert_eq!(out["rebuilt"], json!(["rebuilt the bridge of pixel and wear on host port 49152"]), "{out}");
    let mut ports = forwards_of(&h, "pixel");
    ports.sort_unstable();
    assert_eq!(ports, [49152, 49153], "both watches' bridges are up after the reboot");
    assert!(listed(&mut h).iter().all(|l| l["state"] == "active"), "{:?}", listed(&mut h));
}

#[test]
fn a_play_phone_with_the_companion_pairs_through_it_as_before() {
    let mut h = avds();
    h.play_facts.insert("pixel".into(), play_phone(true, Ok(())));
    let out = pair(&mut h, "pixel", "wear").expect("pair");
    assert!(out.get("note").is_none());
    assert_eq!(h.wear_calls, ["bridge pixel wear 49152", "handshake pixel wear"]);
}

#[test]
fn a_play_phone_that_cannot_be_debug_booted_is_refused_before_anything_changes() {
    let mut h = avds();
    let why = "-debug-boot needs the userdebug google_apis image ... Get it with: emu -provision 36 -tag google_apis -abi arm64-v8a";
    h.play_facts.insert("pixel".into(), play_phone(false, Err(why.into())));
    let err = pair(&mut h, "pixel", "wear").expect_err("no image");
    assert!(err.contains("no companion app") && err.contains("emu -provision 36 -tag google_apis"), "{err}");
    assert!(h.wear_calls.is_empty(), "{:?}", h.wear_calls);
    assert!(h.copy(Platform::Android, "pixel").is_empty());
}

#[test]
fn a_failed_play_setup_links_nothing() {
    let mut h = avds();
    h.play_facts.insert("pixel".into(), play_phone(false, Ok(())));
    h.prepare_fail = Some("setting emulator-5554 up during its debug boot: `adb root` didn't give root".into());
    let err = pair(&mut h, "pixel", "wear").expect_err("setup fails");
    assert!(err.contains("without a companion failed") && err.contains("adb root"), "{err}");
    assert!(h.wear_calls.iter().all(|c| !c.starts_with("bridge")), "{:?}", h.wear_calls);
    assert!(h.copy(Platform::Android, "pixel").is_empty());
}
