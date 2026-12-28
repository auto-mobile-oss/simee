//! Device media items (#4055) on a fake device that keeps them: put there by `media` and by a simulated pick
//! or capture, read back, and taken away again when a step fails.

use std::path::PathBuf;

use base64::Engine as _;
use sim_core::scratch::Scratch;
use sim_prototype::asset::CHUNK_BYTES;

use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nand a picture";

/// Keeps uploads and items as a device does; `fails` answers the requests it refuses.
fn keeper(
    fails: impl Fn(&Value) -> Option<(&'static str, &'static str)> + Send + 'static,
) -> impl FnMut(&Value) -> Option<Vec<Value>> + Send {
    let base64 = &base64::engine::general_purpose::STANDARD;
    let mut upload = Vec::<u8>::new();
    let mut items = Vec::<(Value, Vec<u8>)>::new();
    let mut next = 0;
    move |r| {
        if let Some((code, why)) = fails(r) {
            return Some(vec![result(r, json!({"success": false, "error": why, "mediaCode": code}))]);
        }
        let extra = match r["type"].as_str().unwrap() {
            "put_prototype_asset_begin" => {
                assert_eq!(r["item"], true, "an image is taken only as an item");
                upload.clear();
                json!({})
            }
            "put_prototype_asset_chunk" => {
                upload.extend(base64.decode(r["dataBase64"].as_str().unwrap()).unwrap());
                json!({})
            }
            "put_prototype_media_item" => {
                next += 1;
                let item = json!({"asset": format!("media:{next}"), "kind": "image", "name": r["name"], "bytes": upload.len()});
                items.push((item.clone(), std::mem::take(&mut upload)));
                json!({"mediaItems": [item]})
            }
            "list_prototype_media" => json!({"mediaItems": items.iter().map(|(i, _)| i).collect::<Vec<_>>()}),
            "remove_prototype_media" => {
                items.retain(|(i, _)| !r["items"].as_array().unwrap().contains(&i["asset"]));
                json!({})
            }
            "read_prototype_media" => {
                let bytes = &items.iter().find(|(i, _)| i["asset"] == r["item"]).unwrap().1;
                let from = usize::try_from(r["offset"].as_u64().unwrap()).unwrap();
                let part = &bytes[from..bytes.len().min(from + CHUNK_BYTES)];
                json!({"mediaData": base64.encode(part), "mediaSize": bytes.len()})
            }
            "patch_prototype" => json!({"revision": 7}),
            _ => json!({}),
        };
        Some(vec![result(r, extra)])
    }
}

fn file(dir: &Scratch, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn media(op: &str, more: Value) -> Value {
    let mut p = json!({"action": "media", "id": "home", "op": op});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    p
}

fn simulate(call: &str, files: &[&PathBuf]) -> Value {
    json!({"action": "simulate", "id": "home", "call": call, "outcome": {"result": {"files": files}}})
}

/// The types of what was sent, without the uploads' own.
fn kinds(seen: Vec<Value>) -> Vec<String> {
    seen.iter().map(|r| r["type"].as_str().unwrap().to_owned()).filter(|t| !t.starts_with("put_prototype_asset_")).collect()
}

#[test]
fn an_injected_file_is_listed_pulled_byte_for_byte_and_removed() {
    let dir = Scratch::new("simee-items");
    let mut bytes = PNG.to_vec();
    bytes.resize(2 * CHUNK_BYTES + 3, 9);
    let path = file(&dir, "photo.png", &bytes);
    let (client, _seen) = fake(vec![], keeper(|_| None));
    let mut state = state_with(client);
    let put = call(&mut state, media("inject", json!({"files": [path]}))).unwrap();
    assert_eq!((&put["items"][0]["name"], &put["media_sent"]), (&json!("photo.png"), &json!("chunks")), "{put}");
    let listed = call(&mut state, media("list", json!({}))).unwrap();
    assert_eq!(listed["items"], put["items"]);

    let out = dir.path().join("back.png");
    let pulled = call(&mut state, media("pull", json!({"item": "media:1", "path": out}))).unwrap();
    assert!(std::fs::read(&out).unwrap() == bytes, "every byte is back");
    let sha256 = sim_core::desktop_fetch::sha256_hex(&mut &bytes[..]).unwrap();
    assert_eq!((&pulled["bytes"], &pulled["sha256"]), (&json!(bytes.len()), &json!(sha256)));

    call(&mut state, media("remove", json!({"item": "media:1"}))).unwrap();
    assert_eq!(call(&mut state, media("list", json!({}))).unwrap()["items"], json!([]));
    let e = call(&mut state, media("remove", json!({"item": "media:1"}))).unwrap_err();
    assert!(e.contains("has no media item media:1"), "{e}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "no part of a pull is left");
}

#[test]
fn a_pull_that_fails_leaves_the_file_that_was_there() {
    let dir = Scratch::new("simee-items");
    let out = file(&dir, "mine.png", b"mine");
    let unknown = |r: &Value| (r["type"] == "read_prototype_media").then_some(("unknown_item", "The prototype has no media item."));
    let (client, _seen) = fake(vec![], keeper(unknown));
    let e = call(&mut state_with(client), media("pull", json!({"item": "media:1", "path": out}))).unwrap_err();
    assert!(e.contains("(unknown_item)"), "{e}");
    assert_eq!(std::fs::read(&out).unwrap(), b"mine");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    // A device that stops short of the size it gave isn't believed.
    let (client, _seen) = fake(vec![], |r| Some(vec![result(r, json!({"mediaData": "", "mediaSize": 4}))]));
    let e = call(&mut state_with(client), media("pull", json!({"item": "media:1", "path": out}))).unwrap_err();
    assert!(e.contains("isn't the item's next bytes"), "{e}");
}

#[test]
fn a_pick_is_answered_with_items_made_of_the_files() {
    let dir = Scratch::new("simee-items");
    let (one, two) = (file(&dir, "a.png", PNG), file(&dir, "b.JPG", b"\xff\xd8\xff\xe0 and more of it"));
    let (client, seen) = fake(vec![], keeper(|_| None));
    let mut state = state_with(client);
    let queued = call(&mut state, simulate("mediaLibrary.pick", &[&one, &two])).unwrap();
    assert_eq!((&queued["queued"], &queued["simulated"]), (&json!("mediaLibrary.pick"), &json!(true)), "{queued}");
    assert_eq!(queued["items"].as_array().unwrap().len(), 2);
    call(&mut state, simulate("camera.capture", &[&one])).unwrap();
    drop(state);
    let seen = seen.join().unwrap();
    let outcomes: Vec<_> = seen.iter().filter(|r| r["type"] == "queue_prototype_call_outcome").collect();
    assert_eq!(outcomes[0]["outcome"], json!({"result": {"media": ["media:1", "media:2"]}}));
    assert_eq!(outcomes[1]["outcome"], json!({"result": {"media": ["media:3"]}}));
    assert_eq!(seen[1]["mimeType"], "image/png");
    assert!(!seen.iter().any(|r| r.to_string().contains(dir.path().to_str().unwrap())), "no host path reaches the device");
}

#[test]
fn a_voice_note_is_answered_with_an_audio_file() {
    let dir = Scratch::new("simee-items");
    let note = file(&dir, "note.m4a", b"\0\0\0\x20ftypM4A and sound");
    let (client, seen) = fake(vec![], keeper(|_| None));
    let mut state = state_with(client);
    let queued = call(&mut state, simulate("audioRecorder.stop", &[&note])).unwrap();
    assert_eq!((&queued["queued"], &queued["items"][0]["name"]), (&json!("audioRecorder.stop"), &json!("note.m4a")), "{queued}");
    call(&mut state, media("inject", json!({"files": [note]}))).unwrap();
    drop(state);
    let seen = seen.join().unwrap();
    assert_eq!(seen[1]["mimeType"], "audio/mp4");
    let outcome = seen.iter().find(|r| r["type"] == "queue_prototype_call_outcome").unwrap();
    assert_eq!(outcome["outcome"], json!({"result": {"media": ["media:1"]}}));

    let bad = |call: &str, path: &PathBuf| parse(&simulate(call, &[path])).unwrap_err();
    let picture = file(&dir, "a.png", PNG);
    let fake = file(&dir, "fake.mp3", PNG);
    let big = file(&dir, "big.m4a", b"\0\0\0\x20ftypM4A ");
    std::fs::OpenOptions::new().write(true).open(&big).unwrap().set_len(33_554_433).unwrap();
    for (e, want) in [
        (bad("audioRecorder.stop", &picture), "to .m4a, .mp3 or .ogg files"),
        (bad("audioRecorder.stop", &fake), "aren't audio/mpeg"),
        (bad("audioRecorder.stop", &big), "at most 33554432"),
        (bad("mediaLibrary.pick", &note), ".mp4 or .webm files"),
        (bad("camera.capture", &note), ".mp4 or .webm files"),
    ] {
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn what_is_injected_can_be_written_where_a_spec_reads_it() {
    let dir = Scratch::new("simee-items");
    let one = file(&dir, "a.png", PNG);
    let (client, seen) = fake(vec![], keeper(|_| None));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    let put = call(&mut state, media("inject", json!({"files": [one], "into": "/data/photo"}))).unwrap();
    assert_eq!((&put["into"], &put["revision"]), (&json!("/data/photo"), &json!(2)), "{put}");
    call(&mut state, media("inject", json!({"files": [one, one], "into": "/data/photos"}))).unwrap();
    // A pointer the data has no place for: the file doesn't stay behind.
    let e = call(&mut state, media("inject", json!({"files": [one], "into": "/data/no/such/place"}))).unwrap_err();
    assert!(e.contains("the patch fails at"), "{e}");
    assert_eq!(call(&mut state, media("list", json!({}))).unwrap()["items"].as_array().unwrap().len(), 3);
    drop(state);
    let ops: Vec<_> = seen.join().unwrap().into_iter().filter(|r| r["type"] == "patch_prototype").map(|r| r["ops"].clone()).collect();
    assert_eq!(ops[0][0]["value"]["asset"], "media:1");
    assert_eq!(ops[1][0]["value"][1]["asset"], "media:3");
}

#[test]
fn a_step_that_fails_takes_the_other_files_back() {
    let dir = Scratch::new("simee-items");
    let (one, two) = (file(&dir, "a.png", PNG), file(&dir, "b.png", PNG));
    let second = |r: &Value| (r["name"] == "b.png").then_some(("media_limit", "At most 64 media items."));
    let (client, seen) = fake(vec![], keeper(second));
    let mut state = state_with(client);
    let e = call(&mut state, simulate("mediaLibrary.pick", &[&one, &two])).unwrap_err();
    assert!(e.contains("(media_limit)") && e.contains("b.png") && e.contains("none of the files"), "{e}");
    drop(state);
    let sent = kinds(seen.join().unwrap());
    assert_eq!(sent, ["list_prototype_media", "put_prototype_media_item", "put_prototype_media_item", "remove_prototype_media"]);

    let queue = |r: &Value| (r["type"] == "queue_prototype_call_outcome").then_some(("", "Declare camera in requires.platform"));
    let (client, seen) = fake(vec![], keeper(queue));
    let mut state = state_with(client);
    let e = call(&mut state, simulate("camera.capture", &[&one])).unwrap_err();
    assert!(e.contains("Declare camera"), "{e}");
    drop(state);
    assert_eq!(kinds(seen.join().unwrap()).last().unwrap(), "remove_prototype_media");
}

#[test]
fn a_device_without_items_is_asked_before_an_upload() {
    let dir = Scratch::new("simee-items");
    let one = file(&dir, "a.png", PNG);
    let (client, seen) = fake(vec!["put_prototype_asset_begin", "show_prototype"], keeper(|_| None));
    let mut state = state_with(client);
    let e = call(&mut state, simulate("camera.capture", &[&one])).unwrap_err();
    assert!(e.contains("doesn't decode `list_prototype_media`: update the CtrlProxy app"), "{e}");
    drop(state);
    assert!(seen.join().unwrap().is_empty());
}

#[test]
fn files_and_parameters_are_checked_before_the_device() {
    let dir = Scratch::new("simee-items");
    let bad = |p: Value| parse(&p).unwrap_err();
    let one = file(&dir, "a.png", PNG);
    let fake = file(&dir, "fake.jpg", PNG);
    let empty = file(&dir, "empty.png", b"");
    let big = file(&dir, "big.png", PNG);
    std::fs::OpenOptions::new().write(true).open(&big).unwrap().set_len(33_554_433).unwrap();
    for (path, want) in [
        (&fake, "aren't image/jpeg"),
        (&empty, "(empty)"),
        (&big, "at most 33554432"),
        (&dir.path().join("gone.png"), "can't read"),
        (&dir.path().join("a.gif"), "1 to 64 absolute paths"),
    ] {
        let e = bad(simulate("mediaLibrary.pick", &[path]));
        assert!(e.contains(want), "{e}");
    }
    assert!(bad(simulate("camera.capture", &[&one, &one])).contains("exactly one absolute path"));
    for (p, want) in [
        (json!({"action": "media", "op": "list"}), "needs `id`"),
        (json!({"action": "media", "id": "home"}), "needs `op`"),
        (media("copy", json!({})), "unknown `op`"),
        (media("list", json!({"item": "media:1"})), "takes no `item`"),
        (media("pull", json!({"item": "media:1", "path": "here.png"})), "absolute path"),
        (media("pull", json!({"path": "/tmp/here.png"})), "needs `item`"),
        (media("inject", json!({"files": [], "into": "/data/a"})), "needs `files`"),
        (media("inject", json!({"files": [one], "into": "/state/a"})), "pointer into the prototype's data"),
        (json!({"action": "status", "op": "list"}), "`op` is for `action: media` only"),
    ] {
        let e = bad(p);
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn a_spec_or_a_patch_that_names_an_item_is_refused() {
    let mut named = spec("one");
    named["data"]["photo"] = json!({"asset": "media:0b0c"});
    let e = parse(&json!({"action": "show", "spec": named})).unwrap_err();
    assert!(e.contains("invalid spec at data.photo.asset: a spec can't name a device media item"), "{e}");
    let ops = json!([{"op": "add", "path": "/data/photo", "value": "media:0b0c"}]);
    let e = parse(&json!({"action": "patch", "id": "home", "patch": ops})).unwrap_err();
    assert!(e.contains("patch[0].value"), "{e}");
}
