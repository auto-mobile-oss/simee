//! A recording as a list shows it (#1065): the rows of `recordings`' answer, their order, and the
//! words and sizes a pane prints for them. Pure: no files, no clock (the caller passes `now`).
//!
//! The order is what a person looks for first: what is being recorded now, then the newest. The
//! words say what the recording is (a name the person gave it, else the device's), how long, how
//! big, where it came from and what its video is doing (waiting for the transcode, transcoding with
//! its progress, WebM, failed).

use serde::Deserialize;
use serde_json::Value;

use super::{OriginKind, State, VideoState};

/// What `recordings` says about a recording's video.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct VideoRow {
    pub state: VideoState,
    pub codec: String,
    pub bytes: u64,
    /// 0 to 1 while this process runs the transcode; absent when another does.
    pub progress: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct SpanRow {
    t0_ns: u64,
    t1_ns: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct OriginRow {
    kind: OriginKind,
    reason: Option<String>,
}

/// One line of `recordings`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub device: String,
    pub name: String,
    pub state: State,
    pub keep: bool,
    pub label: Option<String>,
    pub started_unix_ms: u64,
    pub video: Option<VideoRow>,
    pub markers: u64,
    pub warnings: Vec<String>,
    span: SpanRow,
    origin: OriginRow,
}

/// The rows of a `recordings` answer, in the order a pane lists them. A line that doesn't read
/// as a recording (no id) is left out rather than shown blank.
pub fn parse(answer: &Value) -> Vec<Row> {
    let mut rows: Vec<Row> = answer["recordings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| serde_json::from_value::<Row>(v.clone()).ok())
        .filter(|r| !r.id.is_empty())
        .collect();
    sort(&mut rows);
    rows
}

/// What is being recorded first, then the newest, ties by id (newest id first, as the API pages).
pub fn sort(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        b.state.is_live().cmp(&a.state.is_live()).then(b.started_unix_ms.cmp(&a.started_unix_ms)).then_with(|| b.id.cmp(&a.id))
    });
}

impl Row {
    /// The name a list shows: the person's label, else the device's name, else its id.
    pub fn title(&self) -> &str {
        match self.label.as_deref().map(str::trim) {
            Some(l) if !l.is_empty() => l,
            _ if !self.name.is_empty() => &self.name,
            _ if !self.device.is_empty() => &self.device,
            _ => &self.id,
        }
    }

    /// The device the recording is of: `Pixel 9 (emulator-5554)`, or just the id when it has no name.
    pub fn device_label(&self) -> String {
        if self.name.is_empty() || self.name == self.device { self.device.clone() } else { format!("{} ({})", self.name, self.device) }
    }

    /// Whether the title is the person's own.
    pub fn is_named(&self) -> bool {
        self.label.as_deref().is_some_and(|l| !l.trim().is_empty())
    }

    /// Whether an owner may still be writing it (it can't be deleted or exported yet).
    pub fn is_live(&self) -> bool {
        self.state.is_live()
    }

    /// Whether Delete applies: not while it is being written.
    pub fn can_delete(&self) -> bool {
        !self.is_live()
    }

    /// The recording's length in nanoseconds.
    pub fn length_ns(&self) -> u64 {
        self.span.t1_ns.saturating_sub(self.span.t0_ns)
    }

    /// `1:05`, `1:02:03`.
    pub fn length_label(&self) -> String {
        duration(self.length_ns())
    }

    /// The video's bytes (a recording with no video has none).
    pub fn video_bytes(&self) -> u64 {
        self.video.as_ref().map_or(0, |v| v.bytes)
    }

    /// `12.3 MB`, or `no video`.
    pub fn size_label(&self) -> String {
        match &self.video {
            Some(v) => size(v.bytes),
            None => "no video".into(),
        }
    }

    /// How it ended up here, in a few words.
    pub fn origin_label(&self) -> String {
        match (self.origin.kind, self.origin.reason.as_deref().filter(|r| !r.is_empty())) {
            (OriginKind::Manual, _) => "Recorded".into(),
            (OriginKind::RingSave, None) => "Saved from the ring".into(),
            (OriginKind::RingSave, Some(why)) => format!("Saved from the ring: {why}"),
            (OriginKind::Trigger, None) => "Triggered".into(),
            (OriginKind::Trigger, Some(why)) => format!("Triggered: {why}"),
        }
    }

    /// What the recording's state says when it isn't simply done: empty for a complete one.
    pub fn state_label(&self) -> &'static str {
        match self.state {
            State::Recording => "Recording",
            State::Finalizing => "Finishing",
            State::Partial => "Partial",
            State::Complete => "",
        }
    }

    /// What its video is doing.
    pub fn video_label(&self) -> String {
        let Some(v) = &self.video else { return "No video".into() };
        match v.state {
            VideoState::Segments if self.is_live() => "Recording".into(),
            VideoState::Segments => "H.264, waiting to transcode".into(),
            VideoState::Transcoding => match v.progress {
                Some(p) => format!("Transcoding {}%", (p.clamp(0.0, 1.0) * 100.0).round()),
                None => "Transcoding".into(),
            },
            VideoState::Webm => "WebM".into(),
            VideoState::Failed => "Transcode failed (H.264 kept)".into(),
        }
    }

    /// Whether the video is still changing (the pane reads again while any is).
    pub fn video_busy(&self) -> bool {
        self.is_live() || self.video.as_ref().is_some_and(|v| matches!(v.state, VideoState::Transcoding))
    }

    /// `3 min ago`, `yesterday`: when it started, against `now_ms` (both Unix milliseconds).
    pub fn started_label(&self, now_ms: u64) -> String {
        age(now_ms.saturating_sub(self.started_unix_ms) / 1000)
    }

    /// Whether the video is a finished WebM, which `webm` exports (anything else answers
    /// `unsupported: transcode pending`).
    pub fn has_webm(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.state == VideoState::Webm)
    }

    /// Whether `query` (case-insensitive, every word) names this recording: title, device, id,
    /// origin or a warning.
    pub fn matches(&self, query: &str) -> bool {
        let hay =
            format!("{} {} {} {} {}", self.title(), self.device, self.id, self.origin_label(), self.warnings.join(" ")).to_lowercase();
        query.split_whitespace().all(|w| hay.contains(&w.to_lowercase()))
    }
}

/// A format `recording_export` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Har,
    Perfetto,
    AutomobilePlan,
    Webm,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 4] = [Self::Har, Self::Perfetto, Self::AutomobilePlan, Self::Webm];

    /// The API's `format` value.
    pub fn id(self) -> &'static str {
        match self {
            Self::Har => "har",
            Self::Perfetto => "perfetto",
            Self::AutomobilePlan => "automobile_plan",
            Self::Webm => "webm",
        }
    }

    /// What a person calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Har => "HAR",
            Self::Perfetto => "Perfetto",
            Self::AutomobilePlan => "Test plan",
            Self::Webm => "WebM",
        }
    }

    /// What the file is named by.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Har => "har",
            Self::Perfetto => "pftrace",
            Self::AutomobilePlan => "yaml",
            Self::Webm => "webm",
        }
    }

    /// Whether `reveal` changes what is written (the video is never redacted).
    pub fn has_secrets(self) -> bool {
        self != Self::Webm
    }

    /// Whether `row` can be exported in this format right now: not while it is being recorded,
    /// and a WebM only once the transcode finished.
    pub fn offered_for(self, row: &Row) -> bool {
        !row.is_live() && (self != Self::Webm || row.has_webm())
    }
}

/// The file an export of recording `id` is written to: `simee-recording-<id>.<ext>`.
pub fn export_file_name(id: &str, format: ExportFormat) -> String {
    format!("simee-recording-{id}.{}", format.extension())
}

/// The rows `query` keeps, in order (all of them for an empty query).
pub fn filter<'a>(rows: &'a [Row], query: &str) -> Vec<&'a Row> {
    rows.iter().filter(|r| r.matches(query)).collect()
}

/// Whether any listed recording's video is still changing, so the list should be read again.
pub fn any_busy(rows: &[Row]) -> bool {
    rows.iter().any(Row::video_busy)
}

/// What every listed recording's video takes, and how many are pinned.
pub fn totals(rows: &[Row]) -> (u64, usize) {
    (rows.iter().map(Row::video_bytes).sum(), rows.iter().filter(|r| r.keep).count())
}

/// `1:05`, `1:02:03`: whole seconds, hours only when there are some.
pub fn duration(ns: u64) -> String {
    let s = ns / 1_000_000_000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// `512 B`, `340 KB`, `12.3 MB`, `1.5 GB`: binary steps, as the desktop's other sizes.
pub fn size(bytes: u64) -> String {
    match bytes {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// `just now`, `3 min ago`, `2 h ago`, `yesterday`, `5 days ago`.
pub fn age(secs: u64) -> String {
    match secs {
        0..=44 => "just now".into(),
        45..=3599 => format!("{} min ago", (secs / 60).max(1)),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn line(id: &str, state: &str, started: u64, video: Value) -> Value {
        json!({"id": id, "device": "pixel", "name": "Pixel 9", "platform": "android", "state": state,
               "origin": {"kind": "manual"}, "keep": true, "label": null, "started_unix_ms": started,
               "span": {"t0_ns": 0, "t1_ns": 65_000_000_000u64}, "video": video, "markers": 0, "warnings": []})
    }

    fn video(state: &str, bytes: u64) -> Value {
        json!({"state": state, "codec": "h264", "width": 1080, "height": 2400, "bytes": bytes})
    }

    #[test]
    fn running_first_then_newest() {
        let answer = json!({"recordings": [
            line("a", "complete", 1000, video("webm", 5)),
            line("b", "recording", 500, video("segments", 5)),
            line("c", "complete", 3000, video("webm", 5)),
            line("d", "partial", 2000, video("segments", 5)),
        ]});
        let ids: Vec<String> = parse(&answer).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["b", "c", "d", "a"]);
    }

    #[test]
    fn ties_break_on_the_newer_id() {
        let answer =
            json!({"recordings": [line("20260101-a", "complete", 7, Value::Null), line("20260101-b", "complete", 7, Value::Null)]});
        assert_eq!(parse(&answer)[0].id, "20260101-b");
    }

    #[test]
    fn a_line_without_an_id_is_dropped_and_unknown_fields_are_ignored() {
        let mut ok = line("a", "complete", 1, Value::Null);
        ok["future_field"] = json!({"x": 1});
        let answer = json!({"recordings": [json!({"state": "complete"}), ok, json!("junk")]});
        assert_eq!(parse(&answer).len(), 1);
        assert!(parse(&json!({})).is_empty());
    }

    #[test]
    fn titles_prefer_the_label_then_the_device() {
        let mut r = parse(&json!({"recordings": [line("a", "complete", 1, Value::Null)]})).remove(0);
        assert_eq!(r.title(), "Pixel 9");
        assert!(!r.is_named());
        r.name.clear();
        assert_eq!(r.title(), "pixel");
        r.device.clear();
        assert_eq!(r.title(), "a");
        r.label = Some("  ".into());
        assert_eq!(r.title(), "a", "a blank label is no label");
        r.label = Some("checkout crash".into());
        assert_eq!((r.title(), r.is_named()), ("checkout crash", true));
    }

    #[test]
    fn the_device_is_named_with_its_id() {
        let mut r = parse(&json!({"recordings": [line("a", "complete", 1, Value::Null)]})).remove(0);
        assert_eq!(r.device_label(), "Pixel 9 (pixel)");
        r.name.clear();
        assert_eq!(r.device_label(), "pixel");
        r.name = "pixel".into();
        assert_eq!(r.device_label(), "pixel", "no repeat");
    }

    #[test]
    fn video_states_read_in_words() {
        let words = |state: &str, progress: Option<f64>, rec: &str| {
            let mut v = video(state, 1);
            if let Some(p) = progress {
                v["progress"] = json!(p);
            }
            parse(&json!({"recordings": [line("a", rec, 1, v)]})).remove(0).video_label()
        };
        assert_eq!(words("segments", None, "complete"), "H.264, waiting to transcode");
        assert_eq!(words("segments", None, "recording"), "Recording");
        assert_eq!(words("transcoding", Some(0.426), "complete"), "Transcoding 43%");
        assert_eq!(words("transcoding", None, "complete"), "Transcoding");
        assert_eq!(words("webm", None, "complete"), "WebM");
        assert_eq!(words("failed", None, "partial"), "Transcode failed (H.264 kept)");
        let none = parse(&json!({"recordings": [line("a", "complete", 1, Value::Null)]})).remove(0);
        assert_eq!((none.video_label().as_str(), none.size_label().as_str()), ("No video", "no video"));
    }

    #[test]
    fn busy_means_running_or_transcoding() {
        let rows =
            parse(&json!({"recordings": [line("a", "complete", 1, video("webm", 1)), line("b", "complete", 2, video("segments", 1))]}));
        assert!(!any_busy(&rows), "waiting for the queue isn't moving yet");
        let rows = parse(&json!({"recordings": [line("a", "complete", 1, video("transcoding", 1))]}));
        assert!(any_busy(&rows));
        let rows = parse(&json!({"recordings": [line("a", "finalizing", 1, video("segments", 1))]}));
        assert!(any_busy(&rows));
    }

    #[test]
    fn delete_waits_for_the_writer() {
        let rows = parse(&json!({"recordings": [line("a", "recording", 1, Value::Null), line("b", "partial", 2, Value::Null)]}));
        assert!(rows.iter().find(|r| r.id == "a").is_some_and(|r| !r.can_delete()));
        assert!(rows.iter().find(|r| r.id == "b").is_some_and(Row::can_delete), "a crashed one can go");
    }

    #[test]
    fn origins_say_where_it_came_from() {
        let mut v = line("a", "complete", 1, Value::Null);
        assert_eq!(parse(&json!({"recordings": [v.clone()]}))[0].origin_label(), "Recorded");
        v["origin"] = json!({"kind": "ring_save"});
        assert_eq!(parse(&json!({"recordings": [v.clone()]}))[0].origin_label(), "Saved from the ring");
        v["origin"] = json!({"kind": "trigger", "reason": "budget_breach"});
        assert_eq!(parse(&json!({"recordings": [v]}))[0].origin_label(), "Triggered: budget_breach");
    }

    #[test]
    fn lengths_sizes_and_ages() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(65_000_000_000), "1:05");
        assert_eq!(duration(3_723_000_000_000), "1:02:03");
        assert_eq!(size(12), "12 B");
        assert_eq!(size(340 * 1024), "340 KB");
        assert_eq!(size(12 * (1 << 20) + (1 << 19)), "12.5 MB");
        assert_eq!(size(3 << 29), "1.5 GB");
        assert_eq!(age(10), "just now");
        assert_eq!(age(180), "3 min ago");
        assert_eq!(age(7200), "2 h ago");
        assert_eq!(age(90_000), "yesterday");
        assert_eq!(age(5 * 86_400), "5 days ago");
        let r = parse(&json!({"recordings": [line("a", "complete", 1_000_000, Value::Null)]})).remove(0);
        assert_eq!(r.length_label(), "1:05");
        assert_eq!(r.started_label(1_000_000 + 180_000), "3 min ago");
        assert_eq!(r.started_label(0), "just now", "a clock behind the recording's doesn't underflow");
    }

    #[test]
    fn filter_matches_every_word_anywhere() {
        let mut v = line("a", "complete", 1, Value::Null);
        v["label"] = json!("Checkout crash");
        let rows = parse(&json!({"recordings": [v, line("b", "complete", 2, Value::Null)]}));
        assert_eq!(filter(&rows, "").len(), 2);
        assert_eq!(filter(&rows, "checkout CRASH").len(), 1);
        assert_eq!(filter(&rows, "pixel").len(), 2);
        assert!(filter(&rows, "checkout nope").is_empty());
    }

    #[test]
    fn totals_count_bytes_and_pins() {
        let mut unpinned = line("b", "complete", 2, video("webm", 30));
        unpinned["keep"] = json!(false);
        let rows = parse(&json!({"recordings": [line("a", "complete", 1, video("webm", 12)), unpinned]}));
        assert_eq!(totals(&rows), (42, 1));
    }

    #[test]
    fn exports_are_named_by_recording_and_format() {
        assert_eq!(export_file_name("20261201-110000", ExportFormat::Har), "simee-recording-20261201-110000.har");
        assert_eq!(ExportFormat::AutomobilePlan.id(), "automobile_plan");
        assert!(ExportFormat::Har.has_secrets() && !ExportFormat::Webm.has_secrets());
    }

    #[test]
    fn a_webm_export_waits_for_the_transcode_and_none_for_a_live_take() {
        let rows = parse(&json!({"recordings": [
            line("a", "complete", 1, video("webm", 5)),
            line("b", "complete", 2, video("segments", 5)),
            line("c", "recording", 3, video("segments", 5)),
        ]}));
        let by = |id: &str| rows.iter().find(|r| r.id == id).expect("row");
        assert!(ExportFormat::Webm.offered_for(by("a")));
        assert!(!ExportFormat::Webm.offered_for(by("b")) && ExportFormat::Har.offered_for(by("b")));
        assert!(ExportFormat::ALL.iter().all(|f| !f.offered_for(by("c"))));
    }
}
