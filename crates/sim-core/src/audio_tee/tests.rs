#![allow(clippy::unwrap_used)]

use super::*;

/// Slots of 32 + 4 frames: small enough to wrap in a test.
const SMALL: Layout = Layout { slots: 4, slot_len: (SLOT_HEADER_LEN + 4 * FRAME_BYTES) as u32 };

fn frames(first: i16, n: usize) -> Vec<i16> {
    (0..n as i16).flat_map(|i| [first + i, -(first + i)]).collect()
}

fn drain(r: &mut Reader<MemFile>) -> Vec<Record> {
    std::iter::from_fn(|| r.read_next().expect("read")).collect()
}

#[test]
fn the_header_round_trips_and_a_foreign_file_is_refused() {
    let h = SMALL.encode();
    assert_eq!(&h[..8], b"SIMEEAUD");
    assert_eq!(Layout::decode(&h), Ok(SMALL));
    let mut v2 = h;
    v2[8] = 2;
    assert_eq!(Layout::decode(&v2).unwrap_err(), "audio tee ring version 2; this reader knows 1");
    let mut clock = h;
    clock[20] = 9;
    assert!(Layout::decode(&clock).unwrap_err().contains("clock 9"));
    assert_eq!(Layout::decode(b"RIFF....").unwrap_err(), "not an audio tee ring");
    let empty = Layout { slots: 4, slot_len: SLOT_HEADER_LEN as u32 };
    assert!(Layout::decode(&empty.encode()).unwrap_err().contains("holds nothing"));
    assert!(Writer::create(MemFile::default(), empty).is_err());
    assert_eq!(DEFAULT_SLOTS as usize * DEFAULT_SLOT_LEN as usize, 4 << 20);
}

#[test]
fn a_reader_starts_at_the_head_and_reads_each_record_with_its_stamp() {
    let file = MemFile::default();
    let mut w = Writer::create(file.clone(), SMALL).expect("create");
    w.push(1_000, 48_000, &frames(1, 2)).expect("before the reader");
    let mut r = Reader::open(file.clone()).expect("open");
    assert!(r.read_next().expect("read").is_none(), "what was written before it opened isn't read");
    w.push(2_000_000, 48_000, &frames(10, 3)).expect("push");
    w.push(2_062_500, 48_000, &frames(13, 1)).expect("push");
    let got = drain(&mut r);
    assert_eq!(
        got,
        vec![
            Record { seq: 1, t_mono_ns: 2_000_000, rate: 48_000, pcm: frames(10, 3), discontinuity: false },
            Record { seq: 2, t_mono_ns: 2_062_500, rate: 48_000, pcm: frames(13, 1), discontinuity: false },
        ]
    );
    assert_eq!(r.lost(), 0);
}

#[test]
fn the_first_record_after_create_or_a_gap_says_it_is_discontinuous() {
    let file = MemFile::default();
    let mut w = Writer::create(file.clone(), SMALL).expect("create");
    let mut r = Reader::open(file).expect("open");
    w.push(0, 8_000, &frames(1, 1)).expect("push");
    w.push(125_000, 8_000, &frames(2, 1)).expect("push");
    w.gap();
    w.push(1_000_000, 8_000, &frames(3, 1)).expect("push");
    let d: Vec<bool> = drain(&mut r).iter().map(|r| r.discontinuity).collect();
    assert_eq!(d, [true, false, true]);
}

#[test]
fn a_buffer_longer_than_a_slot_is_split_and_each_part_is_stamped_at_its_first_frame() {
    let file = MemFile::default();
    let mut w = Writer::create(file.clone(), SMALL).expect("create");
    let mut r = Reader::open(file).expect("open");
    // 10 frames at 8 kHz over slots of 4: 4, 4, 2, each 500 us after the last.
    w.push(1_000_000, 8_000, &frames(0, 10)).expect("push");
    w.push(9_999, 8_000, &[7, 7, 9]).expect("a trailing half frame is dropped");
    let got = drain(&mut r);
    let shape: Vec<(u64, u64, usize)> = got.iter().map(|r| (r.seq, r.t_mono_ns, r.pcm.len() / CHANNELS)).collect();
    assert_eq!(shape, [(0, 1_000_000, 4), (1, 1_500_000, 4), (2, 2_000_000, 2), (3, 9_999, 1)]);
    let joined: Vec<i16> = got[..3].iter().flat_map(|r| r.pcm.clone()).collect();
    assert_eq!(joined, frames(0, 10));
    assert_eq!(w.head(), 4);
}

#[test]
fn the_ring_wraps_and_a_lapped_reader_skips_to_the_oldest_whole_record() {
    let file = MemFile::default();
    let mut w = Writer::create(file.clone(), SMALL).expect("create");
    let mut r = Reader::open(file.clone()).expect("open");
    for i in 0..3 {
        w.push(i * 1000, 48_000, &frames(i as i16, 1)).expect("push");
    }
    assert_eq!(drain(&mut r).len(), 3);
    // Ten more into four slots: the reader missed six, and reads the last four.
    for i in 3..13 {
        w.push(i * 1000, 48_000, &frames(i as i16, 1)).expect("push");
    }
    let got = drain(&mut r);
    assert_eq!(got.iter().map(|r| r.seq).collect::<Vec<_>>(), [9, 10, 11, 12]);
    assert_eq!(got.iter().map(|r| r.discontinuity).collect::<Vec<_>>(), [true, false, false, false]);
    assert_eq!(got[0].pcm, frames(9, 1));
    assert_eq!(r.lost(), 6);
    // The file never grows past its slots.
    assert!(file.0.lock().unwrap().len() as u64 <= HEADER_LEN + 4 * u64::from(SMALL.slot_len));
}

#[test]
fn a_slot_being_rewritten_under_the_read_is_lost_not_torn() {
    let file = MemFile::default();
    let mut w = Writer::create(file.clone(), SMALL).expect("create");
    let mut r = Reader::open(file.clone()).expect("open");
    w.push(0, 48_000, &frames(1, 1)).expect("push");
    w.push(1, 48_000, &frames(2, 1)).expect("push");
    // The writer has marked slot 0 and is mid-way through its bytes.
    file.write_at(&WRITING.to_le_bytes(), HEADER_LEN).expect("mark");
    file.write_at(&[0xAA; 4], HEADER_LEN + SLOT_HEADER_LEN as u64).expect("half");
    let got = drain(&mut r);
    assert_eq!(got.iter().map(|r| (r.seq, r.discontinuity)).collect::<Vec<_>>(), [(1, true)]);
    assert_eq!(r.lost(), 1);
}

#[cfg(unix)]
#[test]
fn a_file_on_disk_is_read_by_another_handle() {
    let dir = std::env::temp_dir().join(format!("simee-audio-tee-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("audio.ring");
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("create");
    let mut w = Writer::create(f, Layout { slots: DEFAULT_SLOTS, slot_len: DEFAULT_SLOT_LEN }).expect("writer");
    let mut r = Reader::open(std::fs::File::open(&path).expect("open")).expect("reader");
    w.push(42, 48_000, &frames(5, 480)).expect("push");
    let got = r.read_next().expect("read").expect("a record");
    assert_eq!((got.t_mono_ns, got.rate, got.pcm.len()), (42, 48_000, 960));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_file_is_named_for_its_emu_process() {
    assert_eq!(file_name(4242), "audio-4242-tee.ring");
    assert_eq!(pid_of("audio-4242-tee.ring"), Some(4242));
    assert_eq!(pid_of("frames-4242-1.ring"), None);
    assert_eq!(pid_of("audio-x-tee.ring"), None);
}
