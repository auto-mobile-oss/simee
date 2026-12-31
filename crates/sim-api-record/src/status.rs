//! What `record_status`, `recordings` and `recording` say of a take or a manifest.

use std::time::Instant;

use serde_json::{Value, json};
use sim_core::redact;
use sim_recording::recording::Manifest;

use super::take::Take;

/// A running take: where it is (`dir`, whole), what it has written and how long its lease has left. Never
/// carries the token.
pub(super) fn live(take: &Take, now: Instant) -> Value {
    let p = take.progress();
    let mut v = json!({
        "id": take.id,
        "device": take.device,
        "name": take.name,
        "dir": take.dir,
        "state": if p.ended { "finalizing" } else { "recording" },
        "t_ns": take.now_ns(),
        "keep": take.keep,
        "shared_encoder": take.shared_encoder,
        "video": {
            "state": "segments",
            "width": p.width,
            "height": p.height,
            "fps_max": take.fps,
            "max_size": take.max_size,
            "units": p.units,
            "keyframes": p.keyframes,
            "heartbeats": p.heartbeats,
            "dropped": p.dropped,
            "segments": p.segments,
            "bytes": p.bytes,
        },
        "span": {"t0_ns": 0, "t1_ns": p.end_ns},
        "markers": p.markers,
        "lease_s": take.lease.map(|l| l.as_secs()),
        "warnings": p.warnings,
    });
    if let Some(until) = take.lease_until() {
        v["lease_expires_in_s"] = json!((until.saturating_duration_since(now).as_secs_f64() * 10.0).round() / 10.0);
    }
    if let Some(e) = &p.error {
        v["error"] = json!(e);
    }
    without_home(v)
}

/// A recording that isn't a take of this process, from its manifest: finished, or (with
/// `elsewhere`) still being written by another process.
pub(crate) fn of_manifest(m: &Manifest, elsewhere: bool) -> Value {
    let video = m.video.as_ref();
    let mut v = json!({
        "id": m.id,
        "device": m.device.id,
        "name": m.device.name,
        "state": m.state,
        "t_ns": m.span.t1_ns,
        "keep": m.keep,
        "shared_encoder": video.is_some_and(|v| v.shared_encoder),
        "video": video.map(|v| json!({
            "state": v.state, "width": v.width, "height": v.height, "fps_max": v.fps_max, "bytes": v.bytes,
        })),
        "span": m.span,
        "markers": m.markers,
        "warnings": m.warnings,
    });
    if let Some(p) = crate::transcode::progress_of(&m.id) {
        v["video"]["progress"] = json!((p * 1000.0).round() / 1000.0);
    }
    if elsewhere {
        v["elsewhere"] = json!(true);
    }
    without_home(v)
}

/// One line of `recordings`.
pub(super) fn summary(m: &Manifest) -> Value {
    let mut v = json!({
        "id": m.id,
        "device": m.device.id,
        "name": m.device.name,
        "platform": m.device.platform,
        "state": m.state,
        "origin": m.origin,
        "keep": m.keep,
        "label": m.label,
        "started_unix_ms": m.clock.origin_unix_ns / 1_000_000,
        "span": m.span,
        "video": m.video.as_ref().map(|v| json!({"state": v.state, "codec": v.codec, "width": v.width, "height": v.height, "bytes": v.bytes})),
        "markers": m.markers,
        "warnings": m.warnings,
    });
    // How far the transcode is, for a listing's progress bar (the process doing it knows).
    if let Some(p) = crate::transcode::progress_of(&m.id) {
        v["video"]["progress"] = json!((p * 1000.0).round() / 1000.0);
    }
    without_home(v)
}

/// A manifest's or a take's fields as `recording` has them: warnings and an error name files, and a label or a device's
/// name may be a path. A running take's `dir` stays: it is where to find the files.
pub(super) fn without_home(mut v: Value) -> Value {
    let dir = v.get("dir").cloned();
    redact::mask_home_in(&mut v, redact::Home::host());
    if let Some(dir) = dir {
        v["dir"] = dir;
    }
    v
}
