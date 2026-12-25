//! The MCP App device view plays a device's stream with WebCodecs and no media server (#1175): a
//! synthetic device through the host's encoder, served by `simee-mcp`'s `/stream.avcc` under the
//! ticket `device_view` gave, decoded by the view's own page in headless Chromium. See the crate's
//! docs for what the tests need.
#![cfg(unix)]

use std::time::{Duration, Instant};

use serde_json::json;
use sim_android::synthetic_display::{BLUE, ORANGE};
use simee_whep_tests::mcp_view::ViewRig;
use simee_whep_tests::timeline::color_distance;

/// The synthetic device's screen: a phone's shape, small enough for a software encoder on CI.
const SIZE: (u32, u32) = (360, 640);

/// Where results go without `SIMEE_WHEP_ARTIFACTS`.
const ARTIFACTS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/mcp-view");

/// From opening the tab to a decoded frame on the canvas. A local run takes a fraction of a
/// second; a loaded CI runner starts Chromium's decoder slower, and this bounds a broken stream,
/// not a slow one (the page's own timing goes in the artifacts).
const FIRST_FRAME: Duration = Duration::from_secs(15);

/// From a change on the device to the page showing it: a bound for a broken stream, not the
/// latency itself (which goes in the artifacts).
const CHANGE: Duration = Duration::from_secs(5);

/// The sampled mean is the device's color, give or take what H.264 and the color conversion do.
const TOLERANCE: f64 = 60.0;

#[test]
fn the_view_decodes_the_device_with_webcodecs_and_shows_a_change() {
    let Some(rig) = ViewRig::start(ARTIFACTS, "playback", SIZE, 30) else { return };
    let url = rig.view_url();
    let view = rig.open(&url, "dark");

    // A still screen: the first frame is the IDR the server asked for when the view connected.
    let first = view
        .wait_until(FIRST_FRAME, "frame from the stream", |l| l.mode() == "stream" && color_distance(l.mean(), BLUE) < TOLERANCE)
        .unwrap_or_else(|e| panic!("{e}"));
    let opened_to_first = view.opened.elapsed();
    assert!(first.codec().starts_with("avc1."), "{:?}", first.raw);
    assert_eq!(first.size(), (u64::from(SIZE.0), u64::from(SIZE.1)), "the canvas is the stream's size");
    assert!(first.error().is_empty(), "{:?}", first.raw);
    assert!(first.status().0.starts_with("live"), "{:?}", first.raw);
    rig.artifacts.save_bytes("view-stream-dark.png", &view.screenshot());

    // A change on the device reaches the page.
    rig.display.set_color(ORANGE);
    let changed_at = Instant::now();
    let changed = view
        .wait_until(CHANGE, "the device's new color", |l| color_distance(l.mean(), ORANGE) < TOLERANCE)
        .unwrap_or_else(|e| panic!("{e}"));
    let change = changed_at.elapsed();
    assert!(changed.frames() > first.frames(), "{:?}", changed.raw);
    assert_eq!(changed.mode(), "stream");

    // Frames keep coming while the device animates, and the page never fell back to screenshots.
    rig.display.set_animating(true);
    let before = changed.frames();
    let later = view.wait_until(Duration::from_secs(10), "30 more frames", |l| l.frames() >= before + 30).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(later.screenshots(), first.screenshots(), "no screenshots while streaming: {:?}", later.raw);

    rig.artifacts.save_json(
        "latency.json",
        &json!({
            "chrome": rig.chrome.version(),
            "size": [SIZE.0, SIZE.1],
            "page_first_frame_ms": first.first_frame_ms(),
            "tab_open_to_first_frame_ms": opened_to_first.as_secs_f64() * 1e3,
            "device_change_to_page_ms": change.as_secs_f64() * 1e3,
            "note": "headless Chromium and a software encoder on this host; not a published benchmark",
        }),
    );
    eprintln!(
        "first frame {:?} ms after the page's fetch ({:.0} ms after opening the tab); a change reached the page in {:.0} ms",
        first.first_frame_ms(),
        opened_to_first.as_secs_f64() * 1e3,
        change.as_secs_f64() * 1e3
    );
    view.close();
}

#[test]
fn a_refused_stream_falls_back_to_polling_screenshots() {
    let Some(rig) = ViewRig::start(ARTIFACTS, "fallback", SIZE, 30) else { return };
    let url = rig.view_url();
    // A ticket the server never gave.
    let (base, ticket) = url.split_once("t=").expect("a ticket");
    let forged = format!("{base}t={}", "0".repeat(ticket.len()));
    let view = rig.open(&forged, "light");
    let look = view
        .wait_until(Duration::from_secs(15), "fallback to screenshots", |l| {
            l.mode() == "poll" && l.screenshots() >= 2 && !l.error().is_empty()
        })
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(look.error().contains("403"), "{:?}", look.raw);
    // The user sees that the picture is screenshots, and why on hover.
    let (status, why) = look.status();
    assert!(status.ends_with("· screenshots") && why.contains("403"), "{:?}", look.raw);
    assert_eq!(look.frames(), 0);
    rig.artifacts.save_bytes("view-fallback-light.png", &view.screenshot());
    view.close();
}
