//! The ring against an app's side of it, as the app's process has it: the memory mapped again, and the socket.

use super::*;

const SIZE: (u32, u32) = (160, 160);

/// An app that draws flat colors.
struct App {
    map: SharedMap,
    link: UnixStream,
    lines: BufReader<UnixStream>,
    slot_len: usize,
    /// Whose slot is whose: the frame simee has in each.
    out: [Option<u64>; SLOTS],
    seq: u64,
    dropped: u64,
    watched: bool,
}

impl App {
    fn new(link: UnixStream) -> App {
        use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
        link.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        let mut room = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut with = RecvAncillaryBuffer::new(&mut room);
        let mut text = [0u8; 100];
        let n = recvmsg(&link, &mut [std::io::IoSliceMut::new(&mut text)], &mut with, RecvFlags::empty()).expect("the first line").bytes;
        let first = std::str::from_utf8(&text[..n]).expect("text");
        let fds: Vec<_> =
            with.drain().filter_map(|m| if let RecvAncillaryMessage::ScmRights(fds) = m { Some(fds) } else { None }).flatten().collect();
        let memory = File::from(fds.into_iter().next().expect("the memory"));
        let lines = BufReader::new(link.try_clone().expect("clone"));
        let (slots, len) = first.trim_end().strip_prefix("ring ").and_then(|l| l.split_once(' ')).expect("slots and bytes");
        assert_eq!(slots, SLOTS.to_string());
        let slot_len = len.parse().expect("bytes");
        let map = SharedMap::of(&memory, slot_len * SLOTS).expect("map");
        App { map, link, lines, slot_len, out: [None; SLOTS], seq: 0, dropped: 0, watched: false }
    }

    /// Takes the next line from simee.
    fn hear(&mut self) -> String {
        let mut line = String::new();
        self.lines.read_line(&mut line).expect("a line");
        let line = line.trim_end().to_owned();
        if let Some(seq) = line.strip_prefix("release ").and_then(|s| s.parse::<u64>().ok()) {
            let slot = self.out.iter().position(|o| *o == Some(seq)).expect("a frame that is out");
            self.out[slot] = None;
        } else {
            self.watched = match &*line {
                "watch 0 0" => false,
                l if l.starts_with("watch ") => true,
                _ => panic!("what is {line:?}"),
            };
        }
        line
    }

    fn fill(&mut self, slot: usize, [r, g, b]: [u8; 3]) {
        let bytes = stride(SIZE.0) * SIZE.1 as usize;
        let at = slot * self.slot_len;
        self.map.as_mut_slice()[at..at + bytes].as_chunks_mut::<4>().0.fill([b, g, r, 255]);
    }

    /// Draws one frame if it has a slot, else counts it; the slot.
    fn draw(&mut self, color: [u8; 3]) -> Option<usize> {
        let Some(slot) = self.out.iter().position(Option::is_none) else {
            self.dropped += 1;
            return None;
        };
        self.fill(slot, color);
        self.seq += 1;
        self.out[slot] = Some(self.seq);
        self.say(&format!("frame {} {slot} {} {} 0 {} 1\n", self.seq, SIZE.0, SIZE.1, self.dropped));
        Some(slot)
    }

    fn say(&mut self, line: &str) {
        self.link.write_all(line.as_bytes()).expect("simee reads");
    }
}

fn start() -> (Arc<RunFrames>, App) {
    let (frames, end) = RunFrames::new(SIZE.0, SIZE.1).expect("a ring");
    (Arc::new(frames), App::new(end))
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

#[test]
fn a_frame_is_read_where_the_app_drew_it() {
    let (frames, mut app) = start();
    let mut source = RunSource::new(frames.clone(), None, 60);
    assert_eq!(app.hear(), "watch 8192 60");
    let slot = app.draw([10, 20, 30]).expect("a slot");
    assert!(source.wait(soon()).expect("a frame").is_some());
    source.picture().expect("the ring is fine").expect("a picture");
    let frame = source.newest_taken();
    assert_eq!(frame.bytes()[..4], [30, 20, 10, 255]);
    // No copy lies between: what the app writes now is what simee reads.
    app.fill(slot, [200, 100, 50]);
    assert_eq!(frame.bytes()[..4], [50, 100, 200, 255]);
    assert_eq!(frames.counts(), RunCounts { frames: 1, copies: 1, ..RunCounts::default() }, "the app's own copy is the only one");
}

#[test]
fn a_frame_the_next_one_overtook_is_counted() {
    let (frames, mut app) = start();
    let mut source = RunSource::new(frames.clone(), None, 60);
    assert_eq!(app.hear(), "watch 8192 60");
    app.draw([1, 1, 1]).expect("a slot");
    app.draw([2, 2, 2]).expect("a slot");
    while frames.counts().frames < 2 {
        std::thread::yield_now();
    }
    assert!(source.wait(soon()).expect("a frame").is_some());
    source.picture().expect("the ring is fine").expect("a picture");
    assert_eq!((source.newest_taken().bytes()[0], frames.counts().skipped), (2, 1));
}

#[test]
fn an_app_without_a_slot_drops_the_frame_and_gets_its_slots_back() {
    let (frames, mut app) = start();
    let mut source = RunSource::new(frames.clone(), None, 60);
    app.hear();
    // The encoder is at the first, and the second is waiting.
    app.draw([1, 1, 1]);
    source.wait(soon()).expect("a frame");
    source.picture().expect("fine");
    app.draw([2, 2, 2]);
    source.wait(soon()).expect("a frame");
    assert!(app.out.iter().filter(|o| o.is_some()).count() == 2);
    // A third takes the place of the one that waits, whose slot comes back with nobody having read it.
    app.draw([3, 3, 3]);
    assert!(app.draw([4, 4, 4]).is_none(), "every slot is out until simee has heard of the third");
    assert_eq!(app.hear(), "release 2");
    app.draw([5, 5, 5]).expect("the slot of 2");
    assert_eq!(app.hear(), "release 3");
    source.wait(soon()).expect("a frame");
    source.picture().expect("fine");
    assert_eq!(source.newest_taken().bytes()[0], 5, "the newest");
    assert_eq!(app.hear(), "release 1", "the encoder's last, once it has the next");
    assert_eq!(source.take_unreported(), 1, "the third, which `wait` never told of");
    assert_eq!(frames.counts().dropped, 1);
}

#[test]
fn nobody_watching_means_no_frames_and_a_watcher_gets_the_screen_as_it_is() {
    let (frames, mut app) = start();
    let first = RunSource::new(frames.clone(), None, 60);
    let second = RunSource::new(frames.clone(), None, 60);
    assert_eq!(app.hear(), "watch 8192 60", "said once for two");
    drop(first);
    app.draw([7, 7, 7]);
    let mut second = second;
    second.wait(soon()).expect("still watched");
    // A still screen: nothing comes, and the picture stands.
    assert_eq!(second.wait(Instant::now() + Duration::from_millis(30)).expect("fine"), None);
    assert!(second.picture().expect("fine").is_some());
    drop(second);
    assert_eq!([app.hear(), app.hear()].map(|l| l.split(' ').next().unwrap_or("").to_owned()), ["watch", "release"]);
    assert!(!app.watched && app.out == [None; SLOTS]);
    // One that was on its way when the last one left.
    app.draw([8, 8, 8]);
    assert_eq!(app.hear(), "release 2");
    let _third = RunSource::new(frames, None, 60);
    assert_eq!(app.hear(), "watch 8192 60");
}

#[test]
fn what_an_app_may_not_say_ends_its_frames() {
    let (w, h) = SIZE;
    for (said, why) in [
        (format!("frame 1 {SLOTS} {w} {h} 0 0 0\n"), "no slot"),
        (format!("frame 0 0 {w} {h} 0 0 0\n"), "comes after"),
        (format!("frame 1 0 {w} {h} 0 0 0\nframe 2 0 {w} {h} 0 0 0\n"), "still is"),
        (format!("frame 2 0 {w} {h} 0 0 0\nframe 2 1 {w} {h} 0 0 0\n"), "comes after"),
        (format!("frame 1 0 {w} {h} 0 5 0\nframe 2 1 {w} {h} 0 4 0\n"), "before it was"),
        ("frame 1 0 4000 4000 0 0 0\n".into(), "doesn't fit"),
        ("frame 1 0 0 0 0 0 0\n".into(), "doesn't fit"),
        ("frame 1 0 4294967295 4294967295 0 0 0\n".into(), "doesn't fit"),
        (format!("frame 1 0 {w} {h} 0 0\n"), "not a line"),
        (format!("frame 1 0 {w} {h} 0 0 0 0\n"), "not a line"),
        (format!("frame 1 0 {w} {h} 0 0 99999999999999999999999\n"), "not a line"),
        ("x".repeat(5000), "not a line"),
    ] {
        let (frames, mut app) = start();
        let mut source = RunSource::new(frames, None, 60);
        // Its own frames may come first.
        app.say(&said);
        let end = loop {
            match source.wait(soon()) {
                Ok(at) => assert!(at.is_some(), "{said:?} was taken"),
                Err(e) => break e.to_string(),
            }
        };
        assert!(end.contains(why), "{said:?}: {end}");
        assert!(source.picture().is_ok(), "what there was can still be encoded");
    }
}

#[test]
fn an_app_that_ends_and_one_that_hears_nothing_hold_nobody_up() {
    let (frames, app) = start();
    let mut source = RunSource::new(frames, None, 60);
    drop(app);
    assert!(source.wait(soon()).expect_err("it has ended").to_string().contains("has ended"));

    // One that reads no line, and sends so many frames that what it is told doesn't fit the socket.
    let (frames, mut app) = start();
    let before = Instant::now();
    for seq in 1..=100_000 {
        let line = format!("frame {seq} 0 {} {} 0 0 0\n", SIZE.0, SIZE.1);
        if app.link.write_all(line.as_bytes()).is_err() {
            break;
        }
    }
    drop(frames);
    assert!(before.elapsed() < Duration::from_secs(8), "{:?}", before.elapsed());
}

#[test]
fn a_frames_time_is_when_it_began_and_never_far_off() {
    let (frames, mut app) = start();
    let mut source = RunSource::new(frames, None, 60);
    for (seq, age, want) in [(1, 20_000, 20), (2, u64::MAX, 1000)] {
        app.say(&format!("frame {seq} {} {} {} {age} 0 0\n", seq - 1, SIZE.0, SIZE.1));
        let at = source.wait(soon()).expect("fine").expect("a frame");
        assert!((want..want + 900).contains(&(at.elapsed().as_millis() as u64)), "{:?}", at.elapsed());
    }
}

/// The encoder's picture of each frame is the frame's, also where a slot is used again: VideoToolbox isn't told by
/// IOSurface that another process wrote.
#[cfg(any(target_os = "macos", feature = "openh264"))]
#[test]
fn each_frames_colors_come_out_as_they_went_in() {
    let (frames, mut app) = start();
    let mut source = RunSource::new(frames.clone(), None, 60);
    app.hear();
    let mut encoder = crate::host_encoder(crate::EncoderConfig::default()).expect("config");
    let colors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [128, 128, 128], [255, 255, 255], [0, 0, 0]];
    let mut units = std::collections::HashMap::new();
    for (i, color) in (0u32..).zip(colors) {
        app.draw(color).expect("a slot");
        source.wait(soon()).expect("a frame");
        let picture = source.picture().expect("fine").expect("a picture");
        match crate::Encoder::encode(&mut encoder, picture, Duration::from_millis(100) * i, true) {
            Err(Error::Unsupported(m)) => return eprintln!("SKIP: {m}"),
            out => units.insert(i, out.expect("encodes").remove(0)),
        };
        if i > 0 {
            assert_eq!(app.hear(), format!("release {i}"));
        }
    }
    for (i, want) in (0u32..).zip(colors) {
        let got = decoded(&units[&i].data);
        assert!((0..3).all(|c| got[c].abs_diff(want[c]) <= 4), "{want:?} came out as {got:?}");
    }
    assert_eq!(frames.counts().copies, colors.len() as u64, "the app's own, and none of simee's");
}

/// The middle pixel of an access unit's picture.
#[cfg(target_os = "macos")]
fn decoded(unit: &[u8]) -> [u8; 3] {
    let picture = crate::Decoder::new().decode_picture(unit, true).expect("decodes").expect("a picture");
    let (at, rgba) = ((80 * SIZE.0 as usize + 80) * 4, picture.rgba().expect("pixels"));
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

#[cfg(all(not(target_os = "macos"), feature = "openh264"))]
fn decoded(unit: &[u8]) -> [u8; 3] {
    let mut decoder = crate::Decoder::new().expect("a decoder");
    let p = decoder.decode_planes(unit).expect("decodes");
    let rgba = sim_core::frame::from_i420_bt709(p.width, p.height, &p.y, &p.u, &p.v).expect("a picture").rgba;
    let at = (80 * p.width as usize + 80) * 4;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

#[test]
fn an_app_hears_the_largest_size_and_the_highest_rate_anybody_wants() {
    let (frames, mut app) = start();
    let small = RunSource::new(frames.clone(), Some(1280), 30);
    assert_eq!(app.hear(), "watch 1280 30");
    let fast = RunSource::new(frames.clone(), Some(640), 240);
    assert_eq!(app.hear(), "watch 1280 60");
    drop(small);
    assert_eq!(app.hear(), "watch 640 60");
    drop(fast);
    assert_eq!(app.hear(), "watch 0 0");
}
