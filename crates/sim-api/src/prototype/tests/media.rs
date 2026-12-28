//! Media files on their way to a fake device (#4053): by the socket, by the app's container, and refused.

use sim_core::prototype_agent::{COMMIT_FILE, LEFT_FILE, MEDIA_DIR};
use sim_core::scratch::Scratch;
use sim_prototype::asset::CHUNK_BYTES;
use sim_prototype::media_upload::{MAX_CAPTION_BYTES, MAX_COUNT, MAX_MEDIA_BYTES};

use super::*;

const BY_SOCKET: &[&str] =
    &["put_prototype_asset_begin", "put_prototype_asset_chunk", "put_prototype_asset_commit", "put_prototype_asset_abort"];
const BY_FILE: &[&str] =
    &["put_prototype_asset_begin", "put_prototype_asset_chunk", "put_prototype_asset_commit", "put_prototype_asset_abort", COMMIT_FILE];

/// An MP4's first bytes and enough others for two chunks.
fn clip() -> Vec<u8> {
    let mut clip = b"\0\0\0\x18ftypisom".to_vec();
    clip.resize(CHUNK_BYTES + 5, 7);
    clip
}

fn show(files: Value) -> Value {
    json!({"action": "show", "spec": spec("a"), "assets": files})
}

fn kinds(seen: Seen) -> Vec<String> {
    seen.join().unwrap().iter().map(|r| r["type"].as_str().unwrap().trim_start_matches("put_prototype_asset_").to_owned()).collect()
}

fn refused(request: &Value, code: &str, why: &str) -> Vec<Value> {
    vec![result(request, json!({"success": false, "error": why, "mediaCode": code}))]
}

#[test]
fn an_agent_with_no_container_takes_media_in_chunks() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, clip()).unwrap();
    let (agent, seen) = fake_agent_with(BY_FILE, |r| Some(vec![result(r, json!({}))]));
    let mut state = on_agent(agent);
    let shown = call(&mut state, show(json!([{"id": "clip", "path": path}]))).unwrap();
    assert_eq!((&shown["uploaded"], &shown["media_sent"]), (&json!(["clip"]), &json!("chunks")), "{shown}");
    drop(state);
    assert_eq!(kinds(seen), ["begin", "chunk", "chunk", "commit", "show_prototype"]);
}

#[test]
fn an_app_on_a_simulator_gets_the_file_in_its_container_and_only_its_name_on_the_socket() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, clip()).unwrap();
    let container = dir.path().join("container");
    let folder = container.join(MEDIA_DIR);
    let there = folder.clone();
    let (agent, seen) = fake_agent_with(BY_FILE, move |r| {
        if r["type"] == "put_prototype_asset_commit" {
            // The agent takes the file away, as it does when it is right.
            let left = there.join(r["file"].as_str().unwrap());
            assert!(std::fs::read(&left).unwrap() == clip(), "the whole file is there before the commit");
            std::fs::rename(left, there.join("media-1")).unwrap();
        }
        Some(vec![result(r, json!({}))])
    });
    let mut state = on_agent(agent.in_container(Some(&container)));
    let shown = call(&mut state, show(json!([{"id": "clip", "path": path}]))).unwrap();
    assert_eq!(shown["media_sent"], "file", "{shown}");
    drop(state);
    let seen = seen.join().unwrap();
    assert_eq!(seen.len(), 3, "no chunk crosses the socket: {:?}", seen.iter().map(|r| &r["type"]).collect::<Vec<_>>());
    assert!(seen[1]["file"].as_str().unwrap().ends_with(LEFT_FILE));
    let kept: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(kept, ["media-1"]);
}

#[test]
fn a_refused_commit_leaves_no_file_and_names_its_reason() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, clip()).unwrap();
    let container = dir.path().join("container");
    let (agent, seen) = fake_agent_with(BY_FILE, |r| {
        Some(match r["type"].as_str().unwrap() {
            "put_prototype_asset_commit" => refused(r, "sha256_mismatch", "Media bytes do not match the declared sha256."),
            _ => vec![result(r, json!({}))],
        })
    });
    let mut state = on_agent(agent.in_container(Some(&container)));
    let e = call(&mut state, show(json!([{"id": "clip", "path": path}]))).unwrap_err();
    assert!(e.contains("do not match the declared sha256. (sha256_mismatch)") && e.contains("asset `clip`"), "{e}");
    drop(state);
    assert_eq!(kinds(seen), ["begin", "commit", "abort"], "the prototype isn't shown without its file");
    assert_eq!(std::fs::read_dir(container.join(MEDIA_DIR)).unwrap().count(), 0);
}

#[test]
fn a_full_device_is_told_apart_and_sent_nothing() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, clip()).unwrap();
    for code in ["count_limit", "total_limit"] {
        let (client, seen) = fake(vec![], move |r| Some(refused(r, code, "No room.")));
        let mut state = state_with(client);
        let e = call(&mut state, show(json!([{"id": "clip", "path": path}]))).unwrap_err();
        assert!(e.contains(&format!("CtrlProxy: No room. ({code})")), "{e}");
        drop(state);
        assert_eq!(kinds(seen), ["begin"]);
    }
    // A code this host doesn't know is not repeated.
    let (client, _seen) = fake(vec![], |r| Some(refused(r, "anything at all", "No.")));
    let e = call(&mut state_with(client), show(json!([{"id": "clip", "path": path}]))).unwrap_err();
    assert!(e.contains("CtrlProxy: No. (while"), "{e}");
}

/// The file is read again as it is sent: another one in its place never reaches the commit.
#[test]
fn a_file_that_changes_while_it_is_sent_is_ended_on_the_device() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, clip()).unwrap();
    let other = path.clone();
    let (agent, seen) = fake_agent_with(BY_SOCKET, move |r| {
        if r["type"] == "put_prototype_asset_begin" {
            let mut changed = clip();
            changed[CHUNK_BYTES] = 8;
            std::fs::write(&other, changed).unwrap();
        }
        Some(vec![result(r, json!({}))])
    });
    let mut state = on_agent(agent);
    let e = call(&mut state, show(json!([{"id": "clip", "path": path}]))).unwrap_err();
    assert!(e.contains("(sha256_mismatch)"), "{e}");
    drop(state);
    assert_eq!(kinds(seen), ["begin", "chunk", "chunk", "abort"]);
}

#[test]
fn an_agent_that_takes_no_media_says_to_rebuild_it() {
    let dir = Scratch::new("simee-media");
    let path = dir.path().join("words.vtt");
    std::fs::write(&path, "WEBVTT\n").unwrap();
    let (agent, seen) = fake_agent(|r| Some(vec![result(r, json!({}))]));
    let mut state = on_agent(agent);
    let e = call(&mut state, show(json!([{"id": "words", "path": path}]))).unwrap_err();
    assert!(e.contains("doesn't decode `put_prototype_asset_begin`: rebuild it"), "{e}");
    drop(state);
    assert!(seen.join().unwrap().is_empty());
}

#[test]
fn media_over_a_limit_is_refused_before_the_device() {
    let dir = Scratch::new("simee-media");
    // Sparse files: only their length is real.
    let sized = |name: &str, head: &[u8], size: u64| {
        let path = dir.path().join(name);
        std::fs::write(&path, head).unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(size).unwrap();
        path
    };
    let bad = |files: Value| parse(&show(files)).unwrap_err();
    let big = sized("big.mp4", b"\0\0\0\x18ftypisom", MAX_MEDIA_BYTES + 1);
    assert!(bad(json!([{"id": "a", "path": big}])).contains("at most 67108864"));
    let words = sized("words.vtt", b"WEBVTT\n", MAX_CAPTION_BYTES + 1);
    assert!(bad(json!([{"id": "a", "path": words}])).contains("at most 262144"));
    let small = sized("small.mp4", b"\0\0\0\x18ftypisom", 100);
    let many: Vec<Value> = (0..=MAX_COUNT).map(|i| json!({"id": format!("a{i}"), "path": small})).collect();
    assert!(bad(json!(many)).contains("at most 16 video, audio and caption files"));
}
