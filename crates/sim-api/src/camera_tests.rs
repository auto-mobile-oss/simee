//! The camera methods under the real method table: `boot`'s camera flags, the schemas and docs, and
//! the handshake and socket rules only `simee-api`'s process knows. The rest of their tests are
//! `simee-api-camera`'s, through its own fakes.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sim_api_camera::Process as _;
use sim_api_camera::testing::{Fixture, Ios, UDID, short_socket};

use crate::camera_host::PROCESS;
use crate::methods::{Session, call};

/// A fresh session over `f`'s fakes: the camera's host, no simulators, no server.
fn session(f: &Fixture) -> Session {
    Session { camera: f.camera_session(&PROCESS), ..Session::with_android(f.android.clone()) }
}

fn ios_session(ios: &Ios, env: sim_api_camera::Env) -> Session {
    Session { camera: ios.camera_session(env), ..Session::with_android(ios.f.android.clone()) }
}

fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
    call(s, method, &p)
}

#[test]
fn boot_links_its_camera_flags_first() {
    let f = Fixture::new("boot");
    let emulator = f.running();
    let mut s = session(&f);
    // The links are applied and saved before the boot itself runs (stopped here by an iOS-only
    // parameter, so no boot wait asks a real adb about the fake).
    let p = json!({"device": "phone", "camera_back": "solid:orange", "camera_front": "qr:front", "settle": true});
    let err = run(&mut s, "boot", p).expect_err("settle is iOS's");
    assert!(err.contains("for iOS devices only"), "{err}");
    assert_eq!(f.saved(), "back=solid:orange\nfront=qr:front\n");
    let console: Vec<String> = emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
    assert_eq!(console, ["camera link back solid:orange", "camera link front qr:front"]);
    let err = run(&mut s, "boot", json!({"device": "phone", "camera_back": "video:/x.mp4"})).expect_err("missing file");
    assert!(err.contains("video:/x.mp4") && err.contains("no such file"), "{err}");
}

/// `video:` links the way `image:` does: an absolute path to a file that exists, checked at
/// link time (the device's emulator opens it, not the shell that linked it).
#[test]
fn a_video_file_links_like_an_image() {
    let f = Fixture::new("video");
    let mut s = session(&f);
    let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
    let err = link(&mut s, "video:clip.mp4").expect_err("relative");
    assert!(err.contains("video:clip.mp4") && err.contains("absolute path"), "{err}");
    let missing = f.root.join("missing.mp4");
    let err = link(&mut s, &format!("video:{}", missing.display())).expect_err("missing");
    assert!(err.contains("missing.mp4") && err.contains("no such file"), "{err}");
    let err = link(&mut s, &format!("video:{}", f.root.display())).expect_err("a directory");
    assert!(err.contains("no such file"), "{err}");
    let clip = f.root.join("clip.mp4");
    std::fs::write(&clip, b"a movie").expect("clip");
    let linked = link(&mut s, &format!("video:{}", clip.display()));
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        linked.expect("an existing file links");
        assert_eq!(f.saved(), format!("back=video:{}\n", clip.display()));
        let p = json!({"device": "phone", "camera_front": format!("video:{}", clip.display()), "settle": true});
        let err = run(&mut s, "boot", p).expect_err("settle is iOS's");
        assert!(err.contains("for iOS devices only"), "{err}");
        assert_eq!(f.saved(), format!("back=video:{}\nfront=video:{}\n", clip.display(), clip.display()), "boot links it too");
    } else {
        let err = linked.expect_err("no decoder here");
        assert!(err.contains("macOS") && err.contains("Linux"), "{err}");
        assert_eq!(f.saved(), "");
    }
    let sources = run(&mut s, "camera_sources", json!({"kind": "synthetic"})).expect("sources");
    let video = sources["sources"].as_array().expect("list").iter().find(|r| r["name"] == "video").cloned().expect("video row");
    // Linux lists it only in a build with an H.264 decoder; a link to a file still goes
    // through, and an H.264 file is refused when the source opens, naming the feature.
    assert_eq!(video["supported"], cfg!(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))), "{video}");
}

#[test]
fn the_docs_and_schemas_agree_with_the_method_table() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cli = std::fs::read_to_string(root.join("docs/cli.md")).expect("docs/cli.md");
    let camera = std::fs::read_to_string(root.join("docs/camera.md")).expect("docs/camera.md");
    for (method, ..) in crate::METHODS.iter().filter(|(m, ..)| crate::camera::is_method(m) || *m == "boot") {
        let named = camera.contains(&format!("`{method}`")) || camera.contains(&format!("`{method} {{"));
        assert!(named, "docs/camera.md doesn't name `{method}`");
        assert!(crate::output_schema(method).is_some(), "{method} has no output schema");
        let schema = crate::input_schema(method).expect("input schema");
        for (name, prop) in schema["properties"].as_object().expect("properties") {
            assert!(prop.get("type").is_some(), "{method}'s `{name}` has no type in schema.rs");
        }
    }
    assert_eq!(crate::input_schema("camera_link").expect("schema")["required"], json!(["device", "facing", "source"]));
    assert_eq!(crate::input_schema("camera_unlink").expect("schema")["properties"]["facing"]["enum"], json!(["back", "front", "both"]));
    for command in
        ["simee camera sources", "simee camera link", "simee camera unlink", "simee camera links", "--camera-back", "--camera-front"]
    {
        assert!(cli.contains(command) && camera.contains(command), "docs/cli.md and docs/camera.md show `{command}`");
    }
}

#[test]
fn camera_sources_needs_no_device() {
    use sim_core::platform::Platform;
    assert_eq!(crate::platforms("camera_sources"), Platform::ALL);
}

/// #409: a `device:` source is found in the environment's device set whenever its feed opens
/// (the link outlives the call), so a call on another set can't link one: `device:booted` from
/// a farm's set would be the default set's booted simulator. A call on the environment's set
/// links it as before.
#[cfg(target_os = "macos")]
#[test]
fn a_device_source_is_refused_from_a_call_on_another_device_set() {
    let ios = Ios::new("dev-set", false);
    let mut s = ios_session(&ios, ios.env(false, false, true));
    s.fake_env_set = Some(None);
    for source in ["device:booted", "device:tablet:0,0,540,960", " device:tablet"] {
        let p = json!({"device": "phone", "facing": "back", "source": source, "set": "/farm/sims"});
        let err = run(&mut s, "camera_link", p).expect_err(source);
        assert!(err.contains("/farm/sims") && err.contains("the default set") && err.contains("SIMEE_IOS_DEVICE_SET"), "{err}");
    }
    let err = run(&mut s, "boot", json!({"device": "phone", "camera_back": "device:booted", "set": "/farm/sims"})).expect_err("boot");
    assert!(err.contains("/farm/sims"), "{err}");
    assert!(ios.f.saved().is_empty() && ios.take_log().is_empty(), "nothing linked or served");
    // Other sources don't name a device: linked from any set.
    run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:x", "set": "/farm/sims"})).expect("qr");
    // The call's set is the environment's: linked as before.
    s.fake_env_set = Some(Some("/farm/sims".into()));
    let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect("same set");
    assert_eq!(r["applied"], "at_boot");
    assert_eq!(ios.f.saved(), "back=device:tablet\n");
}

#[test]
fn a_boot_serves_the_feeds_of_its_saved_device_links_first() {
    let ios = Ios::new("dev-boot", false);
    ios.f.android.device("phone").expect("phone");
    sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[("back".into(), "device:tablet".into())]).expect("save");
    // On the server: served before the boot runs (stopped here by an iOS-only parameter).
    let mut s = ios_session(&ios, ios.env(true, false, true));
    let err = run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle is iOS's");
    assert!(err.contains("for iOS devices only"), "{err}");
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("back"))]);
    // Served already: not again.
    run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle");
    assert!(ios.take_log().is_empty());
    // Elsewhere: handed to the server.
    let mut s = ios_session(&ios, ios.env(false, true, true));
    run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle");
    let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
    assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "back", "source": "device:tablet"}))]);
}

#[test]
fn boot_many_serves_the_feeds_of_its_saved_device_links_first() {
    let ios = Ios::new("dev-many", false);
    sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[("front".into(), "device:tablet".into())]).expect("save");
    let mut s = ios_session(&ios, ios.env(true, false, true));
    // Stopped by an iOS-only parameter after the feeds are served, as `boot` is.
    let err = run(&mut s, "boot_many", json!({"devices": ["phone"], "settle": true})).expect_err("settle is iOS's");
    assert!(err.contains("for iOS devices only"), "{err}");
    assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front"))]);
    // Elsewhere: handed to the server, like `boot`'s.
    let mut s = ios_session(&ios, ios.env(false, true, true));
    run(&mut s, "boot_many", json!({"devices": ["phone"], "settle": true})).expect_err("settle");
    let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
    assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "front", "source": "device:tablet"}))]);
}

/// A stand-in for the desktop: another executable's API server on `path`, answering
/// `identity` as a different build of the same methods would, and every other call with `ok`.
/// Returns the methods it was asked.
fn stand_in_desktop(path: &Path, own_build: bool) -> Arc<Mutex<Vec<String>>> {
    stand_in_server(path, own_build, true)
}

/// [`stand_in_desktop`] with this process's environment (`own_env`) or another's (another AVD
/// home, SDK root).
fn stand_in_server(path: &Path, own_build: bool, own_env: bool) -> Arc<Mutex<Vec<String>>> {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = asked.clone();
    let build = if own_build { crate::forward::build() } else { "0.0.0+other".to_owned() };
    let env = if own_env { crate::forward::identity()["env"].clone() } else { json!("another-environment") };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut out = stream.try_clone().expect("clone");
            for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                let req: Value = serde_json::from_str(&line).expect("request");
                let method = req["method"].as_str().expect("method").to_owned();
                log.lock().expect("log").push(format!("{method} {}", req["params"]["forwarded"]));
                let result = match method.as_str() {
                    "identity" => json!({"build": build, "exe": "another-executable", "env": env, "app": "simee-desktop"}),
                    _ => json!({"stopped": true}),
                };
                writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": result})).expect("reply");
            }
        }
    });
    asked
}

#[test]
fn a_peer_handshake_reaches_another_executable_of_this_build_that_a_strict_one_refuses() {
    crate::table::register_table();
    let (_dir_path, path) = short_socket("peer-hs");
    let asked = stand_in_desktop(&path, true);
    let t = std::time::Duration::from_secs(5);
    let e = crate::Client::handshake(&path, t).err().expect("another executable");
    assert!(e.contains("another build or environment"), "{e}");
    let mut client = crate::Client::handshake_peer(&path, t).expect("a peer of this build");
    client.call("camera_unlink", &json!({"device": UDID})).expect("call");
    assert!(asked.lock().expect("asked").iter().any(|m| m.starts_with("camera_unlink")));
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_peer_with_another_environment_is_refused() {
    crate::table::register_table();
    // Another AVD home or SDK root: its feeds and devices aren't this process's.
    let (_dir_path, path) = short_socket("peer-env");
    let asked = stand_in_server(&path, true, false);
    let e = crate::Client::handshake_peer(&path, std::time::Duration::from_secs(5)).err().expect("another environment");
    assert!(e.contains("another build or environment"), "{e}");
    assert!(PROCESS.connect(&path, true).is_none());
    assert!(asked.lock().expect("asked").iter().all(|m| m.starts_with("identity")), "nothing but identity was asked");
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_peer_of_another_build_is_refused() {
    crate::table::register_table();
    let (_dir_path, path) = short_socket("peer-build");
    stand_in_desktop(&path, false);
    let e = crate::Client::handshake_peer(&path, std::time::Duration::from_secs(5)).err().expect("another build");
    assert!(e.contains("another build or environment"), "{e}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_call_reaches_the_peer_over_the_real_handshake_and_is_marked_forwarded() {
    crate::table::register_table();
    let (_dir_path, path) = short_socket("peer-call");
    let asked = stand_in_desktop(&path, true);
    let (_dir_none, none) = short_socket("peer-none");
    let peer = [none, path.clone()].iter().find_map(|s| PROCESS.connect(s, true)).expect("answered");
    let r = peer.call("camera_unlink", &json!({"forwarded": true}), Duration::from_secs(5));
    assert_eq!(r.expect("ok"), json!({"stopped": true}));
    assert_eq!(*asked.lock().expect("asked"), ["identity null", "camera_unlink true"]);
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_peer_that_takes_a_call_and_never_answers_is_an_error_not_a_hang() {
    crate::table::register_table();
    use std::io::{BufRead, Write};
    let (_dir_path, path) = short_socket("peer-wedged");
    std::fs::remove_file(&path).ok();
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut out = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            // Answers the handshake, then reads the call and never answers it.
            if let Some(Ok(line)) = lines.next() {
                let req: Value = serde_json::from_str(&line).expect("request");
                let mut me = crate::forward::identity().clone();
                me["exe"] = json!("the-desktop");
                writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": me})).expect("reply");
            }
            let _call = lines.next();
            std::thread::sleep(Duration::from_secs(30));
        }
    });
    let peer = PROCESS.connect(&path, true).expect("connected");
    let started = std::time::Instant::now();
    peer.call("camera_unlink", &json!({}), Duration::from_millis(300)).expect_err("no answer");
    assert!(started.elapsed() < Duration::from_secs(10), "the call gave up at its deadline");
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_peer_is_only_ever_the_desktop_never_simee_serve() {
    // A peer handshake checks no executable: a stale `simee serve` of the same build and
    // environment would take the call.
    assert_eq!(PROCESS.desktop_socket(), crate::desktop_socket());
}

#[test]
fn a_process_serves_on_the_socket_it_noted_as_its_own() {
    let (_dir_own, own) = short_socket("peer-own");
    assert!(!PROCESS.serves_on(&own));
    crate::forward::note_own_socket(&own);
    assert!(PROCESS.serves_on(&own), "a call to it would come back to this process");
}
