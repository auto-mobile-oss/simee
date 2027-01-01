//! The recording format as data (#6294): `testdata/format-v<N>.json` holds every field of `manifest.json` and of the
//! tracks' lines, with its type, for the schema version `N`. It is not written by hand: each fact is found by giving
//! the real types a value with one thing changed and seeing whether they read it. What other crates write beside these
//! types is listed in [`about::ELSEWHERE`] and held to it where it is written (`sim-api-record`'s `format_tests.rs`).
//! `cargo xtask docs` writes the snapshot, and from it the tables of docs/recording-format.md.
//!
//! A change that an older reader couldn't read ([`breaks`]) is refused here, also when blessing: it needs a new
//! `SCHEMA_VERSION`, whose snapshot is a new file beside the old one.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sim_core::clock::{GuestClock, GuestKind, MonotonicPair, Snapshot, Timebase, Vtimer};
use sim_core::form_factor::FormFactor;
use sim_core::platform::{AndroidOs, AppleOs, Platform, SubPlatform};
use simee_recording::recording::attach::PERF_METRICS;
use simee_recording::recording::client::ClientRow;
use simee_recording::recording::device_state;
use simee_recording::recording::events::{Event, Flow, LogLine, Sample};
use simee_recording::recording::{
    Attachment, Audio, ClientTrack, Clock, Device, DeviceDisplay, DeviceStateTrack, EventsTrack, Extra, LogTrack, Manifest, NetworkTrack,
    Origin, OriginKind, PerfTrack, Picture, Rect, Redaction, SCHEMA_VERSION, Screen, Span, State, Tracks, Transcode, Video, VideoState,
    audio,
};

#[path = "schema/about.rs"]
mod about;

/// One field, or what an entry of a list is (`tracks.logs[]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Field {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    /// A reader refuses the object without it.
    required: bool,
    /// `null` reads as absent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    nullable: bool,
    /// The only words an enum may have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    values: Vec<String>,
    /// An object that drops a field it doesn't know when simee writes the manifest again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    drops_unknown: bool,
    /// Nothing writes it yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserved: bool,
    about: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Format {
    schema_version: u32,
    manifest: Vec<Field>,
    /// By file.
    lines: BTreeMap<String, Vec<Field>>,
    /// The metrics of `perf/samples.jsonl`.
    #[serde(default)]
    metrics: Vec<Metric>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Metric {
    name: String,
    unit: String,
    about: String,
}

// ----- one value of everything

/// A manifest with every field there is. Each literal names all of its type's fields, so a new one fails to build here.
fn manifest() -> Manifest {
    let extra = Extra::new;
    let device = Device {
        id: "d".into(),
        name: "n".into(),
        platform: Some(Platform::Android),
        form_factor: Some(FormFactor::Phone),
        sub_platform: Some(SubPlatform::Android(AndroidOs::Mobile)),
        runtime: Some("r".into()),
        screen: Some(Screen { width: 1, height: 1, scale: 1.0, extra: extra() }),
        displays: vec![DeviceDisplay { name: "inner".into(), width: 1, height: 1, extra: extra() }],
        external: true,
        extra: extra(),
    };
    let pair = MonotonicPair { guest_ns: 1, host_mono_ns: 1, bracket_ns: 1, reads: 1 };
    let clock = Clock {
        base: "host-monotonic".into(),
        source: "s".into(),
        origin_mono_ns: 1,
        origin_unix_ns: 1,
        snapshots: vec![Snapshot { mono_ns: 1, unix_ns: 1 }],
        guest: Some(GuestClock {
            kind: GuestKind::AdbPair,
            monotonic_pair: Some(pair),
            vtimer: Some(Vtimer { offset_ticks: 1, cntfrq_hz: 1, timebase: Timebase { numer: 1, denom: 1 } }),
            stop_pair: Some(pair),
        }),
        extra: extra(),
    };
    let origin = Origin { kind: OriginKind::Manual, reason: Some("r".into()), extra: extra() };
    let mut m = Manifest::new("rec-20261201T090000-0000".into(), device, origin, clock);
    m.state = State::Complete;
    m.label = Some("l".into());
    m.span = Span { t0_ns: 0, t1_ns: 1, extra: extra() };
    m.video = Some(Video {
        state: VideoState::Webm,
        codec: "vp9".into(),
        file: Some("video.webm".into()),
        width: 1,
        height: 1,
        max_size: 1,
        max_size_requested: 1,
        offset_ns: 1,
        tfdt_base_ns: 1,
        fps_max: 1,
        keyframe_interval_ms: 1,
        bitrate_min_bps: Some(1),
        bytes: 1,
        shared_encoder: true,
        transcode: Some(Transcode { preset: "p".into(), tool: "t".into(), seconds: 1.0, extra: extra() }),
        pictures: vec![Picture {
            t_ns: 1,
            display: Some("inner".into()),
            width: 1,
            height: 1,
            rect: Some(Rect { x: 1, y: 1, width: 1, height: 1, extra: extra() }),
            extra: extra(),
        }],
        extra: extra(),
    });
    m.audio = Some(Audio {
        state: VideoState::Segments,
        codec: "pcm".into(),
        bitrate_bps: 1,
        sample_rate: Some(1),
        offset_ms: Some(1),
        extra: extra(),
    });
    m.tracks = Tracks {
        events: Some(EventsTrack { file: "f".into(), count: 1, extra: extra() }),
        logs: vec![LogTrack { source: "s".into(), file: "f".into(), count: 1, clock: "c".into(), extra: extra() }],
        network: Some(NetworkTrack { file: "f".into(), count: 1, bodies: true, kind: Some("k".into()), dropped: 1, extra: extra() }),
        perf: Some(PerfTrack { file: "f".into(), metrics: vec!["m".into()], extra: extra() }),
        device_state: Some(DeviceStateTrack { file: "f".into(), count: 1, source: "s".into(), extra: extra() }),
        client: vec![ClientTrack {
            name: "n".into(),
            label: Some("l".into()),
            color: Some("c".into()),
            file: "f".into(),
            count: 1,
            redacted_fields: 1,
            extra: extra(),
        }],
        extra: extra(),
    };
    m.attachments = vec![Attachment {
        name: "n".into(),
        path: "p".into(),
        kind: "k".into(),
        t0_ns: 1,
        t1_ns: 1,
        record_id: Some("r".into()),
        extra: extra(),
    }];
    m.markers = 1;
    m.redaction =
        Redaction { state: "raw".into(), rules: 1, tracks: vec!["events".into()], omitted: vec!["attachments/n".into()], extra: extra() };
    m.warnings = vec!["w".into()];
    m
}

/// The one type with a private field, so no literal can name them all: its fields, from what `Debug` prints.
#[test]
fn the_probed_manifest_has_every_field() {
    let m = manifest();
    let shown = format!("{m:#?}");
    let fields = shown.lines().filter_map(|l| l.strip_prefix("    ")).filter(|l| !l.starts_with(' '));
    let fields: Vec<&str> = fields.filter_map(|l| l.split_once(": ").map(|(name, _)| name)).collect();
    let written: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
    for name in fields.iter().filter(|f| !["aside", "extra"].contains(f)) {
        assert!(written.get(name).is_some_and(|v| !v.is_null()), "give `{name}` a value in manifest()");
    }
    assert!(fields.len() > 15, "{fields:?}");
}

// ----- finding the facts

/// What a reader makes of a value: the value it would write, or why it refuses.
type Read<'a> = &'a dyn Fn(&Value) -> Result<Value, String>;

fn read_manifest(v: &Value) -> Result<Value, String> {
    let m = Manifest::parse(&serde_json::to_vec(v).unwrap()).map_err(|e| e.to_string())?;
    // An entry that was left out wasn't read.
    match m.warnings.iter().find(|w| w.starts_with("unreadable:")) {
        Some(w) => Err(w.clone()),
        None => Ok(serde_json::from_slice(&m.to_bytes().unwrap()).unwrap()),
    }
}

fn read_line<T: Serialize + DeserializeOwned>(v: &Value) -> Result<Value, String> {
    let line: T = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    Ok(serde_json::to_value(line).unwrap())
}

/// `whole` with the value at `at` changed by `edit`.
fn with(whole: &Value, at: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let mut out = whole.clone();
    edit(out.pointer_mut(at).unwrap());
    out
}

/// The words in backticks after `expected` in serde's refusal of a word it doesn't know.
fn expected(error: &str) -> Vec<String> {
    let after = error.split_once("expected ").map_or("", |(_, rest)| rest);
    after.split('`').skip(1).step_by(2).map(str::to_owned).collect()
}

struct Prober<'a> {
    whole: Value,
    read: Read<'a>,
    /// Objects whose keys are the writer's own.
    maps: &'a [&'a str],
    out: Vec<Field>,
}

impl Prober<'_> {
    fn reads(&self, at: &str, v: Value) -> bool {
        (self.read)(&with(&self.whole, at, |x| *x = v)).is_ok()
    }

    fn object(&mut self, at: &str, path: &str) {
        let keys: Vec<String> = self.whole.pointer(at).unwrap().as_object().unwrap().keys().cloned().collect();
        for key in keys {
            let without = with(&self.whole, at, |v| {
                v.as_object_mut().unwrap().remove(&key);
            });
            let path = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
            let required = (self.read)(&without).is_err();
            self.value(&format!("{at}/{key}"), &path, required);
        }
    }

    fn value(&mut self, at: &str, path: &str, required: bool) {
        let (kind, values) = self.kind(at, path);
        let nullable = kind != "any" && self.reads(at, Value::Null);
        let known = self.whole.pointer(at).unwrap().clone();
        let is_struct = known.is_object() && kind == "object";
        let drops_unknown = is_struct && {
            let more = with(&self.whole, at, |v| v["zz_new"] = true.into());
            let kept = (self.read)(&more).unwrap_or_else(|e| panic!("{path} refuses an unknown field: {e}"));
            kept.pointer(at).unwrap().get("zz_new").is_none()
        };
        self.out.push(Field { path: path.into(), kind, required, nullable, values, drops_unknown, reserved: false, about: String::new() });
        match &known {
            Value::Object(_) if is_struct => self.object(at, path),
            Value::Array(items) if items[0].is_object() => {
                let at = format!("{at}/0");
                let more = with(&self.whole, &at, |v| v["zz_new"] = true.into());
                let kept = (self.read)(&more).unwrap_or_else(|e| panic!("{path}[] refuses an unknown field: {e}"));
                let last = self.out.last_mut().unwrap();
                last.drops_unknown = kept.pointer(&at).unwrap().get("zz_new").is_none();
                self.object(&at, &format!("{path}[]"));
            }
            _ => {}
        }
    }

    fn kind(&self, at: &str, path: &str) -> (String, Vec<String>) {
        let plain = |k: &str| (k.to_owned(), Vec::new());
        // The one number a reader also judges by its value.
        if path == "schema_version" {
            return plain("u32");
        }
        let is = |v: Value| self.reads(at, v);
        let (text, flag, list) = (is("zz".into()), is(true.into()), is(json!([])));
        if text && flag && list {
            return plain("any");
        }
        if text {
            return plain("string");
        }
        if flag {
            return plain("bool");
        }
        let known = self.whole.pointer(at).unwrap();
        match known {
            Value::Number(_) if is(json!(1.5)) => plain("f64"),
            Value::Number(_) if is(json!(-1)) => plain("i64"),
            Value::Number(_) if is(json!(u64::MAX)) => plain("u64"),
            Value::Number(_) if is(json!(u32::MAX)) && !is(json!(u64::from(u32::MAX) + 1)) => plain("u32"),
            Value::Number(_) if is(json!(u16::MAX)) && !is(json!(u32::from(u16::MAX) + 1)) => plain("u16"),
            Value::String(_) => {
                let error = (self.read)(&with(&self.whole, at, |x| *x = "zz".into())).unwrap_err();
                let mut values = expected(&error);
                if path == "device.sub_platform" {
                    // Two enums in one, whose refusal names no word.
                    let words = |e: serde_json::Error| expected(&e.to_string());
                    values = words(serde_json::from_value::<AppleOs>("zz".into()).unwrap_err());
                    values.extend(words(serde_json::from_value::<AndroidOs>("zz".into()).unwrap_err()));
                }
                assert!(!values.is_empty() && values.iter().all(|v| is(v.as_str().into())), "{path}: {error}");
                ("enum".into(), values)
            }
            Value::Array(items) if items[0].is_object() => plain("list of objects"),
            Value::Array(items) if items[0].is_string() => plain("list of strings"),
            Value::Object(_) if self.maps.contains(&path) => plain("map of strings"),
            Value::Object(_) => plain("object"),
            _ => panic!("{path}: no kind for {known}"),
        }
    }
}

fn probe(whole: Value, read: Read<'_>, about: &[(&str, &str)]) -> Vec<Field> {
    read(&whole).unwrap();
    let mut p = Prober { whole, read, maps: &["headers"], out: Vec::new() };
    p.object("", "");
    for f in &mut p.out {
        let (_, text) =
            about.iter().find(|(path, _)| *path == f.path).unwrap_or_else(|| panic!("say in schema/about.rs what `{}` is", f.path));
        f.reserved = text.starts_with(about::RESERVED);
        f.about = text.strip_prefix(about::RESERVED).unwrap_or(text).to_owned();
    }
    for (path, _) in about {
        assert!(p.out.iter().any(|f| f.path == *path), "schema/about.rs names `{path}`, which the format hasn't got");
    }
    p.out
}

fn format() -> Format {
    let line = |v: Value| serde_json::to_value(v).unwrap();
    let event = Event {
        t: 1,
        d_ns: Some(1),
        track: "t".into(),
        kind: "k".into(),
        src: "s".into(),
        args: Value::Object(Map::new()),
        ok: Some(true),
    };
    let log = LogLine { t: 1, src_t: Some(1), lvl: "I".into(), tag: "t".into(), pid: 1, msg: "m".into() };
    let flow = Flow {
        t: 1,
        end: 1,
        method: "GET".into(),
        url: "u".into(),
        status: Some(200),
        bytes_in: 1,
        bytes_out: 1,
        ttfb_ms: Some(1.0),
        http_version: Some("h2".into()),
        headers: BTreeMap::from([("a".into(), "b".into())]),
    };
    let sample = Sample { t: 1, m: "m".into(), v: 1.0 };
    let held = device_state::Row {
        t: 1,
        state: device_state::State {
            angle: Some(1.0),
            display: Some(device_state::Display::Outer),
            moving: true,
            posture: Some(device_state::Posture::Closed),
            rotation: Some(90),
            screen: Some(device_state::Screen::On),
            src: device_state::Src { angle: Some("lit".into()), display: Some("lit".into()) },
            state: Some("closed".into()),
            unknown: true,
        },
    };
    let client = ClientRow {
        t: 1,
        kind: "call".into(),
        id: Some("i".into()),
        parent: Some("p".into()),
        d_ns: Some(1),
        open: true,
        title: Some("t".into()),
        role: Some("r".into()),
        level: Some("info".into()),
        source: Some("s".into()),
        body: Some("b".into()),
        ok: Some(true),
        args: Some(json!({})),
        result: Some(json!({})),
        error: Some("e".into()),
        data: Some(json!({})),
        at: Some(1),
        redacted: vec!["/args/a".into()],
        extra: Extra::new(),
    };
    let sound = audio::IndexLine { seq: 1, t_ns: 1, samples: 1, rate: 1 };
    let metrics = PERF_METRICS.map(|name| {
        let (_, about) =
            about::METRICS.iter().find(|(m, _)| *m == name).unwrap_or_else(|| panic!("say in schema/about.rs what `{name}` is"));
        let unit = sim_core::perf::unit(name).unwrap_or_else(|| panic!("`{name}` has no unit"));
        Metric { name: name.into(), unit: unit.into(), about: (*about).into() }
    });
    assert_eq!(about::METRICS.len(), metrics.len(), "schema/about.rs names a metric that no recording has");
    let mut format = Format {
        schema_version: SCHEMA_VERSION,
        manifest: probe(serde_json::from_slice(&manifest().to_bytes().unwrap()).unwrap(), &read_manifest, about::MANIFEST),
        lines: BTreeMap::from([
            ("events.jsonl".into(), probe(line(json!(event)), &read_line::<Event>, about::EVENT)),
            ("logs/<source>.jsonl".into(), probe(line(json!(log)), &read_line::<LogLine>, about::LOG)),
            ("network/flows.jsonl".into(), probe(line(json!(flow)), &read_line::<Flow>, about::FLOW)),
            ("device_state.jsonl".into(), probe(line(json!(held)), &read_line::<device_state::Row>, about::STATE)),
            ("client/<name>.jsonl".into(), probe(line(json!(client)), &read_line::<ClientRow>, about::CLIENT)),
            ("perf/samples.jsonl".into(), probe(line(json!(sample)), &read_line::<Sample>, about::SAMPLE)),
            ("audio/index.jsonl".into(), probe(line(json!(sound)), &read_line::<audio::IndexLine>, about::SOUND)),
        ]),
        metrics: metrics.into(),
    };
    for e in about::ELSEWHERE {
        let fields = match e.file {
            "manifest.json" => &mut format.manifest,
            file => format.lines.entry(file.into()).or_default(),
        };
        assert!(fields.iter().all(|f| f.path != e.path), "{}: a type has `{}` now: take it out of ELSEWHERE", e.file, e.path);
        fields.push(Field {
            path: e.path.into(),
            kind: e.kind.into(),
            required: e.required,
            nullable: false,
            values: Vec::new(),
            drops_unknown: e.kind == "object",
            reserved: e.about.starts_with(about::RESERVED),
            about: e.about.trim_start_matches(about::RESERVED).into(),
        });
        fields.sort_by(|a, b| a.path.cmp(&b.path));
    }
    format
}

// ----- holding it

/// What of `new` a reader of `old`, or a file of `old` read by `new`, couldn't take.
fn breaks(old: &Format, new: &Format) -> Vec<String> {
    let mut out = Vec::new();
    let mut compare = |file: &str, old: &[Field], new: &[Field]| {
        for o in old {
            let Some(n) = new.iter().find(|n| n.path == o.path) else {
                out.push(format!("{file}: `{}` is gone", o.path));
                continue;
            };
            let facts = |f: &Field| (f.kind.clone(), f.required, f.nullable, f.values.clone(), f.drops_unknown);
            if facts(o) != facts(n) {
                out.push(format!("{file}: `{}` was {:?} and is {:?}", o.path, facts(o), facts(n)));
            }
        }
        for n in new.iter().filter(|n| n.required && !old.iter().any(|o| o.path == n.path)) {
            // In an object that is itself new, a field may be required.
            let parent = n.path.rsplit_once('.').map(|(p, _)| p.trim_end_matches("[]"));
            if parent.is_none_or(|p| old.iter().any(|o| o.path == p)) {
                out.push(format!("{file}: `{}` is new and required, so an old file can't be read", n.path));
            }
        }
    };
    compare("manifest.json", &old.manifest, &new.manifest);
    for (file, fields) in &old.lines {
        compare(file, fields, new.lines.get(file).map_or(&[], Vec::as_slice));
    }
    for m in &old.metrics {
        match new.metrics.iter().find(|n| n.name == m.name) {
            None => out.push(format!("the metric `{}` is gone", m.name)),
            Some(n) if n.unit != m.unit => out.push(format!("the metric `{}` was in {} and is in {}", m.name, m.unit, n.unit)),
            Some(_) => {}
        }
    }
    out
}

fn snapshot(version: u32) -> PathBuf {
    let root = std::env::var_os("SIMEE_REPO_ROOT").filter(|v| !v.is_empty()).map(|r| PathBuf::from(r).join("crates/sim-recording"));
    root.unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into()).join(format!("testdata/format-v{version}.json"))
}

/// The committed snapshot is the types'. `SIMEE_BLESS=1` (`cargo xtask docs`) writes it, but never a breaking change.
#[test]
fn the_recording_format_is_the_committed_one() {
    let now = format();
    let path = snapshot(SCHEMA_VERSION);
    let bless = std::env::var_os("SIMEE_BLESS").is_some_and(|v| v == "1");
    let old = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && bless => None,
        Err(e) => panic!("{}: {e}; run `cargo xtask docs`", path.display()),
    };
    if let Some(old) = &old {
        let broken = breaks(&serde_json::from_str(old).unwrap(), &now);
        assert!(broken.is_empty(), "this needs a new SCHEMA_VERSION, as readers of version {SCHEMA_VERSION} would fail: {broken:#?}");
    }
    let text = serde_json::to_string_pretty(&now).unwrap() + "\n";
    if bless {
        fs::write(&path, text).unwrap();
    } else {
        assert!(old.as_deref() == Some(&text), "the format has grown: run `cargo xtask docs` and commit {}", path.display());
    }
    for version in (1..).take_while(|v| *v < SCHEMA_VERSION) {
        assert!(snapshot(version).is_file(), "the snapshot of version {version} stays");
    }
}

#[test]
fn a_change_an_older_reader_cannot_take_is_named() {
    let now = format();
    let change = |edit: &dyn Fn(&mut Vec<Field>)| {
        let mut new = now.clone();
        edit(&mut new.manifest);
        breaks(&now, &new).join("; ")
    };
    let at = |f: &Vec<Field>, path: &str| f.iter().position(|f| f.path == path).unwrap();
    assert_eq!(breaks(&now, &now), Vec::<String>::new());
    assert!(change(&|m| drop(m.remove(at(m, "span.t1_ns")))).contains("`span.t1_ns` is gone"));
    assert!(
        change(&|m| {
            let i = at(m, "markers");
            m[i].kind = "string".into()
        })
        .contains("`markers` was")
    );
    assert!(
        change(&|m| {
            let i = at(m, "keep");
            m[i].required = true
        })
        .contains("`keep` was")
    );
    assert!(
        change(&|m| {
            let i = at(m, "label");
            m[i].nullable = false
        })
        .contains("`label` was")
    );
    assert!(
        change(&|m| {
            let i = at(m, "state");
            m[i].values.push("paused".into())
        })
        .contains("`state` was")
    );
    let field = |path: &str, required: bool| Field { path: path.into(), required, ..now.manifest[at(&now.manifest, "keep")].clone() };
    assert!(change(&|m| m.push(field("video.hue", true))).contains("`video.hue` is new and required"));
    // What may come at any time: an optional field, and a new object with what it needs.
    assert_eq!(change(&|m| m.push(field("video.hue", false))), "");
    assert_eq!(change(&|m| m.extend([field("sky", false), field("sky.color", true)])), "");
    // Words about a field, and a reserved one that something writes now.
    assert_eq!(change(&|m| m.iter_mut().for_each(|f| (f.about, f.reserved) = ("new words".into(), false))), "");
    let mut fewer = now.clone();
    fewer.lines.remove("events.jsonl");
    assert!(breaks(&now, &fewer)[0].starts_with("events.jsonl: `"), "a track's lines are held too");
    let mut other = now.clone();
    other.metrics[0].unit = "ms".into();
    assert!(breaks(&now, &other)[0].contains("and is in ms"), "a metric's unit too");
}
