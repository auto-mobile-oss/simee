//! `/recording/<ticket>/<path>`: a recording's files for a player in a page, over real loopback sockets,
//! from a recording on disk.

use sim_recording::recording::files::Sealed;
use sim_recording::recording::{Clock as RecordingClock, Device, Origin, RecordingStore, State, Video, VideoState};

use super::*;
use crate::recording_files::MAX_TRANSFERS;
use crate::tickets::{TICKET_IDLE, TICKET_MAX};

const VIDEO: &str = "video/seg-000000.m4s";
/// More than the sockets hold, so a transfer still runs while its client doesn't read.
const BIG: usize = 24 << 20;

/// A server with a token, and recordings on disk behind its fake backend.
struct Player {
    rig: Rig,
    token: String,
    clock: Clock,
    store: RecordingStore,
    scratch: Scratch,
}

/// What one request got.
struct Got {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// A finished recording of `device` in `store`, whose video stays segments: its id and directory.
fn recorded(store: &RecordingStore, device: &str) -> (String, PathBuf) {
    let device = Device { id: device.into(), ..Device::default() };
    let made = store.create(device, Origin::default(), RecordingClock::start("CLOCK_MONOTONIC", 0, 1)).expect("create");
    let (id, dir) = (made.manifest.id, made.dir);
    std::fs::create_dir_all(dir.join("video")).expect("video");
    std::fs::create_dir_all(dir.join("attachments")).expect("attachments");
    std::fs::write(dir.join(VIDEO), b"0123456789").expect("segment");
    // As a take seals it: this is no whole segment by its boxes.
    store.seal(&made.manifest.device.id, &id, vec![Sealed::of_bytes(VIDEO, b"0123456789")]).expect("seal");
    std::fs::write(dir.join("events.jsonl"), b"{\"t\":1,\"text\":\"hunter2\"}\n").expect("events");
    std::fs::write(dir.join("attachments/a b.html"), b"<script>1</script>").expect("attachment");
    settle(store, &made.manifest.device.id, &id);
    (id, dir)
}

fn settle(store: &RecordingStore, device: &str, id: &str) {
    let change = |m: &mut sim_recording::recording::Manifest| {
        (m.state, m.transcode_off) = (State::Complete, true);
        m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() });
    };
    store.update(device, id, change).expect("update");
    store.settle(device, id).expect("settle");
}

impl Player {
    fn new(tag: &str) -> Player {
        // Most of these clients stop reading on purpose.
        Player::stalling(tag, WAIT)
    }

    fn stalling(tag: &str, stall: Duration) -> Player {
        let scratch = Scratch::new(tag);
        let path = scratch.0.join("state/mcp-token");
        let clock = Clock::default();
        let rig = Rig::with(|c| {
            c.no_auth = false;
            c.token_file = Some(path.clone());
            c.clock = clock.clone();
            c.limits.max_connections = MAX_TRANSFERS + 8;
            c.limits.recheck = Duration::from_millis(20);
            c.limits.stall = stall;
        });
        let token = std::fs::read_to_string(&path).expect("token").trim().to_owned();
        let store = RecordingStore::new(scratch.0.join("recordings"));
        *rig.fake.recordings.lock().expect("recordings") = Some(store.clone());
        Player { rig, token, clock, store, scratch }
    }

    fn ask(&self, args: Value) -> Value {
        self.rig.fake.answer("recording_files", Ok(json!({"id": args["id"], "files": []})));
        let mut client = self.rig.client();
        client.token = Some(self.token.clone());
        client.call("tools/call", modern(json!({"name": "recording_files", "arguments": args}), false))
    }

    /// The path that recording `id`'s files are under, as a client with the token is told.
    fn base(&self, id: &str) -> String {
        path_of(&self.ask(json!({"id": id})))
    }

    /// The same once somebody confirmed `reveal`.
    fn revealed(&self, id: &str) -> String {
        path_of(&self.ask(json!({"id": id, "reveal": true, "confirm": true})))
    }

    fn open(&self, method: &str, target: &str, extra: &str) -> (TcpStream, Got) {
        open(self.rig.running.addr(), method, target, extra)
    }

    fn get(&self, target: &str, extra: &str) -> Got {
        self.send("GET", target, extra)
    }

    fn send(&self, method: &str, target: &str, extra: &str) -> Got {
        let (mut stream, mut got) = self.open(method, target, &format!("Connection: close\r\n{extra}"));
        stream.read_to_end(&mut got.body).expect("body");
        got
    }

    fn until_idle(&self) {
        let deadline = Instant::now() + WAIT;
        while self.rig.running.shared.recordings.active() > 0 {
            assert!(Instant::now() < deadline, "a transfer outlived its client");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn path_of(answer: &Value) -> String {
    let url = answer["result"]["structuredContent"]["url"].as_str().unwrap_or_else(|| panic!("no url: {answer}"));
    assert!(answer["result"]["content"][0]["text"].as_str().is_some_and(|t| t.contains(url)), "the text says the same: {answer}");
    url[url.find("/recording/").expect("path")..].to_owned()
}

/// Sends a request and reads the head of its answer.
fn open(addr: SocketAddr, method: &str, target: &str, extra: &str) -> (TcpStream, Got) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    let host = if extra.contains("Host:") { String::new() } else { format!("Host: {addr}\r\n") };
    write!(stream, "{method} {target} HTTP/1.1\r\n{host}{extra}\r\n").expect("request");
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).expect("head"), 1, "the head ended early: {}", String::from_utf8_lossy(&head));
        head.push(byte[0]);
    }
    let text = String::from_utf8(head).expect("text");
    let mut lines = text.lines();
    let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).expect("status");
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    (stream, Got { status, headers, body: Vec::new() })
}

#[test]
fn a_file_is_served_whole_in_ranges_and_as_a_head() {
    let p = Player::new("rec-ranges");
    let (id, _) = recorded(&p.store, "phone");
    let video = format!("{}{VIDEO}", p.base(&id));
    let whole = p.get(&video, "Origin: https://dashboard.example\r\n");
    assert_eq!((whole.status, whole.body.as_slice()), (200, b"0123456789".as_slice()));
    let etag = whole.header("etag").expect("etag").to_owned();
    for (name, value) in [
        ("content-type", "video/mp4"),
        ("content-length", "10"),
        ("accept-ranges", "bytes"),
        ("access-control-allow-origin", "*"),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
    ] {
        assert_eq!(whole.header(name), Some(value), "{name}");
    }
    assert!(whole.header("access-control-expose-headers").is_some_and(|h| h.contains("ETag") && h.contains("Content-Range")));
    for (range, body, content_range) in
        [("bytes=2-4", "234", "bytes 2-4/10"), ("bytes=8-", "89", "bytes 8-9/10"), ("bytes=-3", "789", "bytes 7-9/10")]
    {
        let part = p.get(&video, &format!("Range: {range}\r\nIf-Range: {etag}\r\n"));
        assert_eq!((part.status, part.body.as_slice()), (206, body.as_bytes()), "{range}");
        assert_eq!((part.header("content-range"), part.header("etag")), (Some(content_range), Some(etag.as_str())));
        assert_eq!(part.header("content-length"), Some(body.len().to_string().as_str()));
    }
    let past = p.get(&video, "Range: bytes=10-\r\n");
    assert_eq!((past.status, past.header("content-range")), (416, Some("bytes */10")));
    let head = p.send("HEAD", &video, "Range: bytes=2-4\r\n");
    assert_eq!((head.status, head.header("content-length"), head.body.len()), (200, Some("10"), 0));
    let preflight = p.send("OPTIONS", &video, "Origin: https://dashboard.example\r\n");
    assert_eq!(preflight.status, 204);
    assert!(preflight.header("access-control-allow-headers").is_some_and(|h| h.contains("If-Range")));
    assert_eq!(p.send("DELETE", &video, "").status, 405);

    // One connection carries one request after the other.
    let (mut stream, first) = p.open("GET", &video, "Range: bytes=0-1\r\n");
    let mut body = [0u8; 2];
    stream.read_exact(&mut body).expect("body");
    write!(stream, "GET {video} HTTP/1.1\r\nHost: x.localhost\r\nRange: bytes=5-5\r\nConnection: close\r\n\r\n").expect("again");
    let mut rest = String::new();
    stream.read_to_string(&mut rest).expect("second");
    assert_eq!((first.status, &body), (206, b"01"));
    assert!(rest.starts_with("HTTP/1.1 206") && rest.ends_with("\r\n\r\n5"), "{rest}");
}

#[test]
fn a_range_of_a_replaced_file_is_never_added_to_the_old_one() {
    let p = Player::new("rec-replaced");
    let (id, dir) = recorded(&p.store, "phone");
    let video = format!("{}{VIDEO}", p.base(&id));
    let old = p.get(&video, "").header("etag").expect("etag").to_owned();
    std::fs::write(dir.join(VIDEO), b"another file").expect("replace");
    p.store.settle("phone", &id).expect("settle");
    let got = p.get(&video, &format!("Range: bytes=2-4\r\nIf-Range: {old}\r\n"));
    assert_eq!((got.status, got.body.as_slice()), (200, b"another file".as_slice()));
    assert_ne!(got.header("etag"), Some(old.as_str()));
    assert_eq!(p.get(&video, &format!("Range: bytes=2-4\r\nIf-Match: {old}\r\n")).status, 412);
}

#[test]
fn a_file_removed_or_replaced_while_it_is_sent_goes_on_as_it_was() {
    let p = Player::new("rec-midway");
    let (id, dir) = recorded(&p.store, "phone");
    let path = dir.join(VIDEO);
    let bytes: Vec<u8> = (0..BIG).map(|i| (i / 4096) as u8).collect();
    std::fs::write(&path, &bytes).expect("a big segment");
    p.store.settle("phone", &id).expect("settle");
    let video = format!("{}{VIDEO}", p.base(&id));
    let midway = |change: &dyn Fn()| {
        let (mut stream, got) = p.open("GET", &video, "Connection: close\r\n");
        assert_eq!((got.status, p.rig.running.shared.recordings.active()), (200, 1), "it is still being sent");
        change();
        let mut body = Vec::new();
        stream.read_to_end(&mut body).expect("the rest");
        assert!(body == bytes, "{} bytes of {BIG}, or others", body.len());
    };
    midway(&|| {
        std::fs::write(dir.join("new"), vec![0xee; BIG]).expect("another");
        std::fs::rename(dir.join("new"), &path).expect("replace");
    });
    std::fs::write(&path, &bytes).expect("back");
    midway(&|| p.store.delete("phone", &id).expect("delete"));
    assert_eq!(p.get(&video, "").status, 404, "the recording is gone");
}

/// Whatever is asked for is compared with the listing: no part of it reaches a path.
#[test]
fn only_the_recordings_own_listed_files_are_served() {
    let p = Player::new("rec-paths");
    let (id, dir) = recorded(&p.store, "phone");
    let (other, _) = recorded(&p.store, "tablet");
    std::fs::write(p.scratch.0.join("recordings/secret.json"), b"secret").expect("outside");
    let base = p.revealed(&id);
    for path in [
        "",
        "../secret.json",
        "../../secret.json",
        "..%2f..%2fsecret.json",
        "%2e%2e/%2e%2e/secret.json",
        "video/../manifest.json",
        "video%2Fseg-000000.m4s",
        "video//seg-000000.m4s",
        "video",
        "/etc/passwd",
        "//etc/passwd",
        &format!("../{other}/manifest.json"),
        &format!("../../tablet/{other}/manifest.json"),
        // There, and not the recording's.
        "manifest.lock",
        "files.jsonl",
        "seal.lock",
    ] {
        let got = p.get(&format!("{base}{path}"), "");
        assert_eq!(got.status, 404, "{path}: {}", String::from_utf8_lossy(&got.body));
        assert!(!String::from_utf8_lossy(&got.body).contains("secret"), "{path}");
    }
    assert_eq!(p.get(&format!("{base}attachments/a%20b.html"), "").header("content-type"), Some("application/octet-stream"));
    #[cfg(unix)]
    {
        let outside = p.scratch.0.join("recordings");
        std::os::unix::fs::symlink(outside.join("secret.json"), dir.join("video/seg-000001.m4s")).expect("link");
        std::os::unix::fs::symlink(&outside, dir.join("attachments/out")).expect("link");
        // A listed file with a link of the same size put in its place.
        std::fs::write(outside.join("ten"), b"stolen 10!").expect("outside");
        std::fs::remove_file(dir.join(VIDEO)).expect("remove");
        std::os::unix::fs::symlink(outside.join("ten"), dir.join(VIDEO)).expect("link");
        for path in ["video/seg-000001.m4s", "attachments/out/secret.json", VIDEO] {
            assert_eq!(p.get(&format!("{base}{path}"), "").status, 404, "{path}");
        }
    }
    let _ = dir;
}

#[test]
fn a_ticket_opens_what_the_call_that_got_it_could_show() {
    let p = Player::new("rec-reveal");
    let (id, _) = recorded(&p.store, "phone");
    let held = ["events.jsonl", "attachments/a%20b.html"];
    let base = p.base(&id);
    for path in held {
        let got = p.get(&format!("{base}{path}"), "");
        let body = String::from_utf8_lossy(&got.body);
        assert!(got.status == 403 && body.contains("reveal") && !body.contains("hunter2"), "{path}: {body}");
    }
    assert_eq!(p.get(&format!("{base}manifest.json"), "").status, 200);
    // Without a confirmation there is no answer, and so no ticket.
    let asked = p.ask(json!({"id": id, "reveal": true}));
    assert!(!asked.to_string().contains("/recording/"), "{asked}");
    let base = p.revealed(&id);
    for path in held {
        assert_eq!(p.get(&format!("{base}{path}"), "").status, 200, "{path}");
    }
}

#[test]
fn a_running_recording_gives_its_sealed_files_only() {
    let p = Player::new("rec-live");
    let (id, dir) = recorded(&p.store, "phone");
    p.store.update("phone", &id, |m| m.state = State::Recording).expect("update");
    std::fs::write(dir.join("device_state.jsonl"), b"{\"t\":1}\n").expect("a growing track");
    std::fs::write(dir.join("video/index.jsonl"), b"{\"seq\":0}\n").expect("a growing index");
    let base = p.base(&id);
    // Without a transcode a closed segment is the video's final form.
    let piece = p.get(&format!("{base}{VIDEO}"), "");
    assert_eq!((piece.status, piece.body.as_slice()), (200, b"0123456789".as_slice()));
    p.store.update("phone", &id, |m| m.transcode_off = false).expect("update");
    // With one the video is listed in its final form; what may still change isn't served.
    for path in ["manifest.json", "device_state.jsonl", "video/index.jsonl", VIDEO] {
        assert_eq!(p.get(&format!("{base}{path}"), "").status, 404, "{path}");
    }
    let base = p.revealed(&id);
    assert_eq!(p.get(&format!("{base}attachments/a%20b.html"), "").status, 200, "sealed while it records");
}

#[test]
fn a_wrong_expired_or_revoked_ticket_and_a_foreign_host_are_refused() {
    let p = Player::new("rec-tickets");
    let (id, _) = recorded(&p.store, "phone");
    let base = p.base(&id);
    let video = format!("{base}{VIDEO}");
    let bearer = format!("Authorization: Bearer {}\r\n", p.token);
    for target in [format!("/recording/{}/{VIDEO}", "0".repeat(64)), format!("/recording/x/{VIDEO}"), format!("/recording/{VIDEO}")] {
        let got = p.get(&target, &bearer);
        assert_eq!(got.status, 403, "{target}: a bearer token is no ticket");
        assert_eq!(got.header("access-control-allow-origin"), Some("*"));
    }
    // DNS rebinding, ticket or not.
    assert_eq!(p.get(&video, "Host: rebind.example\r\n").status, 403);
    assert_eq!(p.get(&video, "").status, 200);
    // Used all along, it lasts an hour; unused, less.
    let unused = format!("{}{VIDEO}", p.base(&id));
    let step = TICKET_MAX / 8;
    for _ in 0..7 {
        p.clock.advance(step);
        assert_eq!(p.get(&video, "").status, 200);
    }
    assert_eq!(p.get(&unused, "").status, 403);
    p.clock.advance(step);
    assert_eq!(p.get(&video, "").status, 403, "it lasts an hour");

    let p = Player::new("rec-revoked");
    let (id, _) = recorded(&p.store, "phone");
    let video = format!("{}{VIDEO}", p.base(&id));
    assert_eq!(p.get(&video, "").status, 200);
    std::fs::write(p.scratch.0.join("state/mcp-token"), "a-rotated-token-0123456789-abcdefghij\n").expect("rewrite");
    assert_eq!(p.get(&video, "").status, 403, "a revoked token's ticket opens nothing");
}

#[test]
fn a_transfer_ends_with_its_token_and_only_so_many_run_at_once() {
    let p = Player::new("rec-bounds");
    let (id, dir) = recorded(&p.store, "phone");
    std::fs::write(dir.join(VIDEO), vec![7; BIG]).expect("a big segment");
    p.store.settle("phone", &id).expect("settle");
    let video = format!("{}{VIDEO}", p.base(&id));
    let mut running: Vec<TcpStream> = (0..MAX_TRANSFERS)
        .map(|_| {
            let (stream, got) = p.open("GET", &video, "");
            assert_eq!(got.status, 200);
            stream
        })
        .collect();
    let full = p.get(&video, "");
    assert_eq!((full.status, full.header("retry-after")), (503, Some("1")));
    let mut last = running.pop().expect("one");
    drop(running);
    std::fs::write(p.scratch.0.join("state/mcp-token"), "a-rotated-token-0123456789-abcdefghij\n").expect("rewrite");
    std::thread::sleep(Duration::from_millis(40));
    let mut body = Vec::new();
    // Closed short of its length, however that reads.
    let _ = last.read_to_end(&mut body);
    assert!(body.len() < BIG, "the transfer outlived its token");
    p.until_idle();
}

#[test]
fn a_call_that_goes_on_from_a_cursor_gets_no_ticket() {
    let p = Player::new("rec-cursor");
    let (id, _) = recorded(&p.store, "phone");
    assert!(p.ask(json!({"id": id, "since": 0}))["result"]["structuredContent"]["url"].is_string());
    let later = p.ask(json!({"id": id, "since": 3}));
    assert!(!later.to_string().contains("/recording/"), "{later}");
}

/// A big answer is kept in a file; the ticket isn't.
#[test]
fn the_ticket_of_a_big_answer_is_in_the_reply_only() {
    let p = Player::new("rec-big");
    let (id, _) = recorded(&p.store, "phone");
    let files: Vec<Value> = (0..3_000).map(|i| json!({"path": format!("audio/seg-{i:06}.pcm"), "bytes": 1})).collect();
    p.rig.fake.answer("recording_files", Ok(json!({"id": id, "files": files})));
    let mut client = p.rig.client();
    client.token = Some(p.token.clone());
    let answer = client.call("tools/call", modern(json!({"name": "recording_files", "arguments": {"id": id}}), false));
    let result = &answer["result"];
    let url = result["structuredContent"]["url"].as_str().unwrap_or_else(|| panic!("no url: {answer}")).to_owned();
    let content = result["content"].as_array().expect("content");
    assert!(content.iter().any(|b| b["text"].as_str().is_some_and(|t| t.contains(&url))), "{answer}");
    let link = content.iter().find(|b| b["type"] == "resource_link").expect("a link")["uri"].clone();
    let kept = client.call("resources/read", modern(json!({"uri": link}), false));
    assert!(kept.to_string().contains("seg-000000.pcm") && !kept.to_string().contains("/recording/"));
    assert_eq!(p.get(&format!("{}{VIDEO}", &url[url.find("/recording/").expect("path")..]), "").status, 200);
}

/// The manifest a plain ticket gets is the redacted bundle's, a file of its own with its own length and tag.
#[test]
fn a_plain_tickets_manifest_is_redacted_and_a_revealed_ones_is_as_recorded() {
    use sim_recording::recording::{Attachment, ClientTrack, Manifest};
    let p = Player::new("rec-manifest");
    let (id, dir) = recorded(&p.store, "phone");
    let change = |m: &mut Manifest| {
        m.label = Some("demo in /Users/zelda/apps".into());
        m.attachments.push(Attachment { name: "a b".into(), path: "attachments/a b.html".into(), ..Attachment::default() });
        let label = Some("password=hunter2".into());
        m.tracks.client.push(ClientTrack { name: "steps".into(), label, file: "client/steps.jsonl".into(), ..ClientTrack::default() });
    };
    p.store.update("phone", &id, change).expect("update");
    let raw = std::fs::read(dir.join("manifest.json")).expect("manifest");
    let (plain, revealed) = (format!("{}manifest.json", p.base(&id)), format!("{}manifest.json", p.revealed(&id)));
    let got = p.get(&plain, "");
    let text = String::from_utf8(got.body.clone()).expect("text");
    assert_eq!(got.status, 200, "{text}");
    assert!(!text.contains("zelda") && !text.contains("hunter2") && !text.contains("a b.html"), "{text}");
    let m = Manifest::parse(&got.body).expect("a manifest");
    assert_eq!((m.redaction.state.as_str(), m.label.as_deref(), m.tracks.client.len()), ("redacted", Some("demo in ~/apps"), 1));
    let etag = got.header("etag").expect("etag").to_owned();
    assert_eq!(got.header("content-length"), Some(got.body.len().to_string().as_str()));
    let head = p.send("HEAD", &plain, "");
    assert_eq!((head.header("content-length"), head.header("etag")), (got.header("content-length"), Some(etag.as_str())));
    let part = p.get(&plain, &format!("Range: bytes=-9\r\nIf-Range: {etag}\r\n"));
    assert_eq!((part.status, part.body.as_slice()), (206, &got.body[got.body.len() - 9..]));
    let full = p.get(&revealed, "");
    assert!(full.body == raw && full.header("etag") != Some(etag.as_str()));
}

/// A client that reads a little now and then, or nothing, doesn't hold its place.
#[test]
fn a_trickling_or_stalled_client_loses_its_place() {
    let p = Player::stalling("rec-slow", Duration::from_millis(100));
    let (id, dir) = recorded(&p.store, "phone");
    std::fs::write(dir.join(VIDEO), vec![7; BIG]).expect("a big segment");
    p.store.settle("phone", &id).expect("settle");
    let video = format!("{}{VIDEO}", p.base(&id));
    let (stalled, got) = p.open("GET", &video, "");
    assert_eq!(got.status, 200);
    p.until_idle();
    drop(stalled);
    let (mut trickling, _) = p.open("GET", &video, "");
    let begun = Instant::now();
    let mut some = [0; 512];
    while p.rig.running.shared.recordings.active() > 0 {
        assert!(begun.elapsed() < WAIT, "a trickling client kept its place");
        let _ = trickling.read(&mut some);
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A transfer longer than a ticket lasts unused leaves the ticket usable.
#[test]
fn a_long_transfer_keeps_its_ticket() {
    let p = Player::new("rec-long");
    let (id, dir) = recorded(&p.store, "phone");
    std::fs::write(dir.join(VIDEO), vec![7; BIG]).expect("a big segment");
    p.store.settle("phone", &id).expect("settle");
    let video = format!("{}{VIDEO}", p.base(&id));
    let (mut stream, _) = p.open("GET", &video, "Connection: close\r\n");
    let mut some = vec![0; BIG / 4];
    for _ in 0..3 {
        p.clock.advance(TICKET_IDLE * 2 / 5);
        std::thread::sleep(Duration::from_millis(30));
        stream.read_exact(&mut some).expect("more");
    }
    assert_eq!(p.get(&video, "Range: bytes=0-0\r\n").status, 206, "in use, 12 minutes after its last request");
}

/// `recording_files` may run as a task: its answer then comes in a notification, which binds the ticket too.
#[test]
fn a_ticket_that_a_task_answers_with_opens() {
    let p = Player::new("rec-task");
    let (id, _) = recorded(&p.store, "phone");
    p.rig.fake.answer("recording_files", Ok(json!({"id": id, "files": []})));
    let gate = p.rig.fake.gate("recording_files");
    let client = || {
        let mut client = p.rig.client();
        client.token = Some(p.token.clone());
        client
    };
    let made = client().call("tools/call", modern(json!({"name": "recording_files", "arguments": {"id": id}}), true));
    let task = made["result"]["taskId"].as_str().unwrap_or_else(|| panic!("no task: {made}")).to_owned();
    let mut hears = client();
    let params = modern(json!({"notifications": {"taskIds": [task]}}), true);
    let listen = json!({"jsonrpc": "2.0", "id": "sub", "method": "subscriptions/listen", "params": params});
    let headers = mirrored_headers(&listen);
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hears.write_request("POST", &headers, listen.to_string().as_bytes());
    assert_eq!(hears.read_head().0, 200);
    hears.event("notifications/subscriptions/acknowledged");
    gate.release();
    let note = hears.event("notifications/tasks");
    let base = path_of(&json!({"result": note["params"]["result"]}));
    assert_eq!(p.get(&format!("{base}{VIDEO}"), "").status, 200);
    // The answer to a request binds as well, whichever comes first.
    let got = client().call("tasks/get", modern(json!({"taskId": task}), true));
    assert_eq!(path_of(&json!({"result": got["result"]["result"]})), base);
}
