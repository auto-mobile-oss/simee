//! Chromium plays simee's WHEP stream (#268). A synthetic device is published over WHIP to a real
//! MediaMTX, a headless Chromium plays it over WHEP, and the page reports what it decoded.
//! Each test starts its own MediaMTX and Chromium; see the crate's docs for what they need.
#![cfg(unix)]

use std::time::{Duration, Instant, SystemTime};

use serde_json::json;
use simee_whep_tests::Rig;
use simee_whep_tests::display::{BLUE, ORANGE};
use simee_whep_tests::publish::Options;
use simee_whep_tests::timeline::{self, Timeline, colour_distance, epoch_ms};
use simee_whep_tests::viewer::{Snapshot, Viewer};

/// The synthetic device's screen: a phone's shape, small enough to encode in software on a CI
/// runner without its cost showing in the timings.
const SIZE: (u32, u32) = (360, 640);

/// Where results go without `SIMEE_WHEP_ARTIFACTS`.
const ARTIFACTS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/whep");

/// From the viewer's request to its first decoded frame. A local run takes well under a second;
/// MediaMTX waits for the first IDR and the 2 s keyframe interval is the longest it can be late.
const FIRST_FRAME: Duration = Duration::from_secs(10);

/// How long the picture must stand still to be reported frozen. It is measured against a stall the
/// test makes (nothing is sent), so a loaded runner only makes it later, never wrong.
const FREEZE: Duration = Duration::from_millis(1500);

/// The longest a healthy stream may stand still. Well over [`FREEZE`] and MediaMTX's 2 s keyframe
/// cadence: a busy runner can pause a browser, an encoder or a sampling loop for a second or two,
/// and that is not a freeze. A stream that really stops is caught by the stall test.
const HEALTHY: Duration = Duration::from_secs(5);

fn start(test: &str) -> Option<Rig> {
    Rig::start(ARTIFACTS, test)
}

fn num(snapshot: &Snapshot, key: &str) -> f64 {
    snapshot.inbound(key).unwrap_or_else(|| panic!("no {key} in inbound-rtp: {}", snapshot.raw))
}

#[test]
fn the_first_frame_decodes_at_the_streams_size_and_frames_keep_advancing() {
    let Some(rig) = start("playback") else { return };
    let stream = rig.publish("playback", SIZE, Options::default());
    stream.display.set_animating(true);
    let mut viewer = Viewer::open(&rig.chrome, &stream.whep_url).expect("a viewer");

    let first = viewer.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    assert_eq!(first.video_size(), (u64::from(SIZE.0), u64::from(SIZE.1)), "the decoded picture is the stream's size");

    // Two seconds of a 30 fps device: the frame counter keeps rising, and nothing freezes.
    let begin = first.total_frames();
    let started = epoch_ms(SystemTime::now());
    let later = viewer
        .wait_until(Duration::from_secs(20), "30 more frames", |s| s.total_frames() >= begin + 30)
        .unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    assert!(
        viewer.frozen_for_ms(started) < HEALTHY.as_secs_f64() * 1e3,
        "frozen for {} ms while the device animated",
        viewer.frozen_for_ms(started)
    );
    assert_eq!(later.corrupted_frames(), 0, "{}", later.raw);

    // The report's own view of the same stream.
    assert_eq!((num(&later, "frameWidth"), num(&later, "frameHeight")), (f64::from(SIZE.0), f64::from(SIZE.1)));
    assert!(num(&later, "framesDecoded") >= 30.0, "{}", later.raw);
    assert!(num(&later, "keyFramesDecoded") >= 1.0, "a stream is decoded from a keyframe: {}", later.raw);
    assert!(num(&later, "bytesReceived") > 0.0 && num(&later, "packetsReceived") > 0.0);
    assert!(num(&later, "packetsLost") * 50.0 <= num(&later, "packetsReceived"), "loopback lost over 2% of its packets: {}", later.raw);

    rig.artifacts.save_json("inbound-rtp.json", &viewer.inbound_series());
    viewer.close();
    let marks = stream.publishing.stop().expect("a clean stop");
    assert!(marks.keyframes >= 1 && marks.sent > 30, "{marks:?}");
}

/// The sample's mean is `colour`, give or take what H.264 and the colour conversion do to it.
const TOLERANCE: f64 = 60.0;

/// Waits until the page's picture is `colour`; how long that took from `since` (epoch ms).
fn wait_for_colour(viewer: &mut Viewer, colour: [u8; 3], since: f64, timeout: Duration) -> Result<f64, String> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(sample) = viewer.sample()?
            && colour_distance(sample.mean, colour) <= TOLERANCE
        {
            return Ok(sample.at - since);
        }
        if Instant::now() > end {
            let last = viewer.sample()?.map(|s| s.mean);
            return Err(format!("the picture never became {colour:?} within {timeout:?}; its mean colour is {last:?}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_change_on_the_device_reaches_the_pixels_the_browser_shows() {
    let Some(rig) = start("pixels") else { return };
    // A still screen: the only pictures are the first one and the heartbeat's.
    let stream = rig.publish("pixels", SIZE, Options::default());
    let mut viewer = Viewer::open(&rig.chrome, &stream.whep_url).expect("a viewer");
    viewer.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    let before = wait_for_colour(&mut viewer, BLUE, epoch_ms(SystemTime::now()), Duration::from_secs(5)).expect("the screen as it was");
    let sample = viewer.sample().expect("sample").expect("a picture");
    assert!(colour_distance(sample.mean, ORANGE) > 200.0, "blue and orange are far apart: {:?}", sample.mean);

    // The device changes what it shows (dark mode, an app opening): the next picture differs
    // everywhere, and the browser must show it.
    let changed = epoch_ms(SystemTime::now());
    stream.display.set_color(ORANGE);
    let after = wait_for_colour(&mut viewer, ORANGE, changed, Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    eprintln!("blue until {before:.0} ms in, orange {after:.0} ms after the device changed");
    // And back: the change is not a one-off.
    let back = epoch_ms(SystemTime::now());
    stream.display.set_color(BLUE);
    wait_for_colour(&mut viewer, BLUE, back, Duration::from_secs(5)).expect("blue again");

    rig.artifacts
        .save_json("pixel-change.json", &json!({ "device_change_to_orange_visible_ms": after, "inbound_rtp": viewer.inbound_series() }));
    viewer.close();
    stream.publishing.stop().expect("a clean stop");
}

#[test]
fn a_late_joiner_on_a_still_screen_decodes_a_keyframe() {
    let Some(rig) = start("late-join") else { return };
    let stream = rig.publish("late", SIZE, Options::default());
    let mut early = Viewer::open(&rig.chrome, &stream.whep_url).expect("the first viewer");
    early.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));

    // Let the screen settle: from here on the stream is the heartbeat re-encoding it, with no IDR
    // but on request (the encoder's interval counts frames, and a still screen has two a second).
    std::thread::sleep(Duration::from_secs(3));
    let settled = stream.publishing.marks();
    assert!(settled.heartbeats >= 2, "the screen should be still, kept alive by heartbeats: {settled:?}");

    let mut late = Viewer::open(&rig.chrome, &stream.whep_url).expect("the late viewer");
    let first = late.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    let joined = first.mark("whep_requested").expect("whep_requested");
    let decoded = first.mark("first_decoded_frame").expect("first_decoded_frame");
    assert_eq!(first.video_size(), (u64::from(SIZE.0), u64::from(SIZE.1)));
    let settled_later = late.snapshot().expect("snapshot");
    assert!(num(&settled_later, "keyFramesDecoded") >= 1.0, "a viewer starts on a keyframe: {}", settled_later.raw);
    // The picture it decoded began with an IDR that was encoded after it asked to join: the
    // stream made a new one for it (MediaMTX asks the publisher for one every 2 s, and an encoder
    // may add its own), rather than the viewer waiting on a keyframe that went by before it came.
    let marks = stream.publishing.marks();
    let idr =
        marks.keyframe_times.iter().copied().find(|&t| t >= joined).unwrap_or_else(|| panic!("no IDR after the viewer joined: {marks:?}"));
    assert!(idr <= decoded, "the first frame ({decoded}) came before any IDR after the join ({idr})");
    eprintln!("late viewer: joined, IDR {:.0} ms later, decoded {:.0} ms after that", idr - joined, decoded - idr);
    let sample = late.sample().expect("sample").expect("a picture");
    assert!(colour_distance(sample.mean, BLUE) <= TOLERANCE, "the late viewer sees the screen: {:?}", sample.mean);

    rig.artifacts.save_json("late-joiner-inbound-rtp.json", &late.inbound_series());
    rig.artifacts.save_json("early-joiner-inbound-rtp.json", &early.inbound_series());
    late.close();
    early.close();
    stream.publishing.stop().expect("a clean stop");
}

/// Runs of the stage timeline; `SIMEE_WHEP_RUNS` changes it.
fn runs() -> usize {
    std::env::var("SIMEE_WHEP_RUNS").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(5)
}

#[test]
fn the_stages_from_start_to_first_decoded_frame_are_in_order_and_inside_the_budget() {
    let Some(rig) = start("stages") else { return };
    let mut timelines = Vec::new();
    for run in 0..runs() {
        let name = format!("stages-{run}");
        let stream = rig.publish(&name, SIZE, Options::default());
        let mut viewer = Viewer::open(&rig.chrome, &stream.whep_url).expect("a viewer");
        let first = viewer.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("run {run}: {e}\n{:?}", stream.publishing.marks()));
        let marks = stream.publishing.marks();
        let timeline = Timeline::from_epoch_ms([
            marks.requested,
            marks.first_encoded_frame,
            marks.whip_connected,
            first.mark("whep_connected"),
            first.mark("first_decoded_frame"),
        ])
        .unwrap_or_else(|e| panic!("run {run}: {e}"));
        eprintln!("run {run}: {:?} ms", timeline.ms.map(|m| m.round()));
        let t0 = marks.requested.unwrap_or(0.0);
        eprintln!(
            "  keyframe requests at {:?}, IDRs at {:?}",
            marks.request_times.iter().map(|t| (t - t0).round()).collect::<Vec<_>>(),
            marks.keyframe_times.iter().map(|t| (t - t0).round()).collect::<Vec<_>>()
        );
        timelines.push(timeline);
        viewer.close();
        stream.publishing.stop().expect("a clean stop");
    }
    let (table, summary) = timeline::summarize(&timelines);
    eprintln!("{table}");
    rig.artifacts.save("stages.txt", &table);
    rig.artifacts.save_json("stages.json", &summary);
    let totals: Vec<f64> = timelines.iter().map(Timeline::total).collect();
    let p95 = timeline::percentile(&totals, 95.0);
    assert!(p95 <= FIRST_FRAME.as_secs_f64() * 1e3, "p95 from the start request to the first decoded frame is {p95:.0} ms:\n{table}");
}

#[test]
fn a_stalled_stream_is_seen_as_frozen_while_the_device_animates_and_a_reconnect_recovers() {
    let Some(rig) = start("freeze") else { return };
    let stream = rig.publish("freeze", SIZE, Options::default());
    stream.display.set_animating(true);
    let mut viewer = Viewer::open(&rig.chrome, &stream.whep_url).expect("a viewer");
    let first = viewer.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    viewer
        .wait_until(Duration::from_secs(10), "10 more frames", |s| s.total_frames() >= first.total_frames() + 10)
        .expect("frames advance while the stream is healthy");

    // The network stops carrying the stream; the device keeps animating.
    let stalled_at = epoch_ms(SystemTime::now());
    let device_frames = stream.display.frames_sent();
    stream.publishing.set_stalled(true);
    let frozen =
        viewer.wait_frozen(stalled_at, FREEZE, Duration::from_secs(15)).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    // A floor, not the rate: a shared macOS runner sent only 35 to 44 frames in all, before and during
    // the stall, and the test needs only that the device kept drawing while the viewer saw nothing.
    assert!(
        stream.display.frames_sent() > device_frames + 3,
        "the device animated all along: {} frames sent, {device_frames} when the stall began",
        stream.display.frames_sent()
    );
    assert!(stream.publishing.marks().stalled > 0, "{:?}", stream.publishing.marks());
    eprintln!("frozen for {frozen:.0} ms, {:.0} ms after the stall began", epoch_ms(SystemTime::now()) - stalled_at);

    // The network is back, and the player does what players do on a freeze: starts over.
    stream.publishing.set_stalled(false);
    let reconnected_at = epoch_ms(SystemTime::now());
    viewer.reconnect().expect("a new WHEP session");
    let again = viewer.wait_first_frame(FIRST_FRAME).unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    let recovered = again.mark("first_decoded_frame").expect("first_decoded_frame") - reconnected_at;
    eprintln!("first frame of the new session {recovered:.0} ms after the reconnect");
    assert_eq!(again.video_size(), (u64::from(SIZE.0), u64::from(SIZE.1)));
    let moving_from = epoch_ms(SystemTime::now());
    viewer
        .wait_until(Duration::from_secs(20), "20 more frames", |s| s.total_frames() >= again.total_frames() + 20)
        .unwrap_or_else(|e| panic!("{e}\n{:?}", stream.publishing.marks()));
    assert!(viewer.frozen_for_ms(moving_from) < HEALTHY.as_secs_f64() * 1e3, "frozen again after the reconnect");

    rig.artifacts.save_json(
        "freeze.json",
        &json!({ "frozen_ms": frozen, "reconnect_to_first_frame_ms": recovered, "inbound_rtp": viewer.inbound_series() }),
    );
    viewer.close();
    stream.publishing.stop().expect("a clean stop");
}
