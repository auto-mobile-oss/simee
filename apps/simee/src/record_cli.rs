//! `simee record ...`, `simee recordings` and `simee recording ...`: a thin front over the
//! recording methods (`record_*`, `recordings`, `recording`, `recording_delete`; docs/api.md
//! "Recordings", #1040).
//!
//! `record start` is the owner of its take (or, where another process owns the device, its client): it runs the method here, keeps a short lease alive, waits for Ctrl-C
//! (or Enter, where there are no signals) and stops the take, so the files are finished and the
//! id printed. `--detach` asks a running `simee serve` instead, which holds the take (and its
//! lease) after this command exits.

use std::io::Write;
use std::time::Duration;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

use super::{items, number, text};

/// What the record commands call: the method table, here (`call_here`: a take that lives and dies
/// with this process) or on a running server (`call`: wherever the transport sends it).
pub trait Api {
    fn call(&mut self, method: &str, params: Value) -> Result<Value>;
    fn call_here(&mut self, method: &str, params: Value) -> Result<Value>;
    /// A call that goes to the running server (after `server` said one answers), whatever the method.
    fn call_server(&mut self, method: &str, params: Value) -> Result<Value>;
    /// Starts a detached, low-priority transcode worker when recordings wait for one and none runs
    /// (the foreground `start` does this on its way out); whether it did.
    fn transcode_worker(&mut self, id: &str) -> Result<bool>;
    /// Whether a server answers `call`, and why not otherwise.
    fn server(&mut self) -> Result<()>;
}

/// `simee record`'s commands.
#[derive(Subcommand, Debug)]
pub enum RecordCmd {
    /// Record a device's screen. In the foreground until Ctrl-C, then stops and prints the
    /// recording's id and directory; with `--detach` a running `simee serve` holds it.
    Start(StartArgs),
    /// Stop a recording this process or the server holds: seals its last segment and prints it.
    Stop {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Put a labeled marker on a running recording (by id, or every one on a device).
    Mark(MarkArgs),
    /// A recording's state, or every recording running on a device. With `--lease-token` it
    /// renews that recording's lease.
    Status(StatusArgs),
    /// Add rows of your own (a test's steps, an agent's tool calls) to a track of a running recording.
    Track(TrackArgs),
}

/// `simee record start`'s arguments (their own types, so clap builds each in a frame of its own).
#[derive(clap::Args, Debug)]
pub struct StartArgs {
    device: String,
    /// Frames per second (default: the device's running encoder's, else 30).
    #[arg(long)]
    fps: Option<u32>,
    /// The longest side of the encoded picture in pixels (default: the running encoder's, else 1280; 0 is full size).
    #[arg(long)]
    max_size: Option<u32>,
    /// Target bitrate in bits per second (default 2500000).
    #[arg(long)]
    bitrate: Option<u32>,
    /// A preset for the three above, each of which wins over it: low (15 fps, 720, 1 Mbit/s), medium (the defaults) or high (60 fps, full size, 8 Mbit/s).
    #[arg(long, value_parser = ["low", "medium", "high"])]
    quality: Option<String>,
    /// End the recording by itself after this many seconds.
    #[arg(long)]
    max_duration: Option<u64>,
    /// Hand the recording to a running `simee serve` and return: it ends at `record stop`,
    /// when its lease (`--lease`, renewed by `record status --lease-token`) lapses, or when
    /// the server exits.
    #[arg(long)]
    detach: bool,
    /// With `--detach`: the lease in seconds (default 120; 0 is none).
    #[arg(long, requires = "detach")]
    lease: Option<u64>,
    /// Don't pin the recording against pruning (it is pinned by default).
    #[arg(long)]
    no_keep: bool,
    /// Hold the recording for a program that copies it, for this many seconds after it ends: it isn't pruned or deleted (`recording release` lets go).
    #[arg(long, value_name = "SECONDS")]
    hold: Option<u64>,
    /// Also record the device's audio (video only by default).
    #[arg(long)]
    audio: bool,
    /// Record the iOS device's external display (`simee external-display`) instead of its own screen.
    #[arg(long, value_parser = ["main", "external"])]
    display: Option<String>,
    #[arg(long)]
    json: bool,
}

impl StartArgs {
    /// Whether the recording goes to a server instead of living in this process.
    pub fn detach(&self) -> bool {
        self.detach
    }
}

/// `simee record mark`'s arguments.
#[derive(clap::Args, Debug)]
pub struct MarkArgs {
    label: String,
    /// The recording's id, as `record stop` and `record status` take it (or `--device`).
    #[arg(conflicts_with_all = ["device", "id_flag"], required_unless_present_any = ["device", "id_flag"])]
    id: Option<String>,
    /// The recording's id (an alias of the positional one).
    #[arg(long = "id", conflicts_with = "device")]
    id_flag: Option<String>,
    #[arg(long)]
    device: Option<String>,
    #[arg(long)]
    json: bool,
}

/// What `simee record track` and `simee recording import-track` both say of the track.
#[derive(clap::Args, Debug)]
pub struct TrackNames {
    /// The track's name: 1 to 32 of a-z, 0-9, `-` and `_`.
    #[arg(long)]
    track: String,
    /// The name a player shows for the track.
    #[arg(long)]
    label: Option<String>,
    /// The track's color, `#rrggbb`.
    #[arg(long)]
    color: Option<String>,
}

/// `simee record track`'s arguments.
#[derive(clap::Args, Debug)]
pub struct TrackArgs {
    /// The recording's id.
    id: String,
    #[command(flatten)]
    names: TrackNames,
    /// The rows, as a JSON list or one JSON object a line (default: read from standard input, which keeps a secret out of the process list).
    #[arg(long)]
    rows: Option<String>,
    /// A name of yours for these rows: the same call again writes nothing and gets the first answer.
    #[arg(long)]
    batch: Option<String>,
    #[arg(long)]
    json: bool,
}

/// `simee record status`'s arguments.
#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    #[arg(conflicts_with = "device", required_unless_present = "device")]
    id: Option<String>,
    #[arg(long)]
    device: Option<String>,
    /// The token `record start --detach` printed (also `SIMEE_LEASE_TOKEN`): the only thing that renews a lease.
    #[arg(long, env = "SIMEE_LEASE_TOKEN", hide_env_values = true, requires = "id")]
    lease_token: Option<String>,
    #[arg(long)]
    json: bool,
}

/// `simee recording`'s commands.
#[derive(Subcommand, Debug)]
pub enum RecordingCmd {
    /// One recording's manifest, as JSON (redacted unless `--reveal`).
    Show {
        id: String,
        /// As recorded, with its attachments, not redacted (a person's call).
        #[arg(long)]
        reveal: bool,
    },
    /// Delete a recording and its files (a running one is refused, and one that a program holds for a copy).
    Rm {
        id: String,
        /// Even when a program holds it for a copy.
        #[arg(long)]
        force: bool,
    },
    /// Pin a recording against pruning, or with `--unpin` let it be pruned.
    Keep {
        id: String,
        #[arg(long)]
        unpin: bool,
    },
    /// A page of one track's rows (redacted unless `--reveal`), a JSON object a line.
    Events(EventsArgs),
    /// The screen at a time in a recording, written as a PNG.
    Frame(FrameArgs),
    /// Compare how the content moved in two recordings of the same steps, such as one plan run against
    /// two builds. Fails when a step moved differently.
    Motion(MotionArgs),
    /// Attach a capture to a recording: a perf record (`--record`) or a file or directory (`--path`), placed on the recording's timeline.
    Attach(AttachArgs),
    /// Add a whole track of your own rows to a finished recording, from a file with one JSON object a line.
    ImportTrack(ImportTrackArgs),
    /// Write a recording out in another format (`har`: its network flows; `perfetto`: its timeline; `automobile_plan`: its input as an AutoMobile plan; `webm`: its video, trimmed; `bundle`: a redacted copy of the whole recording, as a tar archive).
    Export(ExportArgs),
    /// What of a recording can be copied now, while it records or after, and whether that is all of it.
    Files(FilesArgs),
    /// Hold a recording while you copy it: it isn't pruned or deleted until `release` or the end of the hold.
    Hold(HoldArgs),
    /// Let go of a hold when the copy is done.
    Release {
        id: String,
        /// The hold's id, as `hold` or `record start --hold` printed it.
        hold: String,
        #[arg(long)]
        json: bool,
    },
}

/// `simee recording files`'s arguments.
#[derive(clap::Args, Debug)]
pub struct FilesArgs {
    id: String,
    /// Only what is new since this cursor (the last answer's), and the files that still change.
    #[arg(long, value_name = "CURSOR")]
    since: Option<u64>,
    /// Wait up to this long for something new, in milliseconds (at most 30000).
    #[arg(long)]
    wait_ms: Option<u64>,
    #[arg(long)]
    json: bool,
}

/// `simee recording hold`'s arguments.
#[derive(clap::Args, Debug)]
pub struct HoldArgs {
    id: String,
    /// How long, in seconds: from now, or from the end of a recording that is still running (default 3600; at most 604800, 7 days).
    #[arg(long)]
    ttl: Option<u64>,
    /// Whose it is, for whoever finds the recording held.
    #[arg(long)]
    label: Option<String>,
    /// Renew this hold instead of taking another.
    #[arg(long, value_name = "HOLD")]
    renew: Option<String>,
    #[arg(long)]
    json: bool,
}

/// `simee recording attach`'s arguments.
#[derive(clap::Args, Debug)]
pub struct AttachArgs {
    id: String,
    /// A perf record's id (`simee perf records` lists them): its artifact, and its time range through the recording's clock.
    #[arg(long, conflicts_with = "path", required_unless_present = "path")]
    record: Option<String>,
    /// A file or directory on this host to copy in (links aren't followed).
    #[arg(long)]
    path: Option<std::path::PathBuf>,
    /// What it is: `perfetto`, `xctrace`, `hprof`, … (a record's own kind by default; required with `--path`).
    #[arg(long, required_unless_present = "record")]
    kind: Option<String>,
    /// Where it starts, in nanoseconds on the recording clock (default: the record's, else the recording's start).
    #[arg(long)]
    t0_ns: Option<u64>,
    /// Where it ends (default: the record's, else the recording's end).
    #[arg(long)]
    t1_ns: Option<u64>,
    /// Its file name in the recording (default: the file's own).
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    json: bool,
}

/// `simee recording import-track`'s arguments.
#[derive(clap::Args, Debug)]
pub struct ImportTrackArgs {
    id: String,
    /// The file, one row a line as JSON (at most 64 MiB).
    #[arg(long)]
    path: std::path::PathBuf,
    #[command(flatten)]
    names: TrackNames,
    /// What the rows' times are: `recording` (`t_ns`, ns from the recording's start; the default) or `unix_ms` (`t_ms`, Unix milliseconds).
    #[arg(long, value_parser = ["recording", "unix_ms"])]
    clock: Option<String>,
    /// Put these rows in place of the track of this name, whose own are then gone for good.
    #[arg(long)]
    replace: bool,
    #[arg(long)]
    json: bool,
}

/// `simee recording export`'s arguments.
#[derive(clap::Args, Debug)]
pub struct ExportArgs {
    id: String,
    /// The format: `har` (the network flows as HAR 1.2) `perfetto` (the timeline, for ui.perfetto.dev) `automobile_plan` (taps, swipes, text and keys as an AutoMobile test plan) `webm` (the video, a keyframe-aligned copy of the range) `mp4` (the same as one H.264 file any player opens) or `bundle` (a redacted copy of the recording: manifest, tracks, video, as a tar archive).
    #[arg(long, value_parser = ["har", "perfetto", "automobile_plan", "webm", "mp4", "bundle"])]
    format: String,
    /// Where to write the file (replaced if there; readable by you only).
    #[arg(short, long)]
    out: std::path::PathBuf,
    /// From this time (nanoseconds on the recording clock), inclusive.
    #[arg(long)]
    from_ns: Option<u64>,
    /// Until this time, exclusive.
    #[arg(long)]
    to_ns: Option<u64>,
    /// Secrets as recorded, not redacted (a person's call).
    #[arg(long)]
    reveal: bool,
    /// Draw the taps, swipes and drags into the video (mp4 and webm; needs ffmpeg).
    #[arg(long)]
    touches: bool,
    /// A touch ring's diameter, as a fraction of the picture's width (default 0.08).
    #[arg(long, requires = "touches")]
    touch_size: Option<f64>,
    /// The touches' color, #rrggbb (default white).
    #[arg(long, requires = "touches")]
    touch_color: Option<String>,
    /// How long a touch fades once the finger is up, in milliseconds (default 450).
    #[arg(long, requires = "touches")]
    touch_fade_ms: Option<u64>,
    #[arg(long)]
    json: bool,
}

/// `simee recording events`'s arguments (their own type, so clap builds them in a frame of their own).
#[derive(clap::Args, Debug)]
pub struct EventsArgs {
    id: String,
    /// events, logs, network, perf, signposts or client (rows added with `record track`).
    #[arg(long, value_parser = ["events", "logs", "network", "perf", "signposts", "client"])]
    track: String,
    /// The log file or the client's track, when the recording has several.
    #[arg(long)]
    source: Option<String>,
    /// From this time (nanoseconds on the recording clock), inclusive.
    #[arg(long)]
    from_ns: Option<u64>,
    /// Until this time, exclusive.
    #[arg(long)]
    to_ns: Option<u64>,
    /// Only rows whose text has this (case-insensitive).
    #[arg(short, long)]
    query: Option<String>,
    #[arg(long)]
    limit: Option<u64>,
    /// The `more:` cursor a page printed.
    #[arg(long)]
    cursor: Option<String>,
    /// The newest rows before the cursor (or `--to-ns`), to page back.
    #[arg(long)]
    reverse: bool,
    /// Rows as recorded, not redacted (a person's call: secrets and typed text).
    #[arg(long)]
    reveal: bool,
    /// The whole answer, not a row a line.
    #[arg(long)]
    json: bool,
}

/// `simee recording frame`'s arguments.
#[derive(clap::Args, Debug)]
pub struct FrameArgs {
    id: String,
    /// The time, in nanoseconds on the recording clock: the frame at or before it.
    t_ns: u64,
    /// Where to write the PNG (default `<id>-<t_ns>.png` here).
    #[arg(short, long)]
    out: Option<std::path::PathBuf>,
    /// The last frame this screen of a foldable showed at or before the time.
    #[arg(long, value_parser = ["outer", "inner"])]
    display: Option<String>,
    /// The longest side, in pixels.
    #[arg(long)]
    max_size: Option<u32>,
    #[arg(long)]
    json: bool,
}

/// `simee recording motion`'s arguments.
#[derive(clap::Args, Debug)]
pub struct MotionArgs {
    /// The recording that moves as it should.
    before: String,
    /// The one to check.
    after: String,
    /// Points the content may be apart (default 12).
    #[arg(long, value_name = "POINTS")]
    tolerance_pt: Option<f64>,
    /// How much earlier or later it may be there, in ms (default 50).
    #[arg(long, value_name = "MS")]
    tolerance_ms: Option<u64>,
    #[arg(long)]
    json: bool,
}

/// The lease of a foreground `record start`, and how often it is renewed: a take outlives a
/// killed command by at most this long.
const FOREGROUND_LEASE_S: u64 = 30;
const FOREGROUND_RENEW: Duration = Duration::from_secs(10);
const FOREGROUND_POLL: Duration = Duration::from_millis(250);

/// Runs a `record` command. `wait` sleeps up to a duration and says whether the foreground
/// `start` should stop (Ctrl-C).
pub fn run(command: RecordCmd, api: &mut dyn Api, wait: &mut dyn FnMut(Duration) -> bool, out: &mut dyn Write) -> Result<()> {
    let print_json = |out: &mut dyn Write, v: &Value| -> Result<()> { Ok(writeln!(out, "{}", serde_json::to_string_pretty(v)?)?) };
    match command {
        RecordCmd::Start(StartArgs {
            device,
            fps,
            max_size,
            bitrate,
            quality,
            max_duration,
            detach,
            lease,
            no_keep,
            hold,
            audio,
            display,
            json,
        }) => {
            let mut params = json!({"device": device});
            if let Some(display) = display {
                params["display"] = json!(display);
            }
            let mut video: serde_json::Map<String, Value> = [("fps", fps), ("max_size", max_size), ("bitrate", bitrate)]
                .into_iter()
                .filter_map(|(k, v)| Some((k.to_owned(), json!(v?))))
                .collect();
            if let Some(quality) = quality {
                video.insert("quality".to_owned(), json!(quality));
            }
            if let Some(max) = max_duration {
                params["max_duration_s"] = json!(max);
            }
            if !video.is_empty() {
                params["video"] = Value::Object(video);
            }
            if no_keep {
                params["keep"] = json!(false);
            }
            if let Some(hold) = hold {
                params["hold_s"] = json!(hold);
            }
            if audio {
                params["audio"] = json!(true);
            }
            if detach {
                api.server().map_err(|e| {
                    e.context("`record start --detach` needs a running server of this build (`simee serve`) to hold the recording")
                })?;
                if let Some(lease) = lease {
                    params["lease_s"] = json!(lease);
                }
                let r = api.call_server("record_start", params)?;
                if json {
                    return print_json(out, &r);
                }
                writeln!(out, "id: {}", text(&r["id"]))?;
                writeln!(out, "lease_token: {}", text(&r["lease_token"]))?;
                if let Some(hold) = r["hold"]["hold"].as_str() {
                    writeln!(out, "hold: {hold}")?;
                }
                writeln!(
                    out,
                    "renew it with `simee record status {} --lease-token <token>`; stop it with `simee record stop {}`",
                    text(&r["id"]),
                    text(&r["id"])
                )?;
                return Ok(());
            }
            // Leased and renewed while this command lives: when another process owns the device the take
            // runs there, and a killed command must not leave it recording for good.
            params["lease_s"] = json!(FOREGROUND_LEASE_S);
            let started = api.call_here("record_start", params)?;
            let id = text(&started["id"]);
            if !json {
                writeln!(out, "recording {id} to {} (Ctrl-C stops it)", text(&started["dir"]))?;
                if let Some(hold) = started["hold"]["hold"].as_str() {
                    writeln!(out, "held by {hold}: let go with `simee recording release {id} {hold}`")?;
                }
                out.flush()?;
            }
            let (mut waited, token) = (Duration::ZERO, started["lease_token"].clone());
            // Its own end is the recorder's to keep; this command then only has to notice.
            let ends = max_duration.map(|s| std::time::Instant::now() + Duration::from_secs(s));
            while !wait(FOREGROUND_POLL) && ends.is_none_or(|at| std::time::Instant::now() < at) {
                waited += FOREGROUND_POLL;
                if waited >= FOREGROUND_RENEW {
                    waited = Duration::ZERO;
                    // A renewal that fails (the owner is busy) is tried again next time; `record_stop` says if the take is gone.
                    let _ = api.call_here("record_status", json!({"id": id, "lease_token": token}));
                }
            }
            let stopped = api.call_here("record_stop", json!({"id": id}))?;
            // The take is finished: its video waits for the transcode, which a detached worker does
            // (one per host) while this command returns.
            let _ = api.transcode_worker(&id);
            if json {
                return print_json(out, &stopped);
            }
            write!(out, "{}", stopped_text(&stopped))?;
        }
        RecordCmd::Stop { id, json } => {
            let r = api.call("record_stop", json!({"id": id}))?;
            if json {
                return print_json(out, &r);
            }
            write!(out, "{}", stopped_text(&r))?;
        }
        RecordCmd::Mark(MarkArgs { label, id, id_flag, device, json }) => {
            let id = id.or(id_flag);
            let mut params = json!({"label": label});
            match (id, device) {
                (Some(id), _) => params["id"] = json!(id),
                (None, Some(device)) => params["device"] = json!(device),
                (None, None) => anyhow::bail!("give --id or --device"),
            }
            let r = api.call("record_mark", params)?;
            if json {
                return print_json(out, &r);
            }
            writeln!(out, "marked at {:.3} s", number(&r["t_ns"]) / 1e9)?;
        }
        RecordCmd::Track(args) => add_rows(args, api, &mut std::io::stdin().lock(), out)?,
        RecordCmd::Status(StatusArgs { id, device, lease_token, json }) => {
            let mut params = json!({});
            match (id, device) {
                (Some(id), _) => params["id"] = json!(id),
                (None, device) => params["device"] = json!(device),
            }
            if let Some(token) = lease_token {
                params["lease_token"] = json!(token);
            }
            let r = api.call("record_status", params)?;
            if json {
                return print_json(out, &r);
            }
            match r["takes"].as_array() {
                Some(takes) if takes.is_empty() => {
                    writeln!(out, "nothing is recording on that device here (ring: {})", ring_text(&r["ring"]))?
                }
                Some(takes) => takes.iter().try_for_each(|t| writeln!(out, "{}", status_line(t)))?,
                None => writeln!(out, "{}", status_line(&r))?,
            }
        }
    }
    Ok(())
}

/// A ring as `record_status {device}` gives it: `off`, or its window and what it holds.
fn ring_text(ring: &Value) -> String {
    match ring.as_str() {
        Some(s) => s.to_owned(),
        None => format!("armed, {} s, {} bytes held", ring["seconds"], ring["fill"]),
    }
}

/// `simee recordings`'s arguments (their own type, so clap builds them in a frame of their own).
#[derive(clap::Args, Debug)]
pub struct ListArgs {
    /// Only this device's (its id as the performance store names it).
    device: Option<String>,
    /// At most this many; the output names the cursor for the next page.
    #[arg(long)]
    limit: Option<u64>,
    #[arg(long)]
    cursor: Option<String>,
    #[arg(long)]
    json: bool,
}

/// `simee recordings`.
pub fn list(api: &mut dyn Api, args: ListArgs, out: &mut dyn Write) -> Result<()> {
    let ListArgs { device, limit, cursor, json } = args;
    let mut params = json!({"device": device});
    if let Some(limit) = limit {
        params["limit"] = json!(limit);
    }
    if let Some(cursor) = cursor {
        params["cursor"] = json!(cursor);
    }
    let r = api.call("recordings", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    let rows = items(&r["recordings"]);
    if rows.is_empty() {
        writeln!(out, "no recordings")?;
    }
    for m in rows {
        let video = &m["video"];
        writeln!(
            out,
            "{}  {}  {}  {:.1} s  {} KiB  {} marker(s){}",
            text(&m["id"]),
            text(&m["device"]),
            text(&m["state"]),
            number(&m["span"]["t1_ns"]) / 1e9,
            number(&video["bytes"]) as u64 / 1024,
            number(&m["markers"]),
            if m["keep"] == json!(false) { "  (unpinned)" } else { "" },
        )?;
    }
    if let Some(next) = r["next_cursor"].as_str() {
        writeln!(out, "more: --cursor {next}")?;
    }
    Ok(())
}

/// `simee recording ...`.
pub fn recording(command: RecordingCmd, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    match command {
        RecordingCmd::Show { id, reveal } => {
            let params = if reveal { json!({"id": id, "reveal": true}) } else { json!({"id": id}) };
            writeln!(out, "{}", serde_json::to_string_pretty(&api.call("recording", params)?)?)?;
        }
        RecordingCmd::Rm { id, force } => {
            let mut params = json!({"id": id});
            if force {
                params["force"] = json!(true);
            }
            let r = api.call("recording_delete", params)?;
            writeln!(out, "deleted {}", text(&r["deleted"]))?;
        }
        RecordingCmd::Keep { id, unpin } => {
            let r = api.call("recording", json!({"id": id, "keep": !unpin}))?;
            writeln!(out, "{} is {}", text(&r["id"]), if unpin { "unpinned" } else { "pinned" })?;
        }
        RecordingCmd::Events(args) => events(args, api, out)?,
        RecordingCmd::Frame(args) => frame(args, api, out)?,
        RecordingCmd::Motion(args) => motion(args, api, out)?,
        RecordingCmd::Attach(args) => attach(args, api, out)?,
        RecordingCmd::ImportTrack(args) => import_track(args, api, out)?,
        RecordingCmd::Export(args) => export(args, api, out)?,
        RecordingCmd::Files(args) => files(args, api, out)?,
        RecordingCmd::Hold(args) => hold(args, api, out)?,
        RecordingCmd::Release { id, hold, json } => {
            let r = api.call("recording_release", json!({"id": id, "hold": hold}))?;
            if json {
                return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
            }
            let said = match (r["released"] == json!(true), r["expired_unix_ms"].is_null()) {
                (true, _) => "released",
                (false, false) => "had run out: files may have gone before the copy was done",
                (false, true) => "was released already, or isn't one of this recording",
            };
            writeln!(out, "{hold} {said}")?;
        }
    }
    Ok(())
}

/// `simee recording events`: the rows as JSON lines, then the cursor for the next page.
fn events(args: EventsArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let EventsArgs { id, track, source, from_ns, to_ns, query, limit, cursor, reverse, reveal, json } = args;
    let mut params = json!({"id": id, "track": track});
    for (key, value) in [
        ("source", json!(source)),
        ("from_ns", json!(from_ns)),
        ("to_ns", json!(to_ns)),
        ("q", json!(query)),
        ("limit", json!(limit)),
        ("cursor", json!(cursor)),
    ] {
        if !value.is_null() {
            params[key] = value;
        }
    }
    if reverse {
        params["reverse"] = json!(true);
    }
    if reveal {
        params["reveal"] = json!(true);
    }
    let r = api.call("recording_events", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    for row in items(&r["rows"]) {
        writeln!(out, "{row}")?;
    }
    if let Some(next) = r["next_cursor"].as_str() {
        writeln!(out, "more: --cursor {next}{}", if reverse { " --reverse" } else { "" })?;
    }
    Ok(())
}

/// `simee recording frame`: the PNG goes to a file (an absolute path: the server writes it).
fn frame(args: FrameArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let FrameArgs { id, t_ns, out: path, display, max_size, json } = args;
    let path = match path {
        Some(p) => p,
        None => std::path::PathBuf::from(format!("{id}-{t_ns}.png")),
    };
    let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
    let mut params = json!({"id": id, "t_ns": t_ns, "path": path.to_string_lossy()});
    if let Some(max_size) = max_size {
        params["max_size"] = json!(max_size);
    }
    if let Some(display) = display {
        params["display"] = json!(display);
    }
    let r = api.call("recording_frame", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    let screen = r["display"].as_str().map(|d| format!(", the {d} screen")).unwrap_or_default();
    let shown = number(&r["t_ns"]) as u64;
    writeln!(out, "{} (the frame at {shown} ns of {t_ns} ns asked, from {}{screen})", path.display(), text(&r["source"]))?;
    Ok(())
}

/// `simee recording motion`: an error when a step moved differently, for a script.
fn motion(args: MotionArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let MotionArgs { before, after, tolerance_pt, tolerance_ms, json } = args;
    let mut params = json!({"before": before, "after": after});
    if let Some(pt) = tolerance_pt {
        params["tolerance_pt"] = json!(pt);
    }
    if let Some(ms) = tolerance_ms {
        params["tolerance_ms"] = json!(ms);
    }
    let r = api.call("recording_motion", params)?;
    let steps = r["steps"].as_array().map_or(&[][..], Vec::as_slice);
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        for s in steps {
            let d = &s["divergence"];
            let says = if d.is_null() {
                "the same".to_owned()
            } else {
                format!(
                    "differs {} ms in, {} to {} pt down the screen: {} pt before, {} pt after",
                    d["worst_ms"], d["top_pt"], d["bottom_pt"], d["before_pt"], d["after_pt"]
                )
            };
            let began = match (s["before_began_ms"].as_i64(), s["after_began_ms"].as_i64()) {
                (Some(b), Some(a)) => format!(" (began {b} ms after it before, {a} ms after)"),
                _ => String::new(),
            };
            writeln!(out, "{} {}: {says}{began}", s["step"], text(&s["what"]))?;
        }
    }
    match r["diverged_step"].as_u64() {
        Some(step) => anyhow::bail!("step {step} of {} moved differently", steps.len()),
        None => Ok(()),
    }
}

/// `simee recording attach`: a `--path` is read by the server, so it is made absolute.
fn attach(args: AttachArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let AttachArgs { id, record, path, kind, t0_ns, t1_ns, name, json } = args;
    let mut params = json!({"id": id});
    if let Some(path) = path {
        let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
        params["path"] = json!(path.to_string_lossy());
    }
    for (key, value) in
        [("record_id", json!(record)), ("kind", json!(kind)), ("t0_ns", json!(t0_ns)), ("t1_ns", json!(t1_ns)), ("name", json!(name))]
    {
        if !value.is_null() {
            params[key] = value;
        }
    }
    let r = api.call("recording_attach", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    let a = &r["attached"];
    writeln!(
        out,
        "{} attached to {} as {} ({}, {:.3}-{:.3} s)",
        text(&a["name"]),
        text(&r["id"]),
        text(&a["path"]),
        text(&a["kind"]),
        number(&a["t0_ns"]) / 1e9,
        number(&a["t1_ns"]) / 1e9,
    )?;
    Ok(())
}

/// The parameters both track commands send.
fn track_params(id: &str, names: TrackNames) -> Value {
    let mut params = json!({"id": id, "track": names.track});
    for (key, value) in [("label", names.label), ("color", names.color)] {
        if let Some(value) = value {
            params[key] = json!(value);
        }
    }
    params
}

/// What a track command answers: the rows written, and each count that isn't 0.
fn track_text(r: &Value, notes: &[(&str, &str)]) -> String {
    let mut said =
        format!("{} row(s) written to {} of {} ({} in all)", number(&r["written"]), text(&r["track"]), text(&r["id"]), number(&r["count"]));
    for (key, what) in notes {
        let n = number(&r[*key]);
        if n > 0.0 {
            said.push_str(&format!("\n{n} {what}"));
        }
    }
    said + "\n"
}

/// The most `simee record track` reads of its input: rows of 1 MiB, however they are spaced.
const MAX_INPUT: u64 = 2 << 20;

/// `simee record track`: the rows of `--rows`, else of `input`.
fn add_rows(args: TrackArgs, api: &mut dyn Api, input: &mut dyn std::io::Read, out: &mut dyn Write) -> Result<()> {
    let TrackArgs { id, names, rows, batch, json } = args;
    let rows = match rows {
        Some(rows) => rows.into_bytes(),
        None => {
            // A pipe that never ends isn't read to its end, and one cut short would lose rows without a word.
            let mut read = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(input, MAX_INPUT + 1), &mut read)?;
            if read.len() as u64 > MAX_INPUT {
                anyhow::bail!(
                    "standard input has over 2 MiB, and a call takes at most 1 MiB of rows: send them in several calls. Nothing was sent"
                );
            }
            read
        }
    };
    let mut params = track_params(&id, names);
    params["rows"] = sim_api::client_rows(&rows).map_err(anyhow::Error::msg)?.into();
    if let Some(batch) = batch {
        params["batch"] = json!(batch);
    }
    let r = api.call("record_track_append", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    if r["repeated"] == true {
        return Ok(writeln!(out, "already written: {} row(s) in {}", number(&r["count"]), text(&r["track"]))?);
    }
    write!(
        out,
        "{}",
        track_text(&r, &[("moved", "moved to where the track or the recording was"), ("redacted_fields", "secret value(s) taken out")])
    )?;
    if let Some(warning) = r["warning"].as_str() {
        writeln!(out, "{warning}")?;
    }
    Ok(())
}

/// `simee recording import-track`: the file is read by the server, so its path is made absolute.
fn import_track(args: ImportTrackArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let ImportTrackArgs { id, path, names, clock, replace, json } = args;
    let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
    let mut params = track_params(&id, names);
    params["path"] = json!(path.to_string_lossy());
    if let Some(clock) = clock {
        params["clock"] = json!(clock);
    }
    if replace {
        params["replace"] = json!(true);
    }
    let r = api.call("recording_track_import", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    if r["unchanged"] == true {
        return Ok(writeln!(out, "unchanged: {} has these {} row(s) already", text(&r["track"]), number(&r["count"]))?);
    }
    let notes = [
        ("moved", "moved to the recording's end"),
        ("skipped", "left out: after the recording's end"),
        ("ambiguous", "at a time that happened twice (the clock was set back): taken as the later one"),
        ("jumped", "at a time the clock jumped over: placed at the recording's next clock reading"),
        ("redacted_fields", "secret value(s) taken out"),
    ];
    Ok(write!(out, "{}", track_text(&r, &notes))?)
}

/// `simee recording export`: the file is written by the server, so its path is made absolute.
fn export(args: ExportArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let ExportArgs { id, format, out: path, from_ns, to_ns, reveal, touches, touch_size, touch_color, touch_fade_ms, json } = args;
    let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
    let mut params = json!({"id": id, "format": format, "path": path.to_string_lossy()});
    if from_ns.is_some() || to_ns.is_some() {
        let range: serde_json::Map<String, Value> =
            [("from_ns", from_ns), ("to_ns", to_ns)].into_iter().filter_map(|(k, v)| Some((k.to_owned(), json!(v?)))).collect();
        params["range"] = Value::Object(range);
    }
    if reveal {
        params["reveal"] = json!(true);
    }
    if touches {
        let style: serde_json::Map<String, Value> = [
            ("size", touch_size.map(|s| json!(s))),
            ("color", touch_color.map(|c| json!(c))),
            ("fade_ms", touch_fade_ms.map(|f| json!(f))),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k.to_owned(), v?)))
        .collect();
        params["touches"] = if style.is_empty() { json!(true) } else { Value::Object(style) };
    }
    let r = api.call("recording_export", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    let warnings = items(&r["warnings"]).iter().map(|w| w.as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>();
    writeln!(
        out,
        "{} ({} bytes, {}{})",
        path.display(),
        number(&r["bytes"]) as u64,
        if r["redacted"] == json!(true) { "redacted" } else { "NOT redacted" },
        if warnings.is_empty() { String::new() } else { format!("; {}", warnings.join(", ")) },
    )?;
    Ok(())
}

/// `simee recording files`: a line for each file, what is gone, and the cursor to go on from.
fn files(args: FilesArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let FilesArgs { id, since, wait_ms, json } = args;
    let mut params = json!({"id": id});
    if let Some(since) = since {
        params["since"] = json!(since);
    }
    if let Some(wait_ms) = wait_ms {
        params["wait_ms"] = json!(wait_ms);
    }
    let r = api.call("recording_files", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    if r["reset"] == json!(true) {
        writeln!(out, "the cursor is past the end: every file is listed again")?;
    }
    for f in items(&r["files"]) {
        let sha256 = f["sha256"].as_str().map(|s| format!("  sha256:{s}")).unwrap_or_default();
        writeln!(out, "{}  {}  {} bytes{sha256}", text(&f["promise"]), text(&f["path"]), number(&f["bytes"]) as u64)?;
    }
    for gone in items(&r["superseded"]) {
        let by = gone["by"].as_str().map(|by| format!(" (now in {by})")).unwrap_or_default();
        writeln!(out, "gone  {}{by}", text(&gone["path"]))?;
    }
    for path in items(&r["unreadable"]) {
        writeln!(out, "unreadable  {}", text(path))?;
    }
    if let Some(e) = r["seal_error"].as_str() {
        writeln!(out, "warning: not every file could be sealed: {e}")?;
    }
    let cursor = &r["cursor"];
    if r["final"] == json!(true) {
        writeln!(out, "final: this is the whole recording (cursor {cursor})")?;
    } else {
        writeln!(out, "{}: --since {cursor}", if r["more"] == json!(true) { "more" } else { "not final yet, go on with" })?;
    }
    Ok(())
}

/// `simee recording hold`.
fn hold(args: HoldArgs, api: &mut dyn Api, out: &mut dyn Write) -> Result<()> {
    let HoldArgs { id, ttl, label, renew, json } = args;
    let mut params = json!({"id": id});
    for (key, value) in [("ttl_s", json!(ttl)), ("label", json!(label)), ("hold", json!(renew))] {
        if !value.is_null() {
            params[key] = value;
        }
    }
    let r = api.call("recording_hold", params)?;
    if json {
        return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
    }
    let from = if r["until_unix_ms"].is_null() { "after the recording ends" } else { "from now" };
    writeln!(out, "{} holds {} for {} s {from}", text(&r["hold"]), text(&r["id"]), r["ttl_s"])?;
    Ok(())
}

/// A stopped recording: where it is and what it holds.
fn stopped_text(m: &Value) -> String {
    let video = &m["video"];
    let mut out = format!(
        "{} {}: {:.1} s, {} KiB of video, {} marker(s)\n",
        text(&m["id"]),
        text(&m["state"]),
        number(&m["span"]["t1_ns"]) / 1e9,
        number(&video["bytes"]) as u64 / 1024,
        number(&m["markers"]),
    );
    for w in items(&m["warnings"]) {
        out.push_str(&format!("warning: {}\n", text(w)));
    }
    out
}

/// One line of a take's status.
fn status_line(t: &Value) -> String {
    let video = &t["video"];
    let mut line = format!("{} {} {} t={:.1}s", text(&t["id"]), text(&t["device"]), text(&t["state"]), number(&t["t_ns"]) / 1e9);
    if let Some(n) = video["segments"].as_u64() {
        line.push_str(&format!(" {n} segment(s)"));
    }
    if let Some(n) = video["dropped"].as_u64().filter(|n| *n > 0) {
        line.push_str(&format!(" {n} unit(s) dropped"));
    }
    if let Some(s) = t["lease_expires_in_s"].as_f64() {
        line.push_str(&format!(" lease {s:.0}s"));
    }
    if t["elsewhere"] == json!(true) {
        line.push_str(" (held by another process)");
    }
    line
}

/// The `wait` of a foreground `start`: Ctrl-C or SIGTERM (a Unix process's own signals), or Enter
/// where there are none.
pub fn ctrl_c_to_stop() -> Result<impl FnMut(Duration) -> bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(unix)]
    {
        let tx = tx.clone();
        sim_api::shutdown::watch(move |_| {
            let _ = tx.send(());
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = std::thread::Builder::new().name("simee-record-stdin".into()).spawn(move || {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                let _ = tx.send(());
            }
        });
    }
    Ok(move |d: Duration| match rx.recv_timeout(d) {
        Ok(()) => true,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            std::thread::sleep(d);
            false
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Records calls; `here` ones are told apart. `server_down` says no server answers.
    #[derive(Default)]
    struct Fake {
        calls: Vec<(bool, String, Value)>,
        server_down: bool,
        /// Detached transcode workers asked for.
        workers: usize,
    }

    impl Fake {
        fn answer(method: &str) -> Value {
            match method {
                "record_start" => json!({"id": "rec-1", "lease_token": "tok", "dir": "/r/pixel/rec-1", "state": "recording"}),
                "record_stop" => {
                    json!({"id": "rec-1", "state": "complete", "span": {"t1_ns": 2_500_000_000u64}, "video": {"bytes": 20480}, "markers": 1, "warnings": ["w"]})
                }
                "record_mark" => json!({"t_ns": 1_500_000_000u64}),
                "record_status" => {
                    json!({"id": "rec-1", "device": "pixel", "state": "recording", "t_ns": 3_000_000_000u64, "video": {"segments": 1, "dropped": 2}, "lease_expires_in_s": 90.2})
                }
                "recordings" => {
                    json!({"recordings": [{"id": "rec-1", "device": "pixel", "state": "complete", "keep": false, "span": {"t1_ns": 2_000_000_000u64}, "video": {"bytes": 4096}, "markers": 0}], "next_cursor": "rec-1"})
                }
                "recording" => json!({"id": "rec-1"}),
                "recording_events" => json!({"rows": [{"t": 1, "type": "tap"}, {"t": 2, "type": "swipe"}], "next_cursor": "2:0"}),
                "recording_attach" => {
                    json!({"id": "rec-1", "attached": {"name": "t.perfetto", "path": "attachments/t.perfetto", "kind": "perfetto", "t0_ns": 1_000_000_000u64, "t1_ns": 4_500_000_000u64}, "attachment_count": 1})
                }
                "record_track_append" => {
                    json!({"id": "rec-1", "track": "agent", "written": 2, "moved": 1, "redacted_fields": 0, "count": 5, "bytes": 90, "repeated": false})
                }
                "recording_track_import" => {
                    json!({"id": "rec-1", "track": "steps", "written": 3, "moved": 0, "skipped": 2, "ambiguous": 0, "jumped": 1, "redacted_fields": 0, "count": 3, "bytes": 90, "replaced": false, "unchanged": false})
                }
                "recording_export" => json!({"bytes": 321, "redacted": true, "warnings": [], "entries": 2}),
                "recording_frame" => {
                    json!({"t_ns": 1_900_000_000u64, "requested_t_ns": 1_950_000_000u64, "source": "segments", "display": "inner"})
                }
                "recording_files" => {
                    json!({"id": "rec-1", "state": "complete", "cursor": 9, "final": false,
                        "files": [{"path": "events.jsonl", "kind": "track", "bytes": 12, "version": 0, "promise": "sealed", "sha256": "ab"},
                            {"path": "manifest.json", "kind": "manifest", "bytes": 5, "version": 0, "promise": "provisional"}],
                        "superseded": [{"path": "audio/", "by": "video.webm"}], "unreadable": [], "skipped": []})
                }
                "recording_hold" => json!({"id": "rec-1", "hold": "hold-1", "label": null, "ttl_s": 60, "until_unix_ms": null}),
                "recording_release" => json!({"id": "rec-1", "hold": "hold-1", "released": true}),
                "recording_delete" => json!({"deleted": "rec-1"}),
                _ => Value::Null,
            }
        }
    }

    impl Api for Fake {
        fn call(&mut self, method: &str, params: Value) -> Result<Value> {
            self.calls.push((false, method.to_owned(), params));
            Ok(Fake::answer(method))
        }

        fn call_here(&mut self, method: &str, params: Value) -> Result<Value> {
            self.calls.push((true, method.to_owned(), params));
            Ok(Fake::answer(method))
        }

        fn call_server(&mut self, method: &str, params: Value) -> Result<Value> {
            self.calls.push((false, method.to_owned(), params));
            Ok(Fake::answer(method))
        }

        fn transcode_worker(&mut self, _: &str) -> Result<bool> {
            self.workers += 1;
            Ok(true)
        }

        fn server(&mut self) -> Result<()> {
            if self.server_down { anyhow::bail!("no server answered") } else { Ok(()) }
        }
    }

    fn start(device: &str, fps: Option<u32>, max_size: Option<u32>, no_keep: bool, detach: bool, lease: Option<u64>) -> RecordCmd {
        RecordCmd::Start(StartArgs {
            device: device.into(),
            fps,
            max_size,
            bitrate: None,
            quality: None,
            max_duration: None,
            detach,
            lease,
            no_keep,
            hold: None,
            display: None,
            audio: false,
            json: false,
        })
    }

    #[derive(clap::Parser)]
    struct Wrap {
        #[command(flatten)]
        args: StartArgs,
    }

    fn parsed_start(argv: &[&str]) -> RecordCmd {
        use clap::Parser;
        RecordCmd::Start(Wrap::try_parse_from(std::iter::once("start").chain(argv.iter().copied())).expect("parses").args)
    }

    #[test]
    fn a_quality_and_a_longest_time_reach_the_params() {
        let mut fake = Fake::default();
        run_cmd(parsed_start(&["pixel", "--detach", "--quality", "low", "--max-duration", "5"]), &mut fake, 0);
        let params = &fake.calls[0].2;
        assert_eq!((&params["video"], &params["max_duration_s"]), (&json!({"quality": "low"}), &json!(5)), "{params}");
    }

    #[test]
    fn the_audio_flag_reaches_the_params_and_leaving_it_out_omits_the_field() {
        let mut with = Fake::default();
        run_cmd(parsed_start(&["pixel", "--audio"]), &mut with, 0);
        assert_eq!(with.calls[0], (true, "record_start".into(), json!({"device": "pixel", "lease_s": 30, "audio": true})));
        let mut detached = Fake::default();
        run_cmd(parsed_start(&["pixel", "--audio", "--detach"]), &mut detached, 0);
        assert_eq!(detached.calls[0].2["audio"], json!(true));
        let mut without = Fake::default();
        run_cmd(parsed_start(&["pixel"]), &mut without, 0);
        assert!(without.calls[0].2.get("audio").is_none(), "{:?}", without.calls[0]);
    }

    #[derive(clap::Parser)]
    struct RecordingWrap {
        #[command(subcommand)]
        command: RecordingCmd,
    }

    fn recording_line(argv: &[&str], api: &mut Fake) -> String {
        use clap::Parser;
        let command = RecordingWrap::try_parse_from(std::iter::once("recording").chain(argv.iter().copied())).expect("parses").command;
        let mut out = Vec::new();
        recording(command, api, &mut out).expect("runs");
        String::from_utf8(out).expect("text")
    }

    #[test]
    fn show_asks_for_the_manifest_as_recorded_only_with_reveal() {
        let mut api = Fake::default();
        assert!(recording_line(&["show", "rec-1"], &mut api).contains("rec-1"));
        recording_line(&["show", "rec-1", "--reveal"], &mut api);
        let sent: Vec<&Value> = api.calls.iter().map(|(_, _, p)| p).collect();
        assert_eq!(sent, [&json!({"id": "rec-1"}), &json!({"id": "rec-1", "reveal": true})]);
    }

    /// #6298: the commands of a program that copies a recording.
    #[test]
    fn files_holds_and_a_forced_delete_reach_their_methods() {
        let mut api = Fake::default();
        let listed = recording_line(&["files", "rec-1", "--since", "4", "--wait-ms", "500"], &mut api);
        assert_eq!(
            listed,
            "sealed  events.jsonl  12 bytes  sha256:ab\nprovisional  manifest.json  5 bytes\ngone  audio/ (now in video.webm)\nnot final yet, go on with: --since 9\n"
        );
        assert_eq!(
            recording_line(&["hold", "rec-1", "--ttl", "60", "--label", "player"], &mut api),
            "hold-1 holds rec-1 for 60 s after the recording ends\n"
        );
        recording_line(&["hold", "rec-1", "--renew", "hold-1"], &mut api);
        assert_eq!(recording_line(&["release", "rec-1", "hold-1"], &mut api), "hold-1 released\n");
        recording_line(&["rm", "rec-1", "--force"], &mut api);
        let sent: Vec<(&str, &Value)> = api.calls.iter().map(|(_, m, p)| (m.as_str(), p)).collect();
        assert_eq!(
            sent,
            [
                ("recording_files", &json!({"id": "rec-1", "since": 4, "wait_ms": 500})),
                ("recording_hold", &json!({"id": "rec-1", "ttl_s": 60, "label": "player"})),
                ("recording_hold", &json!({"id": "rec-1", "hold": "hold-1"})),
                ("recording_release", &json!({"id": "rec-1", "hold": "hold-1"})),
                ("recording_delete", &json!({"id": "rec-1", "force": true})),
            ]
        );
        let mut api = Fake::default();
        run_cmd(parsed_start(&["pixel", "--hold", "600"]), &mut api, 0);
        assert_eq!(api.calls[0].2["hold_s"], json!(600));
    }

    fn run_cmd(command: RecordCmd, api: &mut Fake, stops_after: usize) -> String {
        let mut out = Vec::new();
        let mut waits = 0;
        run(
            command,
            api,
            &mut |_| {
                waits += 1;
                waits > stops_after
            },
            &mut out,
        )
        .expect("runs");
        String::from_utf8(out).expect("text")
    }

    #[test]
    fn the_foreground_start_records_with_a_short_lease_and_stops_when_told() {
        let mut api = Fake::default();
        let out = run_cmd(start("pixel", Some(24), Some(640), true, false, None), &mut api, 3);
        assert_eq!(
            api.calls[0],
            (true, "record_start".into(), json!({"device": "pixel", "video": {"fps": 24, "max_size": 640}, "keep": false, "lease_s": 30}))
        );
        assert_eq!(api.calls[1], (true, "record_stop".into(), json!({"id": "rec-1"})));
        assert_eq!(api.calls.len(), 2);
        assert_eq!(api.workers, 1, "it hands the transcode to a detached worker on its way out");
        assert!(out.starts_with("recording rec-1 to /r/pixel/rec-1 (Ctrl-C stops it)\n"), "{out}");
        assert!(out.contains("rec-1 complete: 2.5 s, 20 KiB of video, 1 marker(s)\nwarning: w\n"), "{out}");
    }

    #[test]
    fn the_foreground_start_renews_its_lease_with_its_token_while_it_waits() {
        let mut api = Fake::default();
        // 90 polls of 250 ms: 22.5 s, two renewals.
        run_cmd(start("pixel", None, None, false, false, None), &mut api, 90);
        let renewals: Vec<_> = api.calls.iter().filter(|(_, m, _)| m == "record_status").collect();
        assert_eq!(renewals.len(), 2, "{:?}", api.calls);
        assert_eq!(renewals[0], &(true, "record_status".into(), json!({"id": "rec-1", "lease_token": "tok"})));
        assert_eq!(api.calls.last().unwrap().1, "record_stop");
    }

    #[test]
    fn a_detached_start_goes_to_the_server_with_its_lease_and_prints_the_token_to_renew_with() {
        let mut api = Fake::default();
        let out = run_cmd(start("pixel", None, None, false, true, Some(60)), &mut api, 0);
        assert_eq!(api.calls, [(false, "record_start".into(), json!({"device": "pixel", "lease_s": 60}))]);
        assert!(out.contains("id: rec-1\nlease_token: tok\n"), "{out}");
        assert_eq!(api.workers, 0, "a detached take is the server's: it starts its own worker");
        let mut down = Fake { server_down: true, ..Fake::default() };
        let err =
            run(start("pixel", None, None, false, true, None), &mut down, &mut |_| true, &mut Vec::new()).expect_err("needs a server");
        assert!(err.to_string().contains("needs a running server"), "{err:#}");
        assert!(down.calls.is_empty());
    }

    #[test]
    fn stop_mark_and_status_name_their_recording_or_device() {
        let mut api = Fake::default();
        let out = run_cmd(
            RecordCmd::Mark(MarkArgs { label: "tap".into(), id: Some("rec-1".into()), id_flag: None, device: None, json: false }),
            &mut api,
            0,
        );
        assert_eq!(out, "marked at 1.500 s\n");
        run_cmd(
            RecordCmd::Mark(MarkArgs { label: "tap".into(), id: None, id_flag: None, device: Some("pixel".into()), json: false }),
            &mut api,
            0,
        );
        let out = run_cmd(
            RecordCmd::Status(StatusArgs { id: Some("rec-1".into()), device: None, lease_token: Some("tok".into()), json: false }),
            &mut api,
            0,
        );
        assert_eq!(out, "rec-1 pixel recording t=3.0s 1 segment(s) 2 unit(s) dropped lease 90s\n");
        run_cmd(RecordCmd::Status(StatusArgs { id: None, device: Some("pixel".into()), lease_token: None, json: false }), &mut api, 0);
        run_cmd(RecordCmd::Stop { id: "rec-1".into(), json: true }, &mut api, 0);
        let sent: Vec<(&str, &Value)> = api.calls.iter().map(|(_, m, p)| (m.as_str(), p)).collect();
        assert_eq!(sent[0], ("record_mark", &json!({"label": "tap", "id": "rec-1"})));
        assert_eq!(sent[1], ("record_mark", &json!({"label": "tap", "device": "pixel"})));
        assert_eq!(sent[2], ("record_status", &json!({"id": "rec-1", "lease_token": "tok"})));
        assert_eq!(sent[3], ("record_status", &json!({"device": "pixel"})));
        assert_eq!(sent[4], ("record_stop", &json!({"id": "rec-1"})));
        assert!(api.calls.iter().all(|(here, ..)| !here), "only the foreground start runs here");
    }

    #[test]
    fn recordings_print_a_line_each_and_the_next_cursor() {
        let mut api = Fake::default();
        let mut out = Vec::new();
        list(&mut api, ListArgs { device: Some("pixel".into()), limit: Some(1), cursor: None, json: false }, &mut out).unwrap();
        assert_eq!(api.calls[0].2, json!({"device": "pixel", "limit": 1}));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "rec-1  pixel  complete  2.0 s  4 KiB  0 marker(s)  (unpinned)\nmore: --cursor rec-1\n"
        );
        let mut out = Vec::new();
        recording(RecordingCmd::Keep { id: "rec-1".into(), unpin: true }, &mut api, &mut out).unwrap();
        recording(RecordingCmd::Rm { id: "rec-1".into(), force: false }, &mut api, &mut out).unwrap();
        assert_eq!(api.calls[1].2, json!({"id": "rec-1", "keep": false}));
        assert_eq!(String::from_utf8(out).unwrap(), "rec-1 is unpinned\ndeleted rec-1\n");
    }

    #[test]
    fn events_print_a_row_a_line_with_the_cursor_to_go_on_and_frames_go_to_an_absolute_path() {
        let mut api = Fake::default();
        let mut out = Vec::new();
        let args = EventsArgs {
            id: "rec-1".into(),
            track: "events".into(),
            source: None,
            from_ns: Some(5),
            to_ns: None,
            query: Some("tap".into()),
            limit: Some(2),
            cursor: None,
            reverse: true,
            reveal: false,
            json: false,
        };
        recording(RecordingCmd::Events(args), &mut api, &mut out).unwrap();
        assert_eq!(api.calls[0].2, json!({"id": "rec-1", "track": "events", "from_ns": 5, "q": "tap", "limit": 2, "reverse": true}));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"t\":1,\"type\":\"tap\"}\n{\"t\":2,\"type\":\"swipe\"}\nmore: --cursor 2:0 --reverse\n"
        );
        let mut out = Vec::new();
        let png = std::env::temp_dir().join("f.png");
        let args = FrameArgs {
            id: "rec-1".into(),
            t_ns: 1_950_000_000,
            out: Some(png.clone()),
            display: Some("inner".into()),
            max_size: Some(400),
            json: false,
        };
        recording(RecordingCmd::Frame(args), &mut api, &mut out).unwrap();
        assert_eq!(
            api.calls[1].2,
            json!({"id": "rec-1", "t_ns": 1_950_000_000u64, "path": png.to_string_lossy(), "max_size": 400, "display": "inner"})
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{} (the frame at 1900000000 ns of 1950000000 ns asked, from segments, the inner screen)\n", png.display())
        );
    }

    #[test]
    fn export_writes_to_an_absolute_path_and_says_whether_it_is_redacted() {
        let mut api = Fake::default();
        let mut out = Vec::new();
        let file = std::env::temp_dir().join("x.har");
        let args = ExportArgs {
            id: "rec-1".into(),
            format: "har".into(),
            out: file.clone(),
            from_ns: Some(5),
            to_ns: None,
            reveal: false,
            touches: false,
            touch_size: None,
            touch_color: None,
            touch_fade_ms: None,
            json: false,
        };
        recording(RecordingCmd::Export(args), &mut api, &mut out).unwrap();
        assert_eq!(api.calls[0].2, json!({"id": "rec-1", "format": "har", "path": file.to_string_lossy(), "range": {"from_ns": 5}}));
        assert_eq!(String::from_utf8(out).unwrap(), format!("{} (321 bytes, redacted)\n", file.display()));
    }

    #[test]
    fn export_asks_for_touches_as_a_switch_or_with_their_look() {
        #[derive(clap::Parser)]
        struct Wrap {
            #[command(flatten)]
            args: ExportArgs,
        }
        let sent = |flags: &[&str]| {
            let argv = [&["x", "rec-1", "--format", "mp4", "-o", "/o.mp4"], flags].concat();
            let args = <Wrap as clap::Parser>::try_parse_from(argv).map_err(|e| e.to_string())?.args;
            let mut api = Fake::default();
            recording(RecordingCmd::Export(args), &mut api, &mut Vec::new()).unwrap();
            Ok::<Value, String>(api.calls[0].2["touches"].clone())
        };
        assert_eq!(sent(&[]), Ok(Value::Null));
        assert_eq!(sent(&["--touches"]), Ok(json!(true)));
        let look = ["--touches", "--touch-size", "0.1", "--touch-color", "#ff0000", "--touch-fade-ms", "300"];
        assert_eq!(sent(&look), Ok(json!({"size": 0.1, "color": "#ff0000", "fade_ms": 300})));
        assert!(sent(&["--touch-size", "0.1"]).is_err(), "a look of nothing");
    }

    #[test]
    fn attach_sends_an_absolute_path_or_a_record_and_names_where_it_landed() {
        let mut api = Fake::default();
        let mut out = Vec::new();
        let file = std::env::temp_dir().join("t.perfetto");
        let args = AttachArgs {
            id: "rec-1".into(),
            record: None,
            path: Some(file.clone()),
            kind: Some("perfetto".into()),
            t0_ns: Some(1),
            t1_ns: None,
            name: Some("t.perfetto".into()),
            json: false,
        };
        recording(RecordingCmd::Attach(args), &mut api, &mut out).unwrap();
        assert_eq!(
            api.calls[0].2,
            json!({"id": "rec-1", "path": file.to_string_lossy(), "kind": "perfetto", "t0_ns": 1, "name": "t.perfetto"})
        );
        assert_eq!(String::from_utf8(out).unwrap(), "t.perfetto attached to rec-1 as attachments/t.perfetto (perfetto, 1.000-4.500 s)\n");
        let args = AttachArgs {
            id: "rec-1".into(),
            record: Some("trace-1-a".into()),
            path: None,
            kind: None,
            t0_ns: None,
            t1_ns: None,
            name: None,
            json: true,
        };
        recording(RecordingCmd::Attach(args), &mut api, &mut Vec::new()).unwrap();
        assert_eq!(api.calls[1].2, json!({"id": "rec-1", "record_id": "trace-1-a"}));
    }

    fn names(track: &str) -> TrackNames {
        TrackNames { track: track.into(), label: Some("Agent".into()), color: None }
    }

    #[test]
    fn track_sends_the_rows_of_its_flag_or_of_its_input() {
        let two = json!([{"kind": "point", "title": "a"}, {"kind": "point", "title": "b"}]);
        let args =
            |rows: Option<String>| TrackArgs { id: "rec-1".into(), names: names("agent"), rows, batch: Some("7".into()), json: false };
        let mut api = Fake::default();
        let mut out = Vec::new();
        add_rows(args(Some(two.to_string())), &mut api, &mut std::io::empty(), &mut out).unwrap();
        add_rows(args(None), &mut api, &mut format!("{}\n{}\n", two[0], two[1]).as_bytes(), &mut Vec::new()).unwrap();
        for (_, method, sent) in &api.calls {
            assert_eq!(method, "record_track_append");
            assert_eq!(sent, &json!({"id": "rec-1", "track": "agent", "label": "Agent", "batch": "7", "rows": two}));
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "2 row(s) written to agent of rec-1 (5 in all)\n1 moved to where the track or the recording was\n"
        );
        // Whole rows up to the limit are cut there without a trace: the input is refused.
        let row = format!("{}\n", two[0]);
        let fits = MAX_INPUT as usize / row.len();
        let long = row.repeat(fits) + &" ".repeat(MAX_INPUT as usize - fits * row.len()) + &row;
        let e = add_rows(args(None), &mut api, &mut long.as_bytes(), &mut Vec::new()).unwrap_err().to_string();
        assert!(e.contains("over 2 MiB") && api.calls.len() == 2, "{e}");
        add_rows(args(None), &mut Fake::default(), &mut &long.as_bytes()[..MAX_INPUT as usize], &mut Vec::new()).unwrap();
        // Of two `secret` lists one would be lost: nothing is sent, and the value isn't shown.
        let twice = r#"[{"kind":"point","title":"hunter2","secret":["/title"],"secret":[]}]"#.to_owned();
        let e = add_rows(args(Some(twice)), &mut api, &mut std::io::empty(), &mut Vec::new()).unwrap_err().to_string();
        assert!(e.contains("twice") && !e.contains("hunter2") && api.calls.len() == 2, "{e}");
    }

    #[test]
    fn import_track_sends_an_absolute_path_and_says_what_was_left_out_or_placed_elsewhere() {
        let mut api = Fake::default();
        let mut out = Vec::new();
        let path = std::env::temp_dir().join("steps.jsonl");
        let args = ImportTrackArgs {
            id: "rec-1".into(),
            path: path.clone(),
            names: names("steps"),
            clock: Some("unix_ms".into()),
            replace: true,
            json: false,
        };
        recording(RecordingCmd::ImportTrack(args), &mut api, &mut out).unwrap();
        let sent =
            json!({"id": "rec-1", "track": "steps", "label": "Agent", "path": path.to_string_lossy(), "clock": "unix_ms", "replace": true});
        assert_eq!((api.calls[0].1.as_str(), &api.calls[0].2), ("recording_track_import", &sent));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "3 row(s) written to steps of rec-1 (3 in all)\n2 left out: after the recording's end\n\
             1 at a time the clock jumped over: placed at the recording's next clock reading\n"
        );
    }
}
