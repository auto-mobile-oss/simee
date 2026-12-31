//! The corpus' small recordings (#6294): about 2.6 s of a phone each, one for each state and form that
//! docs/recording-format.md names.
//!
//! - `segments`: H.264 segments that wait for their transcode.
//! - `segments-init-change`: the phone turns, so its picture has another size and a second init segment.
//! - `transcoding`: a transcode that died: its state, its part of a WebM and its working files are left.
//! - `webm`: what a player usually gets, with sound, and two tracks of the program that drove the phone (#6296).
//! - `failed`: the transcode failed, so the segments are the video for good.
//! - `partial`: the recorder died: torn last lines, a segment no line names, indexes missing or cut short.
//! - `ring-save`: saved from a ring, so the segments' own times start far from 0.
//! - `audio-pcm`: segments, and sound as PCM with a gap in it and two sample rates.
//! - `both-video-forms`: a WebM, and the segments it was made of, which nothing has removed yet.
//! - `unknown-fields`: what a newer simee may add: fields everywhere, a track, an event and an attachment.

use simee_recording::recording::{Clock, audio, client};

use super::*;

/// The picture upright, and turned.
const UPRIGHT: (usize, usize) = (108, 192);
const TURNED: (usize, usize) = (192, 108);
const FRAMES: i64 = 78;
/// The frame that `segments-init-change` turns at.
const TURN: i64 = 40;
/// Where the ring's clock was when the saved clip began.
const RING_NS: i64 = 372_413_007_219;
const PCM_RATE: u32 = 8_000;
const OPUS_RATE: u32 = 48_000;

const NAMES: [(&str, &str); 10] = [
    ("segments", "6301"),
    ("segments-init-change", "6302"),
    ("transcoding", "6303"),
    ("webm", "6304"),
    ("failed", "6305"),
    ("partial", "6306"),
    ("ring-save", "6307"),
    ("audio-pcm", "6308"),
    ("both-video-forms", "6309"),
    ("unknown-fields", "6310"),
];

pub fn make(ffmpeg: &Path, root: &Path) -> Res<()> {
    for (name, id) in NAMES {
        one(ffmpeg, root, name, id)?;
    }
    Ok(())
}

fn picture((w, h): (usize, usize), turned: bool, n: i64) -> Picture {
    let mut p = Picture::new(w, h, if turned { INNER_BG } else { OUTER_BG });
    for (i, c) in CORNERS.into_iter().enumerate() {
        let size = if i == 0 { 20 } else { 10 };
        let (right, bottom) = (i == 1 || i == 2, i >= 2);
        p.rect(if right { w - size } else { 0 }, if bottom { h - size } else { 0 }, size, size, c);
    }
    let ms = Spec::frame_ns(n) / MS;
    p.text(30, 4, &format!("{}.{:03}", ms / 1000, ms % 1000));
    for i in 0..CELLS {
        let (x, size, y) = cell(w, h, i);
        let on = match i {
            0 => true,
            1 => false,
            2 => turned,
            _ => n >> (CELLS - 1 - i) & 1 == 1,
        };
        p.rect(x, y, size, CELL_H, if on { WHITE } else { BLACK });
    }
    p
}

/// A square wave of 440 Hz, `ms` long, both channels.
fn tone(rate: u32, ms: i64) -> Vec<i16> {
    let half = rate / 880;
    (0..rate * ms as u32 / 1000).flat_map(|i| [if (i / half).is_multiple_of(2) { 3_000 } else { -3_000 }; 2]).collect()
}

fn one(ffmpeg: &Path, root: &Path, name: &'static str, id: &str) -> Res<()> {
    let dir = fresh_dir(root, name)?;
    let ios = matches!(name, "webm" | "audio-pcm");
    let ring = name == "ring-save";
    let turn = if name == "segments-init-change" { TURN } else { FRAMES };
    // A take's first frame is a little after its start, a save starts with its first.
    let frame_ns = |n: i64| if ring { Spec::frame_ns(n) - Spec::frame_ns(0) } else { Spec::frame_ns(n) };
    let base = if ring { tick_floor_ns(RING_NS as u64, TIMESCALE) } else { 0 };
    let span_ns = frame_ns(FRAMES);

    let has_webm = matches!(name, "webm" | "both-video-forms" | "transcoding");
    let has_segments = name != "webm";
    let mut bytes = 0;
    if has_segments {
        let mut runs = vec![Stretch { size: UPRIGHT, first: 0, end: turn }];
        if turn < FRAMES {
            runs.push(Stretch { size: TURNED, first: turn, end: FRAMES });
        }
        let pts = |n: i64| if ring { RING_NS + frame_ns(n) } else { frame_ns(n) };
        let times = Times { pts: &pts, base_ns: ring.then_some(base) };
        let shot = |n: i64| picture(if n < turn { UPRIGHT } else { TURNED }, n >= turn, n);
        bytes = segments(ffmpeg, &dir, &runs, &times, shot)?;
        check_segments(ffmpeg, &dir, &runs, |n| n >= turn)?;
    }
    if has_webm {
        let file = dir.join("video.webm");
        encode_with(ffmpeg, UPRIGHT, &webm_args(2), &file, (0..FRAMES).map(|n| picture(UPRIGHT, false, n)))?;
        if name == "webm" {
            add_sound(ffmpeg, &dir, &file)?;
        }
        read_cells(ffmpeg, &file, UPRIGHT, 0..FRAMES, |_| (false, (0, 0), UPRIGHT))?;
        bytes = fs::metadata(&file)?.len();
    }

    let mut m = manifest(&dir, name, id, ios, span_ns)?;
    m["video"] = json!({
        "state": "segments", "codec": "h264", "width": UPRIGHT.0, "height": UPRIGHT.1, "max_size": UPRIGHT.1,
        "max_size_requested": UPRIGHT.1, "offset_ns": frame_ns(0), "tfdt_base_ns": base, "fps_max": FPS, "keyframe_interval_ms": 1000,
        "bitrate_min_bps": null, "bytes": bytes, "shared_encoder": ring, "transcode": {"preset": "size", "tool": "", "seconds": 0.0},
    });
    let webm = |m: &mut Value| {
        m["video"]["state"] = "webm".into();
        m["video"]["codec"] = "vp9".into();
        m["video"]["file"] = "video.webm".into();
        m["video"]["transcode"]["tool"] = "ffmpeg".into();
    };
    match name {
        "transcoding" => {
            m["video"]["state"] = "transcoding".into();
            m["video"]["bytes"] = video_bytes(&dir)?.into();
            // Killed halfway through its first pass over the segments.
            let whole = fs::read(dir.join("video.webm"))?;
            fs::write(dir.join("video.webm.part"), &whole[..whole.len() / 4])?;
            fs::remove_file(dir.join("video.webm"))?;
            fs::create_dir(dir.join("video.tmp"))?;
            fs::write(dir.join("video.tmp/list.ffconcat"), "ffconcat version 1.0\nfile 'run-0.mp4'\n")?;
            fs::copy(dir.join("video/init.mp4"), dir.join("video.tmp/run-0.mp4"))?;
        }
        "webm" => {
            webm(&mut m);
            m["audio"] = json!({"state": "webm", "codec": "opus", "bitrate_bps": 48_000, "offset_ms": 55});
            add_client(&dir, &mut m, span_ns)?;
        }
        "both-video-forms" => webm(&mut m),
        "failed" => {
            m["video"]["state"] = "failed".into();
            m["warnings"] = json!(["transcode_failed:webm_no_frames"]);
        }
        "ring-save" => {
            m["origin"] = json!({"kind": "ring_save", "reason": "the list jumped"});
            m["keep"] = false.into();
            m["video"]["max_size_requested"] = 1280.into();
            // A save knows less of its device, and doesn't name its samples nor say what was decrypted.
            m["tracks"]["network"]["kind"] = "proxy".into();
            m["device"] = json!({
                "id": m["device"]["id"], "name": m["device"]["name"], "platform": "android", "form_factor": null, "sub_platform": null,
            });
            m["tracks"]["perf"]["metrics"] = json!([]);
        }
        "audio-pcm" => {
            write_pcm(&dir)?;
            m["audio"] = json!({"state": "segments", "codec": "pcm", "bitrate_bps": 0, "sample_rate": PCM_RATE, "offset_ms": 55});
        }
        "partial" => tear(&dir, &mut m)?,
        "unknown-fields" => add_unknown(&dir, &mut m)?,
        _ => {}
    }
    let text = serde_json::to_vec_pretty(&m)?;
    let read = Manifest::parse(&text)?;
    fs::write(dir.join("manifest.json"), [&text[..], b"\n"].concat())?;
    let video = read.video.as_ref().ok_or("the manifest has no video")?;
    let frames = playback::read_index(&dir, video)?.len();
    println!("{}: {frames} frames, {} bytes of video", dir.display(), video.bytes);
    Ok(())
}

/// The bytes of the segments and their init segments.
fn video_bytes(dir: &Path) -> Res<u64> {
    let mut bytes = 0;
    for file in fs::read_dir(dir.join("video"))? {
        let file = file?;
        if file.file_name() != "index.jsonl" {
            bytes += file.metadata()?.len();
        }
    }
    Ok(bytes)
}

/// Puts a tone beside the picture, as Opus.
fn add_sound(ffmpeg: &Path, dir: &Path, file: &Path) -> Res<()> {
    let (pcm, silent) = (dir.join("audio.pcm"), dir.join("silent.webm"));
    let tone: Vec<u8> = tone(OPUS_RATE, 2_600).into_iter().flat_map(i16::to_le_bytes).collect();
    fs::write(&pcm, tone)?;
    fs::rename(file, &silent)?;
    let done = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&silent)
        .args(["-f", "s16le", "-ar", &OPUS_RATE.to_string(), "-ac", "2", "-i"])
        .arg(&pcm)
        .args(["-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "libopus", "-b:a", "48k", "-threads", "1"])
        .args(["-fflags", "+bitexact", "-flags:a", "+bitexact", "-f", "webm"])
        .arg(file)
        .stdin(Stdio::null())
        .status()?;
    fs::remove_file(&pcm)?;
    fs::remove_file(&silent)?;
    if !done.success() {
        return Err("ffmpeg failed; its message is above".into());
    }
    Ok(())
}

/// Sound from 0.5 s to 2.2 s, and from 2.3 s at another rate, as the device's audio may come back with.
fn write_pcm(dir: &Path) -> Res<()> {
    let mut w = audio::Writer::create(dir, ORIGIN_MONO_NS as u64, PCM_RATE)?;
    for (rate, from_ms, to_ms) in [(PCM_RATE, 500, 2_200), (2 * PCM_RATE, 2_300, 2_600)] {
        let buffer = 20;
        let tone = tone(rate, buffer);
        for ms in (from_ms..to_ms).step_by(buffer as usize) {
            w.push((ORIGIN_MONO_NS + ms * MS) as u64, rate, &tone, false)?;
        }
    }
    w.finish()?;
    Ok(())
}

/// The tracks, and the manifest without its video.
fn manifest(dir: &Path, name: &str, id: &str, ios: bool, span_ns: i64) -> Res<Value> {
    let device = format!("Fixture_{id}");
    let event = |t: i64, d: Option<i64>, track: &str, kind: &str, src: &str, args: Value, ok: Option<bool>| Event {
        t,
        d_ns: d,
        track: track.into(),
        kind: kind.into(),
        src: src.into(),
        args,
        ok,
    };
    let app = "com.example.fixture";
    let mut events = vec![
        event(120 * MS, Some(180 * MS), "app", "launch", "api", json!({"device": device, "bundle_id": app}), Some(true)),
        event(700 * MS, Some(9 * MS), "input", "tap", "api", json!({"device": device, "x": 540, "y": 900}), Some(true)),
        event(1_000 * MS, Some(40 * MS), "input", "type", "mcp", json!({"device": device, "text": "hello"}), Some(true)),
    ];
    if name == "segments-init-change" {
        let turned = Spec::frame_ns(TURN) - 20 * MS;
        events.push(event(turned - 60 * MS, Some(30 * MS), "device", "rotate", "api", json!({"device": device}), Some(true)));
        events.push(event(turned, None, "device", "rotate", "guest", json!({"rotation": 90, "from": 0}), None));
    }
    events.push(event(1_800 * MS, None, "marker", "marker", "api", json!({"label": "here"}), None));

    let (log, clock) = if ios { ("unified-log", "host-ticks") } else { ("logcat", "guest-monotonic") };
    let logs: Vec<LogLine> = (0..12)
        .map(|i| {
            let t = 90 * MS + i * 210 * MS;
            let (lvl, msg) = if i == 7 { ("E", "PUT /v1/settings answered 500") } else { ("I", "timer fired") };
            LogLine {
                t,
                src_t: Some(log_stamp(t, ios)),
                lvl: lvl.into(),
                tag: "Fixture".into(),
                pid: 4242,
                msg: format!("{msg} (line {i})"),
            }
        })
        .collect();
    // As the proxy hands them over: numbered, and a WebSocket twice, at its upgrade and when it closes.
    let flow = |seq: u64, t: i64, end: i64, url: &str, status: u16, bytes_in: u64| {
        json!({
            "t": t * MS, "end": end * MS, "method": "GET", "url": url, "status": status, "bytes_in": bytes_in, "bytes_out": 240, "ttfb_ms": 20.0,
            "headers": {"accept": "*/*"}, "seq": seq,
        })
    };
    let socket = "wss://api.example.com/v1/feed";
    let mut closed = flow(2, 800, 2_400, socket, 101, 4_096);
    closed["closed"] = true.into();
    let flows = [
        flow(1, 300, 420, "https://api.example.com/v1/items?page=1", 200, 5_120),
        flow(2, 800, 830, socket, 101, 0),
        flow(3, 1_500, 1_590, "https://api.example.com/v1/missing", 404, 90),
        closed,
    ];
    let samples: Vec<Sample> = [500 * MS, 1_500 * MS, 2_500 * MS]
        .into_iter()
        .flat_map(|t| [("frames.fps", 60.0), ("cpu.pct", 12.5)].map(|(m, v)| Sample { t, m: m.into(), v }))
        .collect();

    let log_file = format!("logs/{log}.jsonl");
    write_track(&dir.join("events.jsonl"), events.iter().map(|e| Ok((e.t, encode(e)?))))?;
    write_track(&dir.join(&log_file), logs.iter().map(|l| Ok((l.t, encode(l)?))))?;
    write_track(&dir.join("network/flows.jsonl"), flows.iter().map(|f| value_line(f)))?;
    write_track(&dir.join("perf/samples.jsonl"), samples.iter().map(|s| Ok((s.t, encode(s)?))))?;

    let (platform, runtime, scale) = if ios { ("ios", "iOS 27.2", 3.0) } else { ("android", "android-36", 2.625) };
    let mono = |t: i64| json!({"mono_ns": ORIGIN_MONO_NS + t, "unix_ns": ORIGIN_UNIX_NS + t});
    Ok(json!({
        "schema_version": 1, "id": format!("rec-20261201T090000-{id}"), "simee_version": "synthetic", "synthetic": true,
        "device": {
            "id": device, "name": "Fixture phone", "platform": platform, "form_factor": "phone", "sub_platform": platform, "runtime": runtime,
            "screen": {"width": 1080, "height": 1920, "scale": scale},
        },
        "state": "complete", "origin": {"kind": "manual", "reason": null}, "keep": true, "transcode_off": false,
        "label": format!("Synthetic: {name}"),
        "span": {"t0_ns": 0, "t1_ns": span_ns},
        "clock": {
            "base": "host-monotonic", "source": "CLOCK_UPTIME_RAW", "origin_mono_ns": ORIGIN_MONO_NS, "origin_unix_ns": ORIGIN_UNIX_NS,
            "snapshots": [mono(0), mono(span_ns)],
        },
        "tracks": {
            "events": {"file": "events.jsonl", "count": events.len()},
            "logs": [{"source": log, "file": log_file, "count": logs.len(), "clock": clock}],
            "network": {"file": "network/flows.jsonl", "count": flows.len(), "bodies": false, "kind": "inspect"},
            "perf": {"file": "perf/samples.jsonl", "metrics": ["frames.fps", "cpu.pct"]},
        },
        "attachments": [], "markers": 1, "redaction": {"state": "raw", "rules": 0}, "warnings": [],
    }))
}

/// The tracks of an agent, sent while it recorded, and of a test, imported after: every kind of row, an open
/// span that is closed and one that never is, late rows, a value marked secret and two that weren't.
fn add_client(dir: &Path, m: &mut Value, span_ns: i64) -> Res<()> {
    // The time of each call, and its rows.
    let calls = [
        (140, vec![json!({"kind": "text", "role": "user", "body": "Check that the settings are saved."})]),
        (150, vec![json!({"kind": "span", "id": "run", "title": "Save the settings", "open": true})]),
        (690, vec![json!({"kind": "call", "id": "c1", "parent": "run", "title": "tap", "open": true, "args": {"x": 540, "y": 900}})]),
        (715, vec![json!({"kind": "end", "id": "c1", "ok": true, "result": {"changed": true}})]),
        (
            1_050,
            vec![json!({
                "kind": "call", "id": "c2", "parent": "run", "title": "type", "t_ns": 1_000 * MS, "d_ns": 40 * MS, "ok": true,
                "args": {"field": "password", "text": "open-sesame"}, "secret": ["/args/text"],
            })],
        ),
        (
            1_100,
            vec![json!({"kind": "log", "level": "warn", "source": "harness", "t_ns": 980 * MS, "body": "retry with token=not-marked-1"})],
        ),
        (
            1_700,
            vec![json!({
                "kind": "call", "id": "c3", "parent": "run", "title": "get", "t_ns": 1_490 * MS, "d_ns": 110 * MS, "ok": false,
                "args": {"url": "https://api.example.com/v1/missing", "headers": {"api_key": "not-marked-2"}}, "error": "404",
            })],
        ),
        (2_000, vec![json!({"kind": "text", "role": "assistant", "title": "Result", "body": "The settings were not saved."})]),
        (2_050, vec![json!({"kind": "end", "id": "run", "ok": false, "error": "not saved"})]),
        (2_100, vec![json!({"kind": "span", "id": "wait", "title": "Wait for the next task", "open": true})]),
    ];
    let mut agent = client::Batch::default();
    for (now, rows) in calls {
        let rows = rows.iter().map(|r| client::check(r, client::Stamps::Recording, client::Place::Rows(0))).collect::<Result<_, _>>()?;
        let more = agent.after.place(rows, now * MS)?;
        agent.redacted += more.redacted;
        agent.lines.extend(more.lines);
        agent.after = more.after;
    }
    let steps = [
        json!({"kind": "span", "id": "s2", "title": "2: save", "t_ns": 600 * MS, "d_ns": 1_500 * MS, "ok": false}),
        json!({"kind": "span", "id": "s1", "title": "1: open the app", "t_ns": 100 * MS, "d_ns": 300 * MS, "ok": true}),
        json!({"kind": "span", "parent": "s2", "title": "type the password", "t_ns": 990 * MS, "d_ns": 60 * MS, "ok": true}),
        json!({"kind": "point", "title": "failed", "t_ns": 2_100 * MS, "data": {"expected": 200, "got": 404}}),
        json!({"kind": "point", "title": "report written", "t_ns": span_ns + 200 * MS}),
    ];
    let clock: Clock = serde_json::from_value(m["clock"].clone())?;
    let on = client::Timeline { map: clock.map(), origin_mono_ns: clock.origin_mono_ns, end_ns: span_ns as u64 };
    let stamps = client::Stamps::Recording;
    let steps = client::arrange(steps.iter().map(|r| client::check(r, stamps, client::Place::Rows(0))), stamps, &on)?;

    let mut tracks = Vec::new();
    for (name, label, color, batch) in [("agent", "Agent", "#3366ff", agent), ("steps", "Test steps", "#22aa66", steps)] {
        let count = write_track(&dir.join(client::file(name)), batch.lines.into_iter().map(Ok))?;
        tracks.push(json!({
            "name": name, "label": label, "color": color, "file": client::file(name), "count": count, "redacted_fields": batch.redacted,
        }));
    }
    m["tracks"]["client"] = tracks.into();
    Ok(())
}

/// A line of a track from its value, `t` first.
fn value_line(v: &Value) -> Res<(i64, Vec<u8>)> {
    let mut rest = v.clone();
    let t = rest.as_object_mut().and_then(|o| o.remove("t")).and_then(|t| t.as_i64()).ok_or("a line without t")?;
    Ok((t, t_first(t, &rest)?))
}

/// The recorder was killed: the last line of a file is cut short, the last segment has no line, and the indexes are
/// behind. The counts are those of a track that never closed.
fn tear(dir: &Path, m: &mut Value) -> Res<()> {
    for (file, torn) in [
        ("events.jsonl", r#"{"t":2500000000,"track":"input","ty"#),
        ("logs/logcat.jsonl", r#"{"t":2590000000,"lvl":"I","#),
        ("network/flows.jsonl", r#"{"t":25"#),
    ] {
        fs::OpenOptions::new().append(true).open(dir.join(file))?.write_all(torn.as_bytes())?;
    }
    fs::remove_file(dir.join("events.idx"))?;
    fs::OpenOptions::new().write(true).open(dir.join("network/flows.idx"))?.set_len(9)?;
    // The samples come when a take ends.
    fs::remove_dir_all(dir.join("perf"))?;

    let index = dir.join("video/index.jsonl");
    let text = fs::read_to_string(&index)?;
    let lines: Vec<&str> = text.lines().collect();
    let [first, second] = lines[..] else { return Err(format!("{} segments, not two", lines.len()).into()) };
    fs::write(&index, format!("{first}\n{}", &second[..second.len() / 2]))?;
    let sealed: Value = serde_json::from_str(first)?;
    m["video"]["bytes"] = (sealed["bytes"].as_u64().ok_or("no bytes")? + fs::metadata(dir.join("video/init.mp4"))?.len()).into();
    m["span"]["t1_ns"] = sealed["end_ns"].clone();
    m["state"] = "partial".into();
    m["warnings"] = json!(["crashed: the process writing it died"]);
    if let Some(snapshots) = m["clock"]["snapshots"].as_array_mut() {
        snapshots.truncate(1);
    }
    let tracks = m["tracks"].as_object_mut().ok_or("no tracks")?;
    tracks.remove("perf");
    tracks["events"]["count"] = 0.into();
    tracks["logs"][0]["count"] = 0.into();
    tracks["network"]["count"] = 0.into();
    Ok(())
}

/// Things this version has no name for, in each object that may grow and in the lines.
fn add_unknown(dir: &Path, m: &mut Value) -> Res<()> {
    m["future"] = json!({"nested": [1, 2, {"deep": true}]});
    for at in ["/device", "/device/screen", "/origin", "/span", "/clock", "/video", "/video/transcode", "/tracks/events", "/tracks/logs/0"]
    {
        m.pointer_mut(at).ok_or(at)?["future"] = "kept".into();
    }
    for at in ["/tracks", "/tracks/network", "/tracks/perf", "/redaction"] {
        m.pointer_mut(at).ok_or(at)?["future_note"] = json!({"why": "a newer simee wrote it"});
    }
    let heart = [json!({"t": 0, "bpm": 61}), json!({"t": 1_000 * MS, "bpm": 64})];
    write_track(&dir.join("future/heart.jsonl"), heart.iter().map(value_line))?;
    m["tracks"]["heart"] = json!({"file": "future/heart.jsonl", "count": heart.len()});

    fs::create_dir_all(dir.join("attachments"))?;
    fs::write(dir.join("attachments/scene.bin"), b"a kind this version can't open")?;
    m["attachments"] = json!([{
        "name": "scene.bin", "path": "attachments/scene.bin", "kind": "future_scene", "t0_ns": 0, "t1_ns": 1_000 * MS, "future": [0.5],
    }]);
    m["warnings"] = json!(["future_warning:of a kind this version doesn't know"]);

    let mut added = 0;
    for file in ["events.jsonl", "logs/logcat.jsonl", "network/flows.jsonl", "perf/samples.jsonl"] {
        let path = dir.join(file);
        let mut lines: Vec<Value> = fs::read_to_string(&path)?.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
        for line in &mut lines {
            line["future"] = json!({"n": 1});
        }
        if file == "events.jsonl" {
            // An event of a track and a type of its own.
            lines.push(json!({"t": 2_000 * MS, "track": "weather", "type": "rain", "src": "sky", "args": [1, 2, 3], "future": {"n": 1}}));
            added = 1;
        }
        fs::remove_file(&path)?;
        fs::remove_file(path.with_extension("idx"))?;
        write_track(&path, lines.iter().map(value_line))?;
    }
    let count = m["tracks"]["events"]["count"].as_u64().ok_or("no count")?;
    m["tracks"]["events"]["count"] = (count + added).into();
    Ok(())
}
