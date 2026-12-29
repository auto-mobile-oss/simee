//! The camera methods, through a [`TestCtx`] standing in for the method table. `boot` and the
//! table's schemas are `simee-api`'s own tests (`camera_tests.rs`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sim_camera::Authorization;

use super::{Env, Feeds, LiveFeed, Process};
use crate::testing::{FakeFeed, Fixture, Ios, PROCESS, SHAPER, TestCtx as Session, UDID, camera, run, short_socket};

#[test]
fn sources_list_host_cameras_with_the_virtual_flag_synthetics_and_the_permission() {
    let f = Fixture::new("sources");
    let mut s = f.session();
    let all = run(&mut s, "camera_sources", json!({})).expect("sources");
    assert_eq!(all["permission"], json!({"status": "authorized", "fix": null, "action": "none", "responsible": null}));
    let sources: Vec<&str> = all["sources"].as_array().expect("list").iter().map(|r| r["source"].as_str().expect("id")).collect();
    assert_eq!(sources[..3], ["webcam:FACETIME-1", "webcam:OBS-VCAM", "webcam:CAMO-1"]);
    assert!(sources.contains(&"pattern:testcard") && sources.contains(&"qr:hello"));
    assert_eq!(all["sources"][1]["virtual"], true);
    assert_eq!(all["sources"][0]["virtual"], false);
    let virt = run(&mut s, "camera_sources", json!({"kind": "virtual"})).expect("virtual");
    assert_eq!(virt["sources"].as_array().map(Vec::len), Some(2));
    let synth = run(&mut s, "camera_sources", json!({"kind": "synthetic"})).expect("synthetic");
    assert!(synth["sources"].as_array().expect("list").iter().all(|r| r["kind"] == "synthetic"));
    assert!(run(&mut s, "camera_sources", json!({"kind": "webcams"})).expect_err("kind").contains("unknown kind `webcams`: host"));
    // A missing permission is reported, with its fix, and listing still works (it never prompts).
    *f.host.permission.lock().expect("p") = Authorization::NotDetermined;
    let all = run(&mut s, "camera_sources", json!({})).expect("sources");
    assert_eq!(all["permission"]["status"], "not-determined");
    assert!(all["permission"]["fix"].as_str().expect("fix").contains("restart the simee server"));
    assert_eq!(all["permission"]["action"], "none", "a process without a usage description can't ask");
    *f.host.permission.lock().expect("p") = Authorization::Denied;
    let all = run(&mut s, "camera_sources", json!({})).expect("sources");
    assert_eq!(all["permission"]["action"], "open-settings");
}

#[test]
fn a_shut_down_device_saves_the_link_for_its_boot_and_it_survives_a_restart() {
    let f = Fixture::new("saved");
    let mut s = f.session();
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:hello"})).expect("link");
    assert_eq!(r["applied"], "at_boot");
    assert_eq!(r["links"], json!([{"device": "phone", "platform": "android", "facing": "back", "source": "qr:hello", "state": "saved"}]));
    // Part of a camera's name finds it; it is saved by its stable id.
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "obs"})).expect("obs");
    assert_eq!(r["name"], "OBS Virtual Camera");
    assert_eq!(f.saved(), "back=qr:hello\nfront=webcam:OBS-VCAM\n");
    drop(s);
    // A new server process reads the same links back from the device's state.
    let mut s = f.session();
    let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
    assert_eq!(rows[1]["source"], "webcam:OBS-VCAM");
    assert_eq!(rows[1]["name"], "OBS Virtual Camera");
    assert_eq!(rows[1]["state"], "saved");
    assert_eq!(run(&mut s, "camera_links", json!({})).expect("all"), rows, "every device's links");
    // Swap, then unlink one and both.
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "emulated"})).expect("swap");
    assert_eq!(f.saved(), "back=pattern:testcard\nfront=pattern:testcard\n");
    let r = run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink front");
    assert_eq!(r["unlinked"], json!(["front"]));
    assert_eq!(f.saved(), "back=pattern:testcard\n");
    run(&mut s, "camera_unlink", json!({"device": "phone"})).expect("unlink both");
    assert_eq!(f.saved(), "", "no links: no file");
    assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links"), json!([]));
}

#[test]
fn a_running_device_relinks_live_through_the_console() {
    let f = Fixture::new("live");
    let emulator = f.running();
    let mut s = f.session();
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:hello"})).expect("link");
    assert_eq!(r["applied"], "live");
    assert_eq!(r["links"][0]["state"], "linked");
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "camo"})).expect("swap");
    run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "back"})).expect("unlink");
    let console: Vec<String> = emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
    // Unlinked, the back camera goes back to the AVD's own: a new AVD has no hw.camera keys, so
    // stock's default, the test card.
    assert_eq!(
        console,
        [
            "camera link back qr:hello",
            "camera link back webcam:CAMO-1",
            "camera link front webcam:CAMO-1",
            "camera link back pattern:testcard"
        ]
    );
    assert_eq!(f.saved(), "front=webcam:CAMO-1\n");
}

fn set_avd_cameras(f: &Fixture, back: &str, front: &str) {
    let path = f.root.join("avd/phone.avd/config.ini");
    let mut text = std::fs::read_to_string(&path).expect("config.ini");
    text.push_str(&format!("\nhw.camera.back={back}\nhw.camera.front={front}\n"));
    std::fs::write(&path, text).expect("config.ini");
}

#[test]
fn an_avd_camera_without_its_key_is_stocks_default_and_none_stays_off() {
    use super::avd_camera;
    assert_eq!((avd_camera(None, "back"), avd_camera(None, "front")), ("emulated".to_owned(), "none".to_owned()));
    assert_eq!(avd_camera(Some("none"), "back"), "none");
    assert_eq!(avd_camera(Some(" "), "back"), "none");
    assert_eq!(avd_camera(Some("virtualscene"), "front"), "emulated");
    assert_eq!(avd_camera(Some("webcam0"), "back"), "emulated");
    assert_eq!(avd_camera(Some("webcam:obs"), "back"), "webcam:obs");
}

#[test]
fn an_avd_without_camera_keys_lists_its_default_back_camera_as_no_link_and_unlink_restores_it() {
    let f = Fixture::new("nokeys");
    let emulator = f.running();
    // emu gives a keyless AVD the test card on the back camera and none on the front.
    *emulator.cameras.lock().expect("cameras") = vec![("back".into(), "pattern:testcard".into()), ("front".into(), "none".into())];
    let mut s = f.session();
    assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links"), json!([]), "the AVD default is not a link");
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "qr:hello"})).expect("link");
    let r = run(&mut s, "camera_unlink", json!({"device": "phone"})).expect("unlink");
    assert_eq!(r["now"], json!([{"facing": "back", "source": "emulated"}, {"facing": "front", "source": "none"}]));
    let cams = emulator.cameras.lock().expect("cameras").clone();
    assert_eq!(cams, vec![("back".to_owned(), "pattern:testcard".to_owned()), ("front".to_owned(), "none".to_owned())]);
    assert_eq!(r["links"], json!([]));
}

#[test]
fn sources_say_whether_each_platform_is_ready() {
    let f = Fixture::new("ready");
    let mut s = f.session();
    let all = run(&mut s, "camera_sources", json!({})).expect("sources");
    assert_eq!(all["ready"]["android"], json!({"ready": true}));
    assert_eq!(all["ready"]["ios"]["ready"], json!(false));
    assert!(all["ready"]["ios"]["error"].as_str().is_some_and(|e| e.contains("shim")), "{all}");
}

#[test]
fn the_avds_own_default_cameras_are_not_listed_as_links() {
    let f = Fixture::new("defaults");
    set_avd_cameras(&f, "virtualscene", "emulated");
    let emulator = f.running();
    // emu maps both stock values to the test card at boot, and `camera list` says so.
    *emulator.cameras.lock().expect("cameras") =
        vec![("back".into(), "pattern:testcard".into()), ("front".into(), "pattern:testcard".into())];
    let mut s = f.session();
    assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links"), json!([]), "nobody linked these");
    // A link made from the console only is still shown.
    emulator.cameras.lock().expect("cameras")[0].1 = "qr:console".into();
    let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
    assert_eq!((rows.as_array().map(Vec::len), rows[0]["state"].clone()), (Some(1), json!("unsaved")));
    // A saved link shows, and after the unlink the camera is on its default again: no row.
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "solid:red"})).expect("link");
    let r = run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink");
    assert_eq!(r["now"], json!([{"facing": "front", "source": "emulated"}]));
    assert_eq!(r["links"].as_array().map(Vec::len), Some(1), "only the console-linked back camera: {}", r["links"]);
    assert_eq!(r["links"][0]["facing"], "back");
}

#[test]
fn a_source_whose_whitespace_the_console_would_change_is_refused() {
    let f = Fixture::new("whitespace");
    let emulator = f.running();
    let mut s = f.session();
    for source in ["qr:a  b", "text:a\tb", "qr:a\u{a0}b", "text:a\u{7}b"] {
        let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": source})).expect_err(source);
        assert!(err.contains("whitespace") || err.contains("control"), "{source:?}: {err}");
    }
    assert_eq!(f.saved(), "");
    assert!(emulator.console.lock().expect("console").iter().all(|c| !c.starts_with("camera link")), "nothing reached the console");
    // A single space is kept as it is, live and at boot.
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:a b"})).expect("single space");
    assert_eq!(f.saved(), "back=qr:a b\n");
    assert_eq!(emulator.cameras.lock().expect("cameras")[0].1, "qr:a b");
}

#[test]
fn both_rolls_the_back_camera_back_when_the_front_relink_fails() {
    let f = Fixture::new("both-fails");
    let emulator = f.running();
    *emulator.cameras.lock().expect("cameras") = vec![("back".into(), "qr:old".into()), ("front".into(), "solid:red".into())];
    *emulator.camera_link_fails.lock().expect("fails") = Some("front".into());
    let mut s = f.session();
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:old"})).expect("saved back");
    assert_eq!(f.saved(), "back=qr:old\n");
    let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "qr:new"})).expect_err("front fails");
    assert!(err.contains("camera link front qr:new") && err.contains("back camera was put back on qr:old"), "{err}");
    assert_eq!(f.saved(), "back=qr:old\n", "nothing new was saved");
    let live = emulator.cameras.lock().expect("cameras").clone();
    assert!(live.contains(&("back".into(), "qr:old".into())), "the back camera is on its previous source: {live:?}");
    let console: Vec<String> = emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
    assert_eq!(
        console[1..],
        ["camera link back qr:new", "camera link front qr:new", "camera link back qr:old"],
        "back, front (fails), back restored"
    );
    // Both succeeding still links and saves both.
    *emulator.camera_link_fails.lock().expect("fails") = None;
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "qr:new"})).expect("both");
    assert_eq!(f.saved(), "back=qr:new\nfront=qr:new\n");
}

#[test]
fn errors_name_the_fix() {
    let f = Fixture::new("errors");
    let mut s = f.session();
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    let err = link(&mut s, "camera").expect_err("ambiguous");
    assert!(err.contains("matches more than one camera") && err.contains("OBS Virtual Camera (OBS-VCAM)"), "{err}");
    let err = link(&mut s, "brio").expect_err("absent");
    assert!(err.contains("no camera matches \"brio\"") && err.contains("pattern:testcard"), "{err}");
    let err = link(&mut s, "image:photo.jpg").expect_err("relative");
    assert!(err.contains("absolute path"), "{err}");
    let err = link(&mut s, "solid:nope").expect_err("color");
    assert!(!err.is_empty());
    assert!(run(&mut s, "camera_link", json!({"device": "phone", "facing": "side", "source": "qr:x"})).is_err());
    *f.host.permission.lock().expect("p") = Authorization::Denied;
    let err = link(&mut s, "obs").expect_err("denied");
    assert!(err.contains("camera permission is denied") && err.contains("System Settings"), "{err}");
    link(&mut s, "qr:no permission needed").expect("synthetic sources need none");
    assert_eq!(f.saved(), "back=qr:no permission needed\n", "only the good link was saved");
}

#[test]
fn an_unplugged_camera_is_source_missing() {
    let f = Fixture::new("missing");
    let mut s = f.session();
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "obs"})).expect("link");
    f.host.cameras.lock().expect("cameras").retain(|c| c.id != "OBS-VCAM");
    let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
    assert_eq!(rows[0]["state"], "source missing");
    assert!(rows[0]["fix"].as_str().expect("fix").contains("test card"));
    f.host.cameras.lock().expect("cameras").push(camera("OBS-VCAM", "OBS Virtual Camera", true));
    assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links")[0]["state"], "saved");
}

#[test]
fn an_ios_link_serves_a_feed_injects_the_shim_relinks_live_and_unlinks() {
    let ios = Ios::new("live", true);
    // The network shaper is injected already: the camera joins it.
    ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), SHAPER.into());
    let mut s = ios.session(ios.env(true, false, true));
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"})).expect("link");
    assert_eq!(r["applied"], "live");
    let note = r["note"].as_str().expect("note");
    assert!(note.contains("relaunched") && note.contains("simee privacy"), "{note}");
    let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
    assert_eq!(ios.take_log(), [format!("serve qr:hello on {back}"), format!("serve qr:hello on {front}")]);
    let dyld = format!("{SHAPER}:{}", ios.staged().display());
    assert!(ios.staged().is_file() && ios.staged().with_file_name("libsimee-camera-hooks.dylib").is_file());
    assert!(ios.staged().starts_with(ios.sim.target.lock().expect("target").data_dir.join("simee")));
    assert_eq!(
        ios.take_calls(),
        [format!("setenv DYLD_INSERT_LIBRARIES {dyld} SIMEE_CAMERA_SOCKET {back} SIMEE_CAMERA_SOCKET_FRONT {front}")]
    );
    assert_eq!(ios.saved(), "back=qr:hello\nfront=qr:hello\n");
    let rows = r["links"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        json!({"device": UDID, "platform": "ios", "facing": "back", "source": "qr:hello", "live": "qr:hello", "state": "linked"})
    );

    // A relink moves the running feed: no new feed, no launchctl, no relaunch note.
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "emulated"})).expect("relink");
    assert_eq!(ios.take_log(), ["relink pattern:testcard", "relink pattern:testcard"]);
    assert!(ios.take_calls().is_empty());
    assert!(r.get("note").is_none(), "{r}");
    assert_eq!(ios.saved(), "back=pattern:testcard\nfront=pattern:testcard\n");

    // The device was erased under the feeds (their sockets are gone): the next link starts them anew.
    std::fs::remove_file(&back).expect("socket");
    std::fs::remove_file(&front).expect("socket");
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "solid:red"})).expect("after erase");
    let log = ios.take_log();
    assert_eq!(log, ["stop".to_owned(), format!("serve solid:red on {back}"), "stop".to_owned(), format!("serve solid:red on {front}")]);

    // Unlinking one camera leaves the other: its feed runs on, the shim stays, the front is gone.
    let r = run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "front"})).expect("unlink front");
    assert_eq!(r["unlinked"], json!(["front"]));
    assert_eq!(r["now"], json!([{"facing": "front", "source": "none"}]));
    assert_eq!(r["links"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["links"][0]["state"], "linked");
    assert_eq!(ios.take_log(), ["stop"]);
    assert_eq!(
        ios.take_calls(),
        [format!("setenv DYLD_INSERT_LIBRARIES {dyld} SIMEE_CAMERA_SOCKET {back} SIMEE_CAMERA_SOCKET_FRONT none")]
    );
    assert_eq!(ios.saved(), "back=solid:red\n");

    // Unlinking the last one takes the shim out; the shaper stays inserted.
    let r = run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
    assert_eq!(r["unlinked"], json!(["back"]));
    assert_eq!(ios.take_log(), ["stop"]);
    assert_eq!(
        ios.take_calls(),
        [
            format!("setenv DYLD_INSERT_LIBRARIES {SHAPER}"),
            "unsetenv SIMEE_CAMERA_SOCKET".to_owned(),
            "unsetenv SIMEE_CAMERA_SOCKET_FRONT".to_owned()
        ]
    );
    assert_eq!((ios.launchd("DYLD_INSERT_LIBRARIES"), ios.launchd("SIMEE_CAMERA_SOCKET")), (Some(SHAPER.into()), None));
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), None);
    assert_eq!(ios.saved(), "");
    assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links"), json!([]));

    // `none` turns the camera off: no feed, no injection, saved as off.
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "none"})).expect("none");
    assert_eq!(r["links"][0]["state"], "off");
    assert!(ios.take_log().is_empty());
    assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(SHAPER.into()));
}

/// #691: the back and front cameras link to different sources, each on its own feed, and a
/// camera without a link is named `none` to the shim, which leaves it out.
#[test]
fn an_ios_devices_back_and_front_cameras_link_independently() {
    let ios = Ios::new("faces", true);
    let mut s = ios.session(ios.env(true, false, true));
    let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "emulated"})).expect("back");
    assert!(r["note"].as_str().is_some_and(|n| !n.contains("both")), "{r}");
    assert_eq!(ios.take_log(), [format!("serve pattern:testcard on {back}")], "the front has no feed");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), Some(back.clone()));
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT").as_deref(), Some("none"), "no front camera");
    assert_eq!(ios.saved(), "back=pattern:testcard\n");
    assert_eq!(r["links"].as_array().map(Vec::len), Some(1));

    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:hello"})).expect("front");
    assert_eq!(ios.take_log(), [format!("serve qr:hello on {front}")], "the back's feed runs on untouched");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), Some(back.clone()));
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));
    assert_eq!(ios.saved(), "back=pattern:testcard\nfront=qr:hello\n");
    let rows = r["links"].as_array().expect("rows");
    let row = |facing: &str| rows.iter().find(|r| r["facing"] == facing).cloned().expect("row");
    assert_eq!((row("back")["live"].clone(), row("back")["state"].clone()), (json!("pattern:testcard"), json!("linked")));
    assert_eq!((row("front")["live"].clone(), row("front")["state"].clone()), (json!("qr:hello"), json!("linked")));

    ios.take_calls();
    // Relinking the front moves only its feed: the environment already names both.
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "solid:blue"})).expect("relink");
    assert_eq!(ios.take_log(), ["relink solid:blue"]);
    let calls = ios.take_calls();
    assert!(calls.is_empty(), "no launchctl: {calls:?}");
    assert!(r.get("note").is_none(), "{r}");

    // Turning the back off keeps the front: the back's feed stops and the shim leaves it out.
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect("back off");
    assert_eq!(ios.take_log(), ["stop"]);
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET").as_deref(), Some("none"));
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));
    assert_eq!(ios.saved(), "back=none\nfront=solid:blue\n");

    // A shutdown stops both cameras' feeds.
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:b"})).expect("back again");
    ios.take_log();
    for facing in ["back", "front"] {
        assert!(ios.feeds.stop(&super::ios_key(UDID, facing)), "{facing} served");
    }
}

#[test]
fn a_saved_ios_link_is_reapplied_when_the_device_boots() {
    let ios = Ios::new("boot", false);
    let mut s = ios.session(ios.env(true, false, true));
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "obs"})).expect("link");
    assert_eq!((r["applied"].clone(), r["name"].clone()), (json!("at_boot"), json!("OBS Virtual Camera")));
    assert!(ios.take_log().is_empty() && ios.take_calls().is_empty(), "nothing runs for a shut-down device");
    drop(s);
    // A server restart: the link is read back from the device's data directory.
    let mut s = ios.session(ios.env(true, false, true));
    let rows = run(&mut s, "camera_links", json!({})).expect("every device");
    let ios_rows: Vec<&Value> = rows.as_array().expect("rows").iter().filter(|r| r["platform"] == "ios").collect();
    assert_eq!(ios_rows.len(), 2);
    assert_eq!((ios_rows[0]["state"].clone(), ios_rows[0]["name"].clone()), (json!("saved"), json!("OBS Virtual Camera")));

    // The device boots: on a server, the feed starts and the shim is injected.
    ios.sim.target.lock().expect("target").booted = true;
    let env = ios.env(true, false, true);
    let mut sim = ios.sim.clone();
    let r = super::reapply(&mut sim, &env, UDID).expect("reapply").expect("a saved link");
    assert_eq!(r["injected"], true);
    let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
    assert_eq!(ios.take_log(), [format!("serve webcam:OBS-VCAM on {back}"), format!("serve webcam:OBS-VCAM on {front}")]);
    assert_eq!((ios.launchd("SIMEE_CAMERA_SOCKET"), ios.launchd("SIMEE_CAMERA_SOCKET_FRONT")), (Some(back), Some(front)));
    assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "linked");
    // Booted again (a `boot` of a booted device): the same feeds, nothing to inject.
    let r = super::reapply(&mut sim, &env, UDID).expect("again").expect("link");
    assert_eq!(r["injected"], false);
    assert_eq!(ios.take_log(), ["relink webcam:OBS-VCAM", "relink webcam:OBS-VCAM"]);

    // A boot outside a server hands the link to a running one, or says it needs one.
    let r = super::reapply(&mut sim, &ios.env(false, true, true), UDID).expect("forwarded").expect("link");
    assert_eq!(r, json!({"forwarded": "camera_link"}));
    let forwarded = ios.forwarded.lock().expect("forwarded").clone();
    assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": UDID, "facing": "both", "source": "webcam:OBS-VCAM"}))]);
    let err = super::reapply(&mut sim, &ios.env(false, false, true), UDID).expect_err("no server");
    assert!(err.contains("simee serve"), "{err}");
    // Two sources: one call per camera, each with its own.
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:front"})).expect("front");
    ios.forwarded.lock().expect("forwarded").clear();
    let r = super::reapply(&mut sim, &ios.env(false, true, true), UDID).expect("forwarded").expect("links");
    assert_eq!(r.as_array().map(Vec::len), Some(2), "{r}");
    let forwarded: Vec<Value> = ios.forwarded.lock().expect("forwarded").iter().map(|(_, p)| p.clone()).collect();
    assert_eq!(
        forwarded,
        [
            json!({"device": UDID, "facing": "back", "source": "webcam:OBS-VCAM"}),
            json!({"device": UDID, "facing": "front", "source": "qr:front"})
        ]
    );
    // A device with no saved link: nothing to do.
    run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
    assert_eq!(super::reapply(&mut sim, &env, UDID), Ok(None));
}

#[test]
fn a_booted_ios_link_outside_a_server_goes_to_the_server_or_needs_one() {
    let ios = Ios::new("client", true);
    // No server: refused, and nothing changes.
    let mut s = ios.session(ios.env(false, false, true));
    let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:x"})).expect_err("no server");
    assert!(err.contains("start `simee serve`") && err.contains("nothing was linked or saved"), "{err}");
    assert!(ios.take_log().is_empty() && ios.take_calls().is_empty());
    assert_eq!(ios.saved(), "");
    // A running server of this build gets the call, with the device by its UDID.
    let mut s = ios.session(ios.env(false, true, true));
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:x"})).expect("forwarded");
    assert_eq!(r, json!({"forwarded": "camera_link"}));
    let forwarded = ios.forwarded.lock().expect("forwarded").clone();
    assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": UDID, "facing": "back", "source": "qr:x"}))]);
    assert_eq!(ios.saved(), "", "the server saves it");
    // A shut-down device's link is only saved, so it needs no server; the note says the boot will.
    ios.sim.target.lock().expect("target").booted = false;
    let mut s = ios.session(ios.env(false, false, true));
    let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"})).expect("saved");
    assert!(r["note"].as_str().expect("note").contains("`simee serve` running when it boots"), "{r}");
    assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n");
    // Unlinking a booted device with no server takes the shim out of its environment itself.
    ios.sim.target.lock().expect("target").booted = true;
    ios.sim.env.lock().expect("env").insert("SIMEE_CAMERA_SOCKET".into(), ios.socket());
    run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
    assert_eq!(ios.take_calls(), ["unsetenv SIMEE_CAMERA_SOCKET"]);
    assert_eq!(ios.saved(), "");
}

#[test]
fn a_missing_shim_names_the_build_command() {
    let ios = Ios::new("shim", true);
    let mut s = ios.session(ios.env(true, false, false));
    let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"})).expect_err("no shim");
    assert!(err.contains("shims/ios-camera/build.sh"), "{err}");
    assert!(ios.take_log().is_empty() && ios.take_calls().is_empty());
    assert_eq!(ios.saved(), "");
    // Turning the camera off needs no shim.
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "none"})).expect("off");

    // Where the shim is looked for: beside the executable, one directory up (target/ios-camera
    // for target/release/simee), or the path SIMEE_CAMERA_SHIM gives; its hooks must be beside it.
    let root = ios.f.root.join("find");
    let exe = root.join("target/release/simee");
    let err = super::find_shim(None, Some(exe.clone())).expect_err("not built");
    assert!(err.contains("shims/ios-camera/build.sh") && err.contains("SIMEE_CAMERA_SHIM"), "{err}");
    assert!(err.contains(&root.join("target/ios-camera/libsimee-camera.dylib").display().to_string()), "{err}");
    let built = root.join("target/ios-camera");
    std::fs::create_dir_all(&built).expect("dir");
    std::fs::write(built.join("libsimee-camera.dylib"), b"").expect("shim");
    assert!(super::find_shim(None, Some(exe.clone())).is_err(), "the hooks must be beside it");
    std::fs::write(built.join("libsimee-camera-hooks.dylib"), b"").expect("hooks");
    let found = super::find_shim(None, Some(exe)).expect("found");
    assert!(found.is_absolute() && found.ends_with("target/ios-camera/libsimee-camera.dylib"), "{}", found.display());
    assert_eq!(super::find_shim(Some(built.join("libsimee-camera.dylib")), None).ok(), Some(found));
    assert!(super::find_shim(Some(root.join("nope.dylib")), None).is_err());
    assert!(super::find_shim(None, None).expect_err("no exe").contains("unknown"));
    // simee.app (scripts/desktop-app.sh) carries it beside the desktop's executable.
    let bundled = root.join("simee.app/Contents/MacOS");
    std::fs::create_dir_all(bundled.join("ios-camera")).expect("bundle");
    std::fs::write(bundled.join("ios-camera/libsimee-camera.dylib"), b"").expect("shim");
    std::fs::write(bundled.join("ios-camera/libsimee-camera-hooks.dylib"), b"").expect("hooks");
    let found = super::find_shim(None, Some(bundled.join("simee-desktop"))).expect("bundled");
    assert!(found.ends_with("simee.app/Contents/MacOS/ios-camera/libsimee-camera.dylib"), "{}", found.display());
    // A simee run through a link (#6027): the shim that came with the file it links to.
    let (link, exe) = (root.join("bin/simee"), root.join("target/release/simee"));
    std::fs::create_dir_all(exe.parent().expect("dir")).expect("release");
    std::fs::create_dir_all(root.join("bin")).expect("bin");
    std::fs::write(&exe, b"").expect("simee");
    std::os::unix::fs::symlink(&exe, &link).expect("link");
    let found = super::find_shim(None, Some(link)).expect("linked");
    assert!(found.ends_with("target/ios-camera/libsimee-camera.dylib"), "{}", found.display());
}

#[test]
fn boot_flags_on_ios_link_each_camera_and_need_a_server() {
    let ios = Ios::new("flags", false);
    let mut s = ios.session(ios.env(true, false, true));
    let p = json!({"device": UDID, "camera_back": "qr:a", "camera_front": "qr:b"});
    super::before_boot(&mut s, &p).expect("two sources");
    assert_eq!(ios.saved(), "back=qr:a\nfront=qr:b\n");
    super::before_boot(&mut s, &json!({"device": UDID, "camera_front": "qr:c"})).expect("one");
    assert_eq!(ios.saved(), "back=qr:a\nfront=qr:c\n", "the back keeps its link");
    // A boot that runs outside a server needs one to hand the links to at boot.
    let mut s = ios.session(ios.env(false, false, true));
    let err = super::before_boot(&mut s, &json!({"device": UDID, "camera_back": "qr:d"})).expect_err("no server");
    assert!(err.contains("simee serve"), "{err}");
    assert_eq!(ios.saved(), "back=qr:a\nfront=qr:c\n", "unchanged");
    let mut s = ios.session(ios.env(false, true, true));
    super::before_boot(&mut s, &json!({"device": UDID, "camera_back": "qr:d"})).expect("a server answers");
    assert_eq!(ios.saved(), "back=qr:d\nfront=qr:c\n");
}

fn link_qr(s: &mut Session) -> Result<Value, String> {
    run(s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"}))
}

#[test]
fn the_device_inserts_a_stable_copy_that_outlives_its_build() {
    let ios = Ios::new("stable", true);
    let mut s = ios.session(ios.env(true, false, true));
    link_qr(&mut s).expect("link");
    let staged = ios.staged();
    assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(staged.display().to_string()));
    // The build goes away (cargo clean, a removed worktree, a rewrite in place).
    std::fs::remove_dir_all(ios.shim.parent().expect("dir")).expect("clean");
    assert!(staged.is_file(), "the inserted copy is the device's own");
    // A rebuilt shim is a new copy, and the old one goes.
    std::fs::create_dir_all(ios.shim.parent().expect("dir")).expect("dir");
    std::fs::write(&ios.shim, b"shim2").expect("shim");
    std::fs::write(ios.shim.with_file_name("libsimee-camera-hooks.dylib"), b"hooks").expect("hooks");
    link_qr(&mut s).expect("relink");
    let again = ios.staged();
    assert_ne!(again, staged);
    assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(again.display().to_string()));
    assert!(!staged.exists());
    run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
    assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), None);
}

#[test]
fn a_shim_that_does_not_load_is_refused_before_the_device_is_touched() {
    let ios = Ios::new("noload", true);
    std::fs::write(&ios.shim, b"bad").expect("bad shim");
    let mut s = ios.session(ios.env(true, false, true));
    let err = link_qr(&mut s).expect_err("doesn't load");
    assert!(err.contains("doesn't load") && err.contains("Library not loaded"), "{err}");
    assert!(ios.take_calls().is_empty(), "no setenv");
    assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), None);
    assert_eq!(ios.saved(), "");
    let started = [format!("serve qr:x on {}", ios.socket_of("back")), format!("serve qr:x on {}", ios.socket_of("front"))];
    assert_eq!(ios.take_log(), [&started[..], &["stop".to_owned(), "stop".to_owned()]].concat(), "the feeds started for it are stopped");
}

#[test]
fn a_launchctl_that_dies_in_dyld_is_an_error_not_unset() {
    let ios = Ios::new("dies", true);
    let mut s = ios.session(ios.env(true, false, true));
    link_qr(&mut s).expect("link");
    ios.take_calls();
    ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("broken device");
    assert!(err.contains("reboot") && err.contains("dyld"), "{err}");
    assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n", "nothing reports an unlink that didn't happen");
    ios.sim.broken.store(false, std::sync::atomic::Ordering::SeqCst);
    // An environment that still holds the shim afterwards is not an unlink.
    ios.sim.sticky.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("sticky");
    assert!(err.contains("still in the device"), "{err}");
    assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n");
    ios.sim.sticky.store(false, std::sync::atomic::Ordering::SeqCst);
    run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
    assert_eq!(ios.saved(), "");
}

#[test]
fn a_shim_path_dyld_would_split_is_refused() {
    let ios = Ios::new("colon", true);
    let root = ios.f.root.join("a:b");
    std::fs::create_dir_all(&root).expect("dir");
    std::fs::write(root.join("libsimee-camera.dylib"), b"").expect("shim");
    std::fs::write(root.join("libsimee-camera-hooks.dylib"), b"").expect("hooks");
    let err = super::find_shim(Some(root.join("libsimee-camera.dylib")), None).expect_err("colon");
    assert!(err.contains("':'") && err.contains("SIMEE_CAMERA_SHIM"), "{err}");
}

#[test]
fn camera_links_says_shim_missing_when_a_network_command_replaced_the_variable() {
    let ios = Ios::new("replaced", true);
    let mut s = ios.session(ios.env(true, false, true));
    link_qr(&mut s).expect("link");
    assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "linked");
    // network_shape / network_clear sets or unsets the whole variable.
    ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), SHAPER.into());
    let rows = run(&mut s, "camera_links", json!({"device": UDID})).expect("links");
    assert_eq!(rows[0]["state"], "shim missing", "{rows}");
    assert!(rows[0]["fix"].as_str().expect("fix").contains("link it again"), "{rows}");
    ios.sim.env.lock().expect("env").remove("DYLD_INSERT_LIBRARIES");
    assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "shim missing");
}

#[test]
fn a_link_and_an_unlink_of_one_device_run_one_at_a_time() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let ios = Ios::new("serial", true);
    let data_dir = ios.sim.target.lock().expect("target").data_dir.clone();
    let guard = sim_api_core::launchd_env::hold(UDID, &data_dir).expect("held");
    let done = Arc::new(AtomicBool::new(false));
    let (feeds, sim, finished, host) = (ios.feeds.clone(), ios.sim.clone(), done.clone(), ios.f.host.clone());
    let unlink = std::thread::spawn(move || {
        let env = Env::fake(feeds, || Err("unused".into()), true, |_, _| None);
        super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back"], &Value::Null).expect("unlink");
        finished.store(true, Ordering::SeqCst);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!done.load(Ordering::SeqCst), "an unlink waits for the link in progress");
    drop(guard);
    unlink.join().expect("unlink thread");
    assert!(done.load(Ordering::SeqCst));
}

#[test]
fn a_link_prunes_old_staged_shims_but_keeps_one_launchd_still_inserts() {
    let ios = Ios::new("prune", true);
    let simee = ios.sim.target.lock().expect("target").data_dir.join("simee");
    let mut s = ios.session(ios.env(true, false, true));
    let link = |s: &mut Session| run(s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"})).expect("link");
    link(&mut s);
    let first = ios.staged();
    // Another simee process inserted a build of its own since (its hooks library): launchd names it.
    let theirs = simee.join("camera-00000000000000aa");
    std::fs::create_dir_all(&theirs).expect("theirs");
    let gone = simee.join("camera-00000000000000bb");
    std::fs::create_dir_all(&gone).expect("old");
    let dyld = format!("{}:{}", first.display(), theirs.join("libsimee-camera-hooks.dylib").display());
    ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), dyld);
    std::fs::write(&ios.shim, b"shim 2").expect("rebuild");
    link(&mut s);
    assert!(theirs.is_dir(), "a build launchd inserts stays though it isn't this one");
    assert!(!gone.exists(), "a build nothing inserts goes");
    // A launchd that doesn't answer prunes nothing.
    std::fs::create_dir_all(&gone).expect("old");
    std::fs::write(&ios.shim, b"shim 3").expect("rebuild");
    ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"}));
    assert!(gone.is_dir());
}

/// A listener on `ios`'s feed socket: a feed some other process (the desktop) serves.
fn desktop_feed(ios: &Ios) -> std::os::unix::net::UnixListener {
    let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, "back").expect("socket");
    std::os::unix::net::UnixListener::bind(socket).expect("bind")
}

/// `simee mcp` runs `camera_links` in its own process while `simee serve` serves the feed (#4858).
#[cfg(unix)]
#[test]
fn a_feed_another_process_serves_is_linked_not_saved() {
    let ios = Ios::new("elsewhere", false);
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:x"})).expect("saved for the boot");
    ios.sim.target.lock().expect("target").booted = true;
    let row = |s: &mut _| run(s, "camera_links", json!({"device": UDID})).expect("links")[0].clone();
    let alone = row(&mut s);
    assert_eq!(alone["state"], "saved", "{alone}");
    assert!(alone["fix"].is_string(), "{alone}");
    let feed = desktop_feed(&ios);
    let served = row(&mut s);
    assert_eq!((&served["state"], &served["fix"], &served["live"]), (&json!("linked"), &Value::Null, &Value::Null), "{served}");
    drop(feed);
}

#[test]
fn an_unlink_asks_the_desktop_to_stop_its_feed() {
    let ios = Ios::new("desk-unlink", true);
    let desktop = Stoppable::serving(&ios, "back");
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = asked.clone();
    let env = ios.env(true, false, true).with_peer(move |method, p| {
        log.lock().expect("asked").push(format!("{method} {}", p["device"]));
        desktop.stop();
        Some(Ok(json!({})))
    });
    super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &json!({"facing": "back"})).expect("unlink");
    assert_eq!(*asked.lock().expect("asked"), [format!("camera_unlink {:?}", UDID)]);
}

#[test]
fn an_unlink_the_desktop_cant_answer_refuses_naming_it_and_changes_nothing() {
    let ios = Ios::new("desk-refuse", true);
    let _desktop = desktop_feed(&ios);
    let env = ios.env(true, false, true);
    let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &Value::Null).expect_err("refused");
    assert!(e.contains("the simee desktop serves this device's camera: change it there, or quit it"), "{e}");
    assert!(ios.take_calls().is_empty(), "the shim stays injected: nothing was unlinked");
}

#[test]
fn a_forwarded_unlink_is_not_forwarded_again() {
    let ios = Ios::new("desk-loop", true);
    let _other = desktop_feed(&ios);
    let env = ios.env(true, false, true).with_peer(|_, _| panic!("a forwarded call goes no further"));
    let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &json!({"forwarded": true})).expect_err("refused");
    assert!(e.contains("serves this device's camera"), "{e}");
}

#[test]
fn an_unlink_with_no_feed_anywhere_asks_nobody() {
    let ios = Ios::new("desk-none", true);
    let env = ios.env(true, false, true).with_peer(|_, _| panic!("no feed is served: nobody is asked"));
    super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &Value::Null).expect("unlink");
}

/// A listener on camera `facing`'s feed socket of `ios`: a feed another process serves.
fn foreign_feed(ios: &Ios, facing: &str) -> std::os::unix::net::UnixListener {
    let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, facing).expect("socket");
    std::os::unix::net::UnixListener::bind(socket).expect("bind")
}

/// Another process's feed, which its `camera_unlink` stops as a real one does: a fake peer
/// that answers `ok` and leaves the feed running would be a camera linked there again.
#[derive(Clone, Default)]
struct Stoppable(Arc<Mutex<Option<(std::os::unix::net::UnixListener, PathBuf)>>>);

impl Stoppable {
    fn serving(ios: &Ios, facing: &str) -> Stoppable {
        let s = Stoppable::default();
        s.serve(ios, facing);
        s
    }

    fn serve(&self, ios: &Ios, facing: &str) {
        *self.0.lock().expect("feed") = Some((foreign_feed(ios, facing), PathBuf::from(ios.socket_of(facing))));
    }

    fn stop(&self) {
        if let Some((listener, path)) = self.0.lock().expect("feed").take() {
            drop(listener);
            std::fs::remove_file(path).ok();
        }
    }

    /// Stops the feed and serves it again: an unlink there, then a link.
    fn relink(&self) {
        let mut feed = self.0.lock().expect("feed");
        if let Some((listener, path)) = feed.take() {
            drop(listener);
            std::fs::remove_file(&path).ok();
            *feed = Some((std::os::unix::net::UnixListener::bind(&path).expect("bind"), path));
        }
    }
}

/// Writes `ios`'s saved links as a server that served them before would have.
fn save(ios: &Ios, ini: &str) {
    let dir = ios.sim.target.lock().expect("target").data_dir.join("simee");
    std::fs::create_dir_all(&dir).expect("simee dir");
    std::fs::write(dir.join("cameras.ini"), ini).expect("cameras.ini");
}

#[test]
fn an_unlink_of_both_cameras_across_two_processes_hands_the_other_its_camera_alone() {
    let ios = Ios::new("desk-split", true);
    let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = asked.clone();
    let desktop = Stoppable::default();
    let theirs = desktop.clone();
    let env = ios.env(true, false, true).with_peer(move |_, p| {
        log.lock().expect("asked").push(p.clone());
        theirs.stop();
        Some(Ok(json!({})))
    });
    // This process serves the front camera; the desktop serves the back.
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], "qr:f", &Value::Null).expect("front");
    save(&ios, "back=qr:b\nfront=qr:f\n");
    desktop.serve(&ios, "back");
    ios.take_log();
    let r =
        super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"})).expect("unlink");
    let asked = asked.lock().expect("asked").clone();
    assert_eq!(asked, [json!({"facing": "back", "device": UDID, "forwarded": true})], "the desktop unlinks its camera alone");
    assert_eq!(ios.take_log(), ["stop"], "this process stops its own front feed");
    assert_eq!(r["unlinked"], json!(["back", "front"]));
    assert_eq!(ios.saved(), "");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
}

#[test]
fn an_unlink_the_other_process_refuses_leaves_this_feed_and_the_links() {
    let ios = Ios::new("desk-split-refuse", true);
    let env = ios.env(true, false, true).with_peer(|_, _| Some(Err("busy".into())));
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], "qr:f", &Value::Null).expect("front");
    save(&ios, "back=qr:b\nfront=qr:f\n");
    let _desktop = foreign_feed(&ios, "back");
    ios.take_log();
    ios.take_calls();
    let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}))
        .expect_err("refused");
    assert!(e.contains("asking it to unlink failed: busy (nothing was unlinked)"), "{e}");
    assert!(ios.take_log().is_empty(), "the front feed runs on");
    assert_eq!(ios.feeds.source(&super::ios_key(UDID, "front")).as_deref(), Some("qr:f"));
    assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
    assert!(ios.take_calls().is_empty(), "the shim is untouched");
}

#[test]
fn a_forwarded_unlink_naming_a_camera_another_process_serves_refuses_before_stopping_its_own() {
    let ios = Ios::new("desk-split-fwd", true);
    let env = ios.env(true, false, true).with_peer(|_, _| panic!("a forwarded call goes no further"));
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], "qr:b", &Value::Null).expect("back");
    save(&ios, "back=qr:b\nfront=qr:f\n");
    let _server = foreign_feed(&ios, "front");
    ios.take_log();
    let p = json!({"facing": "both", "forwarded": true});
    super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &p).expect_err("refused");
    assert!(ios.take_log().is_empty(), "the back feed runs on");
    assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
}

/// A feed that listens on its socket as a real one does, so another process sees it served.
struct ListeningFeed {
    path: PathBuf,
    source: Mutex<String>,
    _listener: std::os::unix::net::UnixListener,
}

impl LiveFeed for ListeningFeed {
    fn source(&self) -> String {
        self.source.lock().expect("source").clone()
    }
    fn set_source(&self, source: sim_camera::SourceSpec) {
        *self.source.lock().expect("source") = source.to_string();
    }
    fn path(&self) -> PathBuf {
        self.path.clone()
    }
}

impl Drop for ListeningFeed {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

/// One simee process's feeds, each listening on its socket.
fn listening_feeds() -> Arc<Feeds> {
    Arc::new(Feeds::new(|_: &str, path: &Path, _: Option<&Path>, source: sim_camera::SourceSpec| {
        let listener = std::os::unix::net::UnixListener::bind(path).map_err(|e| e.to_string())?;
        Ok(Box::new(ListeningFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), _listener: listener })
            as Box<dyn LiveFeed>)
    }))
}

/// The other simee server (the desktop): its own feeds, and an API server on `api` that runs
/// `camera_unlink` as the real one does, taking the device's lock itself.
fn other_server(ios: &Ios, api: &Path, feeds: Arc<Feeds>) {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(api).expect("bind");
    let (host, sim, shim) = (ios.f.host.clone(), ios.sim.clone(), ios.shim.clone());
    std::thread::spawn(move || {
        let env =
            Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None).with_peer(|_, _| panic!("a forwarded call goes no further"));
        for stream in listener.incoming().flatten() {
            let mut out = stream.try_clone().expect("clone");
            for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                let req: Value = serde_json::from_str(&line).expect("request");
                let p = &req["params"];
                let reply = match req["method"].as_str().expect("method") {
                    "identity" => {
                        let mut me = json!({});
                        me["exe"] = json!("the-desktop");
                        Ok(me)
                    }
                    "camera_unlink" => {
                        let facings = super::facings(p["facing"].as_str()).expect("facing");
                        let device = p["device"].as_str().expect("device");
                        super::ios_unlink(&host, &mut sim.clone(), &env, device, &facings, p)
                    }
                    other => Err(format!("unexpected {other}")),
                };
                let line = match reply {
                    Ok(result) => json!({"id": req["id"], "ok": true, "result": result}),
                    Err(e) => json!({"id": req["id"], "ok": false, "error": e}),
                };
                writeln!(out, "{line}").expect("reply");
            }
        }
    });
}

#[test]
fn an_unlink_across_two_real_lock_holders_finishes() {
    // #1393: this process serves the front camera, another server the back; unlinking both
    // here hands the back to that server over its socket, and that server's unlink takes the
    // device's lock. Holding the lock across the handoff would wait for ever.
    let ios = Ios::new("two-holders", true);
    let (_dir_api, api) = short_socket("two-holders");
    std::fs::remove_file(&api).ok();
    let (mine, theirs) = (listening_feeds(), listening_feeds());
    let shim = ios.shim.clone();
    let env_of = |feeds: &Arc<Feeds>, peer: Option<PathBuf>| {
        let shim = shim.clone();
        let env = Env::fake(feeds.clone(), move || Ok(shim.clone()), true, |_, _| None);
        match peer {
            Some(api) => env.with_peer(move |method, p| super::call_peer(&PROCESS, std::slice::from_ref(&api), method, p)),
            None => env,
        }
    };
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env_of(&mine, None), UDID, &["front"], "qr:f", &Value::Null).expect("front, here");
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env_of(&theirs, None), UDID, &["back"], "qr:b", &Value::Null).expect("back, there");
    assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
    other_server(&ios, &api, theirs.clone());

    let (done, finished) = std::sync::mpsc::channel();
    let (host, sim, feeds, peer) = (ios.f.host.clone(), ios.sim.clone(), mine.clone(), api.clone());
    let shim = ios.shim.clone();
    std::thread::spawn(move || {
        let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None)
            .with_peer(move |method, p| super::call_peer(&PROCESS, std::slice::from_ref(&peer), method, p));
        let r = super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}));
        done.send(r).ok();
    });
    let r = finished
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the unlink finishes: neither process waits on the lock the other holds");
    std::fs::remove_file(&api).ok();
    let r = r.expect("unlink");
    assert_eq!(r["unlinked"], json!(["back", "front"]));
    assert_eq!(theirs.source(&super::ios_key(UDID, "back")), None, "the other server stopped its back feed");
    assert_eq!(mine.source(&super::ios_key(UDID, "front")), None, "this process stopped its front feed");
    assert_eq!(ios.saved(), "");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
}

/// A server's environment with `feeds` and the shim at `shim`.
fn serving_env(feeds: &Arc<Feeds>, shim: &Path) -> Env {
    let shim = shim.to_owned();
    Env::fake(feeds.clone(), move || Ok(shim.clone()), true, |_, _| None)
}

#[test]
fn a_camera_the_other_server_links_during_the_hand_off_is_handed_over_too() {
    // #1408: the unlink hands the back camera to the other server; before this process takes
    // the device's lock, that server links the front camera (its link takes and releases the
    // lock in that window). Unlinking it here would leave its feed running with no saved link:
    // the unlink sees it under the lock, lets the lock go and hands the front over too.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ios = Ios::new("relink-race", true);
    let (_dir_api, api) = short_socket("relink-race");
    std::fs::remove_file(&api).ok();
    let (mine, theirs) = (listening_feeds(), listening_feeds());
    let shim = ios.shim.clone();
    super::ios_link(&ios.f.host, &mut ios.sim.clone(), &serving_env(&theirs, &shim), UDID, &["back"], "qr:b", &Value::Null)
        .expect("back, there");
    other_server(&ios, &api, theirs.clone());

    let handoffs = Arc::new(AtomicUsize::new(0));
    let (done, finished) = std::sync::mpsc::channel();
    let (host, sim, feeds, peer, count) = (ios.f.host.clone(), ios.sim.clone(), mine.clone(), api.clone(), handoffs.clone());
    let (link_host, link_sim, link_feeds, link_shim) = (ios.f.host.clone(), ios.sim.clone(), theirs.clone(), shim.clone());
    std::thread::spawn(move || {
        let link_env = serving_env(&link_feeds, &link_shim);
        let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None).with_peer(move |method, p| {
            let r = super::call_peer(&PROCESS, std::slice::from_ref(&peer), method, p);
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                // The desktop's link lands between the hand-off and this process's lock.
                super::ios_link(&link_host, &mut link_sim.clone(), &link_env, UDID, &["front"], "qr:f", &Value::Null)
                    .expect("front, there, meanwhile");
            }
            r
        });
        let r = super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}));
        done.send(r).ok();
    });
    let r = finished.recv_timeout(std::time::Duration::from_secs(20)).expect("the unlink finishes");
    std::fs::remove_file(&api).ok();
    let r = r.expect("unlink");
    assert_eq!(handoffs.load(Ordering::SeqCst), 2, "the front camera was handed over on a second try");
    assert_eq!(r["unlinked"], json!(["back", "front"]));
    assert_eq!(theirs.source(&super::ios_key(UDID, "back")), None);
    assert_eq!(theirs.source(&super::ios_key(UDID, "front")), None, "no feed of the other server runs on unlinked");
    assert_eq!(ios.saved(), "");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), None);
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
}

#[test]
fn an_unlink_another_process_keeps_relinking_is_refused_after_a_few_tries() {
    let ios = Ios::new("relink-forever", true);
    save(&ios, "front=qr:f\n");
    let desktop = Stoppable::serving(&ios, "front");
    let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = tries.clone();
    let env = ios.env(true, false, true).with_peer(move |_, _| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        desktop.relink();
        Some(Ok(json!({})))
    });
    let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], &json!({"facing": "front"})).expect_err("refused");
    assert!(e.contains("the front camera was linked again by another process each of the 3 times"), "{e}");
    assert!(e.contains("this process unlinked nothing"), "{e}");
    assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), super::UNLINK_TRIES);
    assert_eq!(ios.saved(), "front=qr:f\n", "nothing was unlinked here");
    assert!(ios.take_calls().is_empty(), "the shim is untouched");
}

/// Set in the child process of [`an_unlink_across_two_real_processes_finishes`]: the device's
/// data directory and the API socket it serves on, `|`-separated.
const LOCK_CHILD: &str = "CAMERA_TWO_PROCESS_TEST_CHILD";

/// The child: another simee server in a process of its own, serving the back camera's feed and
/// an API whose `camera_unlink` takes the device's lock (across processes, the `flock` alone),
/// stops that feed and saves it unlinked.
fn lock_child(spec: &str) {
    use std::io::{BufRead, Write};
    let (data_dir, api) = spec.split_once('|').expect("spec");
    let data_dir = PathBuf::from(data_dir);
    // An orphan never outlives the test for long.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(60));
        std::process::exit(0)
    });
    let feed_path = super::socket_path(&data_dir, "back").expect("socket");
    let feed = Mutex::new(Some(std::os::unix::net::UnixListener::bind(&feed_path).expect("feed")));
    let listener = std::os::unix::net::UnixListener::bind(api).expect("api");
    println!("lock-child-ready");
    std::io::stdout().flush().ok();
    for stream in listener.incoming().flatten() {
        let mut out = stream.try_clone().expect("clone");
        for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
            let req: Value = serde_json::from_str(&line).expect("request");
            let result = match req["method"].as_str() {
                Some("identity") => json!({}),
                _ => {
                    let _held = sim_api_core::launchd_env::hold(UDID, &data_dir).expect("the lock");
                    drop(feed.lock().expect("feed").take());
                    std::fs::remove_file(&feed_path).ok();
                    sim_android::update_cameras(&data_dir, |saved| saved.retain(|(f, _)| f != "back")).expect("save");
                    json!({})
                }
            };
            writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": result})).expect("reply");
        }
    }
}

#[test]
fn an_unlink_across_two_real_processes_finishes() {
    // #1393 across processes, where only the device's file lock keeps two servers apart: the
    // other server is a child process whose unlink takes that lock. Holding it across the
    // hand-off would have each process wait on the other until the forward timed out.
    if let Ok(spec) = std::env::var(LOCK_CHILD) {
        return lock_child(&spec);
    }
    use std::io::BufRead;
    let ios = Ios::new("two-procs", true);
    let data_dir = ios.sim.target.lock().expect("target").data_dir.clone();
    save(&ios, "back=qr:b\n");
    let (_dir_api, api) = short_socket("two-procs");
    std::fs::remove_file(&api).ok();
    let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "tests::an_unlink_across_two_real_processes_finishes", "--nocapture", "--test-threads=1"])
        .env(LOCK_CHILD, format!("{}|{}", data_dir.display(), api.display()))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("child");
    // Killed and reaped however the test ends, a failed assert included.
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }
    let mut child = Reap(child);
    let ready = std::io::BufReader::new(child.0.stdout.take().expect("stdout"))
        .lines()
        .map_while(Result::ok)
        .any(|l| l.contains("lock-child-ready"));
    assert!(ready, "the child serves");
    assert!(super::served_elsewhere(&data_dir, "back"), "the back camera's feed is the child's");

    let (done, finished) = std::sync::mpsc::channel();
    let (host, sim, feeds, peer, shim) = (ios.f.host.clone(), ios.sim.clone(), ios.feeds.clone(), api.clone(), ios.shim.clone());
    std::thread::spawn(move || {
        let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None)
            .with_peer(move |method, p| super::call_peer(&PROCESS, std::slice::from_ref(&peer), method, p));
        done.send(super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back"], &json!({"facing": "back"}))).ok();
    });
    let r = finished.recv_timeout(std::time::Duration::from_secs(20));
    drop(child);
    std::fs::remove_file(&api).ok();
    let r = r.expect("the unlink finishes: neither process waits on the file lock the other holds").expect("unlink");
    assert_eq!(r["unlinked"], json!(["back"]));
    assert!(!super::served_elsewhere(&data_dir, "back"), "the child stopped its feed");
    assert_eq!(ios.saved(), "");
}

#[test]
fn a_failed_link_of_both_cameras_puts_the_switched_camera_back_and_saves_nothing() {
    let ios = Ios::new("both-rollback", true);
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
    ios.take_log();
    // The front camera's feed can't start: its socket path is taken by a directory.
    std::fs::create_dir_all(ios.socket_of("front")).expect("block the front socket");
    let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:new"})).expect_err("front fails");
    assert!(e.contains("the back camera was put back on qr:old"), "{e}");
    assert_eq!(ios.take_log(), ["relink qr:new", "relink qr:old"], "back switched, front failed, back restored");
    assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
    assert_eq!(ios.saved(), "back=qr:old\n", "nothing new was saved");
}

#[test]
fn a_camera_turned_off_keeps_its_feed_when_the_injection_fails() {
    // #1394: the back's feed stopped before the injection, and the rollback never restarted it.
    let ios = Ios::new("off-rollback", true);
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:f"})).expect("front");
    ios.take_log();
    ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect_err("inject fails");
    run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "back"})).expect_err("inject fails");
    assert!(ios.take_log().is_empty(), "no feed was stopped");
    assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
    assert_eq!(ios.saved(), "back=qr:old\nfront=qr:f\n");
    // Unlinking both: the shim can't be taken out, so both feeds keep serving.
    run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("uninject fails");
    assert!(ios.take_log().is_empty(), "no feed was stopped");
    ios.sim.broken.store(false, std::sync::atomic::Ordering::SeqCst);
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect("turned off");
    assert_eq!(ios.take_log(), ["stop"], "stopped once the shim no longer names it");
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET").as_deref(), Some("none"));
}

#[test]
fn a_feed_restarted_for_a_deleted_socket_goes_back_to_its_source_on_a_failure() {
    // #1394: a feed restarted because its socket was deleted was stopped as if new.
    let ios = Ios::new("restart-rollback", true);
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
    std::fs::remove_file(ios.socket()).expect("delete the socket");
    ios.take_log();
    ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:new"})).expect_err("inject fails");
    assert!(e.contains("the back camera was put back on qr:old"), "{e}");
    assert_eq!(
        ios.take_log(),
        ["stop".to_owned(), format!("serve qr:new on {}", ios.socket()), "relink qr:old".to_owned()],
        "the stale feed went, a new one started, and it went back to the saved source"
    );
    assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
    assert_eq!(ios.saved(), "back=qr:old\n");
}

#[test]
fn a_link_that_cant_serve_the_other_cameras_saved_link_names_it() {
    // #1394: a one-camera link fails on the other camera's saved link: the error says which.
    let ios = Ios::new("other-named", true);
    save(&ios, "back=qr:a\nfront=qr:b\n");
    let mut s = ios.session(ios.env(true, false, true));
    std::fs::create_dir_all(ios.socket_of("front")).expect("block the front socket");
    let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect_err("front fails");
    assert!(e.starts_with("the front camera's saved link (qr:b) couldn't be served again: "), "{e}");
    assert_eq!(ios.take_log(), [format!("serve qr:c on {}", ios.socket()), "stop".to_owned()], "the back's new feed stopped");
    assert_eq!(ios.saved(), "back=qr:a\nfront=qr:b\n");
}

#[test]
fn a_link_serves_every_saved_camera_nobody_serves() {
    // A server restarted under a running device: both links are saved, no feed runs.
    let ios = Ios::new("orphan", true);
    save(&ios, "back=qr:a\nfront=qr:b\n");
    let mut s = ios.session(ios.env(true, false, true));
    let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect("back");
    assert_eq!(ios.take_log(), [format!("serve qr:c on {back}"), format!("serve qr:b on {front}")]);
    assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));

    // Unlinking one camera serves the other when nobody does.
    ios.feeds.stop(&super::ios_key(UDID, "front"));
    ios.take_log();
    run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "back"})).expect("unlink back");
    assert_eq!(ios.take_log(), [format!("serve qr:b on {front}"), "stop".to_owned()], "the back stops once the shim drops it");

    // A camera another process serves is left to it.
    let ios = Ios::new("orphan-foreign", true);
    save(&ios, "back=qr:a\nfront=qr:b\n");
    let _desktop = foreign_feed(&ios, "front");
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect("back");
    assert_eq!(ios.take_log(), [format!("serve qr:c on {}", ios.socket_of("back"))]);
}

#[test]
fn a_feed_another_process_serves_is_reported_as_the_desktops() {
    let ios = Ios::new("desk-busy", true);
    let _desktop = desktop_feed(&ios);
    let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, "back").expect("socket");
    let spec = sim_camera::SourceSpec::parse("qr:hello").expect("spec");
    let e = super::serve_host_feed(&PROCESS, &super::ios_key(UDID, "back"), &socket, None, spec).err().expect("busy");
    assert!(e.contains("the simee desktop serves this device's camera: change it there, or quit it"), "{e}");
}

#[test]
fn stopping_every_feed_removes_each_socket() {
    let feeds = Feeds::new(|_: &str, path: &Path, _: Option<&Path>, source: sim_camera::SourceSpec| {
        std::fs::write(path, b"").map_err(|e| e.to_string())?;
        Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: Arc::default() }) as Box<dyn LiveFeed>)
    });
    let dir = sim_core::scratch::Scratch::short("simee-feed-quit");
    let socket = dir.join("feed.sock");
    feeds.link(UDID, &socket, None, sim_camera::SourceSpec::parse("qr:x").expect("spec")).expect("link");
    feeds.stop_all();
    assert_eq!(feeds.source(UDID), None);
    assert!(!sim_api_core::shutdown::removes(&socket));
    std::fs::remove_file(&socket).ok();
}

#[test]
fn a_feeds_socket_is_removed_by_a_shutdown_until_the_feed_stops() {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let feed_log = log.clone();
    let feeds = Feeds::new(move |_: &str, path: &Path, _: Option<&Path>, source: sim_camera::SourceSpec| {
        std::fs::write(path, b"").map_err(|e| e.to_string())?;
        Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: feed_log.clone() }) as Box<dyn LiveFeed>)
    });
    let dir = sim_core::scratch::Scratch::short("simee-feed-shutdown");
    let socket = dir.join("feed.sock");
    let source = sim_camera::SourceSpec::parse("qr:x").expect("spec");
    assert_eq!(feeds.link("u", &socket, None, source), Ok(super::Linked::Started));
    // FEEDS is a static: a signal's exit never drops the feed, so the shutdown removes its file.
    assert!(sim_api_core::shutdown::removes(&socket), "a running feed's socket is the shutdown's to remove");
    assert!(feeds.stop("u"));
    assert!(!sim_api_core::shutdown::removes(&socket), "a stopped feed removed its own socket");
    assert!(!socket.exists());
}

#[test]
fn a_stale_feed_is_dropped_outside_the_feeds_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Slow {
        path: PathBuf,
        feeds: Arc<Mutex<Option<Arc<Feeds>>>>,
        free: Arc<AtomicBool>,
    }
    impl LiveFeed for Slow {
        fn source(&self) -> String {
            "qr:x".into()
        }
        fn set_source(&self, _: sim_camera::SourceSpec) {}
        fn path(&self) -> PathBuf {
            self.path.clone()
        }
    }
    impl Drop for Slow {
        fn drop(&mut self) {
            // Its readers are joined here: another device's call must be able to take the lock.
            if let Some(feeds) = self.feeds.lock().expect("feeds").clone() {
                self.free.store(feeds.live.try_lock().is_ok(), Ordering::SeqCst);
            }
        }
    }
    let cell: Arc<Mutex<Option<Arc<Feeds>>>> = Arc::default();
    let free = Arc::new(AtomicBool::new(false));
    let (c, f) = (cell.clone(), free.clone());
    let feeds = Arc::new(Feeds::new(move |_: &str, path: &Path, _: Option<&Path>, _| {
        Ok(Box::new(Slow { path: path.to_owned(), feeds: c.clone(), free: f.clone() }) as Box<dyn LiveFeed>)
    }));
    *cell.lock().expect("cell") = Some(feeds.clone());
    let socket = std::env::temp_dir().join("simee-stale-feed-test.sock");
    let source = || sim_camera::SourceSpec::parse("qr:x").expect("spec");
    assert_eq!(feeds.link("u", &socket, None, source()), Ok(super::Linked::Started));
    // The socket doesn't exist: the feed is stale and replaced.
    assert_eq!(feeds.link("u", &socket, None, source()), Ok(super::Linked::Restarted));
    assert!(free.load(Ordering::SeqCst), "the stale feed was dropped under the lock");
    *cell.lock().expect("cell") = None;
}

#[test]
fn the_shim_joins_another_inserted_library_and_leaves_it_behind() {
    use super::LIBRARY;
    let (shim, with) = ("/b/libsimee-camera.dylib", |current: &str, path| sim_core::dyld::with(current, LIBRARY.owned, path));
    assert_eq!(with("", Some(shim)), shim);
    assert_eq!(with(SHAPER, Some(shim)), format!("{SHAPER}:{shim}"));
    // An older build's path is replaced where it was, not added to.
    assert_eq!(with(&format!("/a/libsimee-camera.dylib:{SHAPER}"), Some(shim)), format!("{shim}:{SHAPER}"));
    assert_eq!(with(&format!("{SHAPER}:{shim}"), None), SHAPER);
    assert_eq!(with(shim, None), "");
}

// ---- Android cameras on another device's screen: a feed from the server (#325) ----

#[test]
fn an_android_camera_on_another_devices_screen_is_served_a_feed_and_relinked_to_it() {
    let ios = Ios::new("dev-live", false);
    let emulator = ios.f.running();
    let mut s = ios.session(ios.env(true, false, true));
    let link =
        |s: &mut Session, facing: &str, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": facing, "source": source}));
    for source in ["device:phone", "device:PHONE:0,0,540,960"] {
        let err = link(&mut s, "back", source).expect_err(source);
        assert!(err.contains("feedback loop"), "{source}: {err}");
    }
    assert_eq!((ios.f.saved(), ios.take_log()), (String::new(), Vec::<String>::new()), "nothing saved or served");

    // Another device's screen, cropped: the server serves it on the camera's feed socket, and
    // emu is relinked to that feed (emu never opens the other device itself).
    let r = link(&mut s, "back", "device:tablet:0,0,540,960").expect("another device");
    assert_eq!(r["applied"], "live");
    let back = ios.android_socket("back");
    assert_eq!(ios.take_log(), [format!("serve device:tablet:0,0,540,960 on {back}")]);
    assert_eq!(Ios::console_links(&emulator), [format!("camera link back feed:{back}")]);
    assert_eq!(ios.f.saved(), "back=device:tablet:0,0,540,960\n", "saved as linked: the boot hands emu the feed");
    assert_eq!(
        r["links"][0],
        json!({"device": "phone", "platform": "android", "facing": "back", "source": "device:tablet:0,0,540,960",
            "live": "device:tablet:0,0,540,960", "state": "linked"})
    );

    // Another region: the feed relinks its readers in place.
    link(&mut s, "back", "device:tablet").expect("relink");
    assert_eq!(ios.take_log(), ["relink device:tablet"]);
    // Both cameras: the front one gets a feed of its own.
    link(&mut s, "front", "device:tablet").expect("front");
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front"))]);

    // A server restart: emu still reads the feed, which nobody serves now.
    {
        let fresh = Arc::new(Feeds::new(|_: &str, _: &Path, _: Option<&Path>, _| Err("unused".into())));
        let mut restarted = ios.session(Env::fake(fresh, || Err("unused".into()), true, |_, _| None));
        let rows = run(&mut restarted, "camera_links", json!({"device": "phone"})).expect("links");
        assert_eq!(rows[0]["state"], "feed missing", "{rows}");
        assert!(rows[0]["fix"].as_str().expect("fix").contains("link it again"));
    }

    // Back to a plain source: emu is relinked to it, and the feed stops.
    emulator.console.lock().expect("console").clear();
    link(&mut s, "back", "qr:hello").expect("qr");
    assert_eq!(Ios::console_links(&emulator), ["camera link back qr:hello"]);
    assert_eq!(ios.take_log(), ["stop"]);
    run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink");
    assert_eq!(ios.take_log(), ["stop"], "the front camera's feed too");
    assert_eq!(ios.f.saved(), "back=qr:hello\n");
}

/// #1524: a feed switched or restarted for a link whose console relink then fails goes back
/// to the source it served, as on a simulator (#1513); before, it kept the new source while
/// the camera's link stayed the old one.
#[test]
fn an_android_feed_switched_or_restarted_goes_back_when_the_console_relink_fails() {
    let ios = Ios::new("dev-rollback", false);
    let emulator = ios.f.running();
    let mut s = ios.session(ios.env(true, false, true));
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    link(&mut s, "device:tablet").expect("linked");
    let back = ios.android_socket("back");
    let key = "android:phone:back";
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {back}")]);
    assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"), "the key the feed is kept under");
    *emulator.camera_link_fails.lock().expect("fails") = Some("back".into());

    // Switched in place, then the console refuses: the feed goes back.
    let err = link(&mut s, "device:tablet:0,0,540,960").expect_err("console fails");
    assert!(err.contains("camera link back") && err.contains("back camera's feed was put back on device:tablet"), "{err}");
    assert_eq!(ios.take_log(), ["relink device:tablet:0,0,540,960", "relink device:tablet"]);
    assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"));

    // Restarted on a deleted socket, then the console refuses: the new feed goes back too,
    // and isn't stopped as if nobody had served the camera.
    std::fs::remove_file(&back).expect("delete the socket");
    let err = link(&mut s, "device:tablet:0,0,540,960").expect_err("console fails");
    assert!(err.contains("back camera's feed was put back on device:tablet"), "{err}");
    assert_eq!(
        ios.take_log(),
        ["stop".to_owned(), format!("serve device:tablet:0,0,540,960 on {back}"), "relink device:tablet".to_owned()]
    );
    assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"));
    assert_eq!(ios.f.saved(), "back=device:tablet\n", "nothing new was saved");

    // A camera served for the first time still stops on a failure.
    *emulator.camera_link_fails.lock().expect("fails") = Some("front".into());
    let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "device:tablet"})).expect_err("front");
    assert!(!err.contains("put back"), "{err}");
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front")), "stop".to_owned()]);
    assert_eq!(ios.feeds.source("android:phone:front"), None);
}

#[test]
fn outside_the_server_an_android_device_link_goes_to_the_server_or_waits_for_its_boot() {
    let ios = Ios::new("dev-hand", false);
    // Shut down, no server: saved for its boot, which hands the link to a server.
    let mut s = ios.session(ios.env(false, false, true));
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect("saved");
    assert_eq!(r["applied"], "at_boot");
    assert!(r["note"].as_str().expect("note").contains("simee serve"), "{r}");
    assert_eq!(ios.f.saved(), "back=device:tablet\n");
    assert!(ios.take_log().is_empty(), "no feed outside the server");
    // Replacing or removing it from here goes to the server: its feed has to stop.
    let mut s = ios.session(ios.env(false, true, true));
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:x"})).expect("forwarded");
    run(&mut s, "camera_unlink", json!({"device": "phone"})).expect("forwarded");
    let methods: Vec<String> = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded")).into_iter().map(|(m, _)| m).collect();
    assert_eq!(methods, ["camera_link", "camera_unlink"]);
    sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[]).expect("clear");

    let emulator = ios.f.running();
    // A server answers: the whole link is its (it holds the feed).
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "device:tablet"})).expect("forwarded");
    assert_eq!(r, json!({"forwarded": "camera_link"}));
    let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
    assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "both", "source": "device:tablet"}))]);
    assert!(ios.take_log().is_empty() && Ios::console_links(&emulator).is_empty() && ios.f.saved().is_empty());
    // None answers and the device runs: refused, nothing linked or saved.
    let mut s = ios.session(ios.env(false, false, true));
    let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect_err("no server");
    assert!(err.contains("start `simee serve`") && err.contains("nothing was linked"), "{err}");
    assert!(Ios::console_links(&emulator).is_empty() && ios.f.saved().is_empty());
}

#[test]
fn device_booted_is_resolved_before_the_self_link_check_and_saved_by_udid() {
    let ios = Ios::new("dev-booted", true);
    // The only booted simulator is the target itself.
    ios.f.host.device("booted", &[UDID, "iPhone 17"], Some((1179, 2556)));
    let mut s = ios.session(ios.env(true, false, true));
    let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "device:booted"})).expect_err("self");
    assert!(err.contains("feedback loop") && err.contains(&format!("device:booted is {UDID}")), "{err}");
    assert!(ios.take_log().is_empty() && ios.saved().is_empty(), "nothing served or saved");
    // Booted being another device: linked, and saved as that device, not as `booted`.
    let ios = Ios::new("dev-booted-other", false);
    ios.f.host.device("booted", &["0000AAAA-1111-4222-8333-444455556666", "iPad"], None);
    let mut s = ios.session(ios.env(true, false, true));
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:booted:0,0,10,10"})).expect("other");
    assert_eq!(ios.f.saved(), "back=device:0000AAAA-1111-4222-8333-444455556666:0,0,10,10\n");
}

/// Two simulators called "My Phone", A allowed and B not: the link saves A's UDID, so B booting
/// later (the name now finding B) doesn't change which device the feed opens.
#[test]
fn a_device_name_is_saved_as_the_udid_it_resolved_to() {
    const A: &str = "0000AAAA-1111-4222-8333-444455556666";
    const B: &str = "0000BBBB-1111-4222-8333-444455556666";
    let ios = Ios::new("dev-name-udid", false);
    ios.f.host.device("My Phone", &[A, "My Phone"], Some((1179, 2556)));
    let mut s = ios.session(ios.env(true, false, true));
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    link(&mut s, "device:My Phone:0,0,10,10").expect("link");
    assert_eq!(ios.f.saved(), format!("back=device:{A}:0,0,10,10\n"));
    // A shuts down and B boots: the name finds B now, and the saved link still names A.
    ios.f.host.devices.lock().expect("devices").clear();
    ios.f.host.device("My Phone", &[B, "My Phone"], Some((1179, 2556)));
    assert_eq!(ios.f.saved(), format!("back=device:{A}:0,0,10,10\n"));
    // Linking the name again is the new decision, and saves B.
    link(&mut s, "device:My Phone").expect("relink");
    assert_eq!(ios.f.saved(), format!("back=device:{B}\n"));
}

/// A link to a simulator saves its UDID, not the written name, so an AVD created later under
/// that name can't take it over; a link to an AVD saves the AVD's id; a link to a stored name
/// no device has yet is saved as written and still opens by name.
#[test]
fn a_saved_device_link_is_the_identity_not_the_query() {
    let ios = Ios::new("dev-avd-id", false);
    ios.f.host.device("tablet", &["0000AAAA-1111-4222-8333-444455556666", "tablet"], None);
    ios.f.host.device("Pixel_9", &["Pixel_9"], None);
    let mut s = ios.session(ios.env(true, false, true));
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    link(&mut s, "device:tablet").expect("simulator");
    assert_eq!(ios.f.saved(), "back=device:0000AAAA-1111-4222-8333-444455556666\n");
    link(&mut s, "device:Pixel_9").expect("avd");
    assert_eq!(ios.f.saved(), "back=device:Pixel_9\n");
    link(&mut s, "device:later").expect("not there yet");
    assert_eq!(ios.f.saved(), "back=device:later\n");
}

#[test]
fn a_region_off_the_source_devices_screen_is_refused_when_linked() {
    let ios = Ios::new("dev-region", false);
    ios.f.host.device("tablet", &["tablet"], Some((1080, 2400)));
    let mut s = ios.session(ios.env(true, false, true));
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    let err = link(&mut s, "device:tablet:0,3000,1080,600").expect_err("below the screen");
    assert!(err.contains("outside the 1080x2400 screen"), "{err}");
    assert!(ios.take_log().is_empty() && ios.f.saved().is_empty());
    // Partly off: clipped; a device that isn't there now: saved as written.
    link(&mut s, "device:tablet:0,2000,1080,600").expect("clipped");
    link(&mut s, "device:elsewhere:0,9000,10,10").expect("unknown device");
    assert_eq!(ios.f.saved(), "back=device:elsewhere:0,9000,10,10\n");
}

#[test]
fn the_feed_socket_a_boot_hands_emu_is_the_one_the_server_serves() {
    let short = Path::new("/tmp/avd/Pixel_9.avd");
    let state = emu_avd::state_dir(short);
    for facing in ["back", "front"] {
        let served = sim_camera::feed::socket_path_in(&state, &format!("cam-{facing}.sock")).expect("path");
        assert_eq!(sim_android::camera_feed_socket(short, facing), served);
    }
    let long = Path::new("/Users/someone-with-a-long-name/some/deeply/nested/avd/home/that/goes/on/and/on/Pixel_9_API_36.avd");
    let state = emu_avd::state_dir(long);
    let served = sim_camera::feed::socket_path_in(&state, "cam-back.sock").expect("fallback");
    assert!(!served.starts_with(&state) && served.to_string_lossy().starts_with("/tmp/simee-"), "{}", served.display());
    assert_eq!(sim_android::camera_feed_socket(long, "back"), served);
}

/// Under a deep AVD home the display socket moves to `/tmp/simee-<uid>` (#4187), which must not
/// change where the camera feed's state directory is taken to be.
#[cfg(unix)]
#[test]
fn a_deep_avd_home_serves_the_feed_emu_is_handed() {
    let root = PathBuf::from(format!("/tmp/{}-{}", "deep-avd-home".repeat(8), std::process::id()));
    let avd = root.join("Pixel_9.avd");
    assert!(sim_android::display::socket(&avd).parent() != Some(sim_android::state_dir(&avd).as_path()), "the display socket moved");
    let served = crate::feed_socket_for(&avd, "back").expect("a deep AVD's feed socket");
    assert_eq!(served, sim_android::camera_feed_socket(&avd, "back"));
    std::fs::remove_dir_all(&root).ok();
}

/// A server that starts while B runs, its emu reading the feed of a saved `device:` link (the
/// last server stopped, or B was booted by `boot_many` elsewhere): its first camera call serves
/// that feed again, once, and only for the camera emu reads it on.
#[test]
fn a_new_server_serves_the_feeds_running_devices_read() {
    let ios = Ios::new("dev-resume", false);
    let avd = ios.f.root.join("avd/phone.avd");
    sim_android::save_cameras(&avd, &[("back".into(), "device:tablet".into()), ("front".into(), "device:tablet".into())]).expect("save");
    let emulator = ios.f.running();
    // emu reads the back camera's feed; the front one was relinked from emu's own console.
    *emulator.cameras.lock().expect("cameras") =
        vec![("back".into(), format!("feed:{}", ios.android_socket("back"))), ("front".into(), "qr:x".into())];
    // Not a server: nothing to serve from here.
    let mut s = ios.session(ios.env(false, false, true));
    run(&mut s, "camera_sources", json!({})).expect("sources");
    assert!(ios.take_log().is_empty());
    let mut s = ios.session(ios.env(true, false, true));
    let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("back"))]);
    assert_eq!(rows[0]["state"], "linked", "{rows}");
    run(&mut s, "camera_sources", json!({})).expect("sources");
    assert!(ios.take_log().is_empty(), "once per server");
}

/// `feed:` is simee's own plumbing (what a boot hands emu for a `device:` link): linking it by
/// hand is refused, so nothing saves a link the next boot would drop.
#[test]
fn a_feed_source_is_refused_when_linked_by_hand() {
    let f = Fixture::new("feed-refused");
    let mut s = f.session();
    let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "feed:/tmp/x.sock"})).expect_err("feed:");
    assert!(err.contains("feed:") && err.contains("device:"), "{err}");
    assert_eq!(f.saved(), "", "nothing saved");
}

#[test]
fn a_peer_that_takes_a_call_and_never_answers_is_an_error_not_a_hang() {
    use std::io::BufRead;
    let (_dir_path, path) = short_socket("peer-wedged");
    std::fs::remove_file(&path).ok();
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // Reads the call and never answers it.
            let _call = std::io::BufReader::new(stream.try_clone().expect("clone")).lines().next();
            std::thread::sleep(Duration::from_secs(30));
        }
    });
    let timeout = Duration::from_millis(300);
    let e =
        super::call_socket_within(&PROCESS, &path, "camera_unlink", &json!({}), true, timeout).expect("connected").expect_err("no answer");
    assert!(e.contains("didn't answer camera_unlink within") && e.contains("may yet take effect"), "{e}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_peer_is_only_ever_the_desktop_never_simee_serve() {
    // A peer handshake checks no executable: a stale `simee serve` of the same build and
    // environment would take the call.
    assert_eq!(super::peer_sockets(&PROCESS), [PROCESS.desktop_socket()]);
}

/// A process that serves the API on one socket.
struct Serves(PathBuf);

impl super::Process for Serves {
    fn serving(&self) -> bool {
        true
    }
    fn is_desktop(&self) -> bool {
        false
    }
    fn serves_on(&self, socket: &Path) -> bool {
        socket == self.0
    }
    fn default_socket(&self) -> PathBuf {
        PROCESS.default_socket()
    }
    fn desktop_socket(&self) -> PathBuf {
        PROCESS.desktop_socket()
    }
    fn connect(&self, socket: &Path, peer: bool) -> Option<Box<dyn super::Peer>> {
        PROCESS.connect(socket, peer)
    }
    fn surfaces(&self, udid: &str, data_dir: &Path) -> Option<Arc<dyn sim_camera::feed::SurfaceLink>> {
        PROCESS.surfaces(udid, data_dir)
    }
}

#[test]
fn a_process_never_calls_the_socket_it_serves_on() {
    // The desktop unlinking a feed `simee serve` holds must not call its own API, which
    // would wait on the per-device lock the call in progress holds.
    let (_dir_own, own) = short_socket("peer-own");
    let listener = std::os::unix::net::UnixListener::bind(&own).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let process = Serves(own.clone());
    assert!(super::call_peer(&process, std::slice::from_ref(&own), "camera_unlink", &Value::Null).is_none());
    assert!(listener.accept().is_err(), "nothing connected to our own socket");
    std::fs::remove_file(&own).ok();
}
