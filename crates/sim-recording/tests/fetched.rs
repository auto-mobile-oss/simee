//! The readers that take fetched bytes (`demux`, `rows`, `untrusted`, `TrackIndex`, #6293) over the committed
//! recordings: the same frames and rows as the readers of files, and no panic over files that are cut short or damaged.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::Value;
use simee_recording::demux::{At, Demux, Encoded, Form, Found, Need};
use simee_recording::recording::Manifest;
use simee_recording::recording::track::{TrackIndex, TrackReader, index_path};
use simee_recording::rows::{Lane, Loader, Rows};
use simee_recording::timeline::Track;
use simee_recording::timeline::lanes::{self, View};
use simee_recording::untrusted::{self, Error};
use simee_recording::{fmp4_read, playback, webm};

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/recordings/v1").join(name)
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir("")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert!(names.len() >= 13);
    names
}

/// A recording's files, by their path in it.
type Files = BTreeMap<String, Vec<u8>>;

fn files(name: &str) -> Files {
    fn walk(root: &Path, at: &Path, out: &mut Files) {
        for e in fs::read_dir(at).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let parts: Vec<_> = p.strip_prefix(root).unwrap().iter().map(|c| c.to_str().unwrap()).collect();
                out.insert(parts.join("/"), fs::read(&p).unwrap());
            }
        }
    }
    let mut out = Files::new();
    walk(&dir(name), &dir(name), &mut out);
    out
}

fn manifest(name: &str) -> Manifest {
    untrusted::manifest(&fs::read(dir(name).join("manifest.json")).unwrap()).unwrap()
}

/// A page that fetches what a demuxer needs, and counts it.
struct Page<'a> {
    files: &'a Files,
    demux: Demux,
    requests: usize,
    bytes: usize,
}

impl<'a> Page<'a> {
    fn open(files: &'a Files, m: &Manifest, form: Form) -> Result<Page<'a>, Error> {
        let mut page = Page { files, demux: Demux::new(m, form)?, requests: 0, bytes: 0 };
        page.open_it()?;
        Ok(page)
    }

    fn open_it(&mut self) -> Result<(), Error> {
        loop {
            let need = self.demux.need_open()?;
            if need.is_empty() {
                return Ok(());
            }
            self.fetch(need)?;
        }
    }

    fn fetch(&mut self, needs: Vec<Need>) -> Result<(), Error> {
        for n in needs {
            let all = self.files.get(&n.file).ok_or_else(|| Error::Missing(n.file.clone()))?;
            let end = n.end.map_or(all.len(), |e| all.len().min(e as usize));
            let part = &all[(n.start as usize).min(end)..end];
            self.requests += 1;
            self.bytes += part.len();
            // A demuxer that asks for one thing again and again would hang a page.
            assert!(self.requests < 10_000, "{n:?}");
            self.demux.feed(&n.file, n.start, part, all.len() as u64)?;
        }
        Ok(())
    }

    fn find(&mut self, ask: impl Fn(&Demux) -> Found) -> Result<Option<At>, Error> {
        loop {
            match ask(&self.demux) {
                Found::Frame(at) => return Ok(Some(at)),
                Found::None => return Ok(None),
                Found::Need(need) => {
                    assert!(!need.is_empty());
                    self.fetch(need)?;
                }
            }
        }
    }

    /// Every frame from the first on.
    fn walk(&mut self) -> Result<Vec<Encoded>, Error> {
        let mut out = Vec::new();
        let mut next = self.find(|d| d.frame_at(0))?;
        // Several frames may be at 0, and the last of them is on screen.
        if let Some(at) = &mut next {
            at.frame = 0;
        }
        while let Some(at) = next {
            out.push(self.demux.frame(at).unwrap());
            next = self.find(|d| d.next(at))?;
            assert!(next.is_none_or(|n| n > at));
        }
        Ok(out)
    }

    fn data(&self, f: &Encoded) -> &'a [u8] {
        &self.files[&f.file][f.offset as usize..][..f.len as usize]
    }
}

/// The forms of the video a recording has.
fn forms(files: &Files) -> Vec<Form> {
    let has = |f: &str| files.contains_key(f);
    [("video/index.jsonl", Form::Segments), ("video.webm", Form::Webm)].into_iter().filter(|(f, _)| has(f)).map(|(_, form)| form).collect()
}

/// `(time, keyframe, bytes)` of every frame, by the readers of files.
fn frames_of_files(name: &str, files: &Files, form: Form) -> Vec<(u64, bool, Vec<u8>)> {
    let m = manifest(name);
    let video = m.video.as_ref().unwrap();
    if form == Form::Webm {
        let file = &files["video.webm"];
        let blocks = webm::video_blocks(std::io::Cursor::new(file)).unwrap();
        let index = playback::webm_index(&blocks.iter().map(|b| (b.pts_ns, b.keyframe)).collect::<Vec<_>>(), video.offset_ns);
        let data = |b: &webm::VideoBlock| file[b.offset as usize..][..b.len as usize].to_vec();
        return blocks.iter().zip(index.times()).map(|(b, t)| (*t, b.keyframe, data(b))).collect();
    }
    let index = playback::read_index(&dir(name), video).unwrap();
    let at = |i: usize| {
        let f = index.get(i).unwrap();
        let playback::Loc::Segment { seq, sample } = f.loc else { panic!("{f:?}") };
        let media = &files[&format!("video/seg-{seq:06}.m4s")];
        let s = fmp4_read::read_segment(media).unwrap().samples[sample];
        (index.times()[i], f.keyframe, media[s.offset..s.offset + s.size].to_vec())
    };
    (0..index.len()).map(at).collect()
}

#[test]
fn the_demuxers_frames_are_those_of_the_files_reader() {
    let mut seen = 0;
    for name in names() {
        let (files, m) = (files(&name), manifest(&name));
        assert!(forms(&files).contains(&Form::of(&m).unwrap()), "{name}");
        for form in forms(&files) {
            let mut page = Page::open(&files, &m, form).unwrap();
            let frames = page.walk().unwrap();
            let mine: Vec<_> = frames.iter().map(|f| (f.t_ns, f.keyframe, page.data(f).to_vec())).collect();
            let theirs = frames_of_files(&name, &files, form);
            assert_eq!(mine.len(), theirs.len(), "{name} {form:?}");
            assert!(mine == theirs, "{name} {form:?}");
            for f in &frames {
                let config = page.demux.config(f.config).unwrap();
                assert!(config.width > 0 && config.height > 0);
                match form {
                    Form::Webm => assert!(config.codec.starts_with("vp09.00.") && page.data(f)[0] >> 6 == 2, "a VP9 frame's marker"),
                    Form::Segments => assert!(config.codec.starts_with("avc1.") && config.description[0] == 1),
                }
            }
            seen += 1;
        }
    }
    assert!(seen >= 14, "{seen}");
}

/// Every frame of a recording's sound, and the page that read it.
fn sound_of<'a>(files: &'a Files, m: &Manifest) -> Result<(Page<'a>, Vec<Encoded>), Error> {
    let mut page = Page { files, demux: Demux::sound(m)?.unwrap(), requests: 0, bytes: 0 };
    page.open_it()?;
    let all = page.walk()?;
    Ok((page, all))
}

#[test]
fn a_webms_sound_is_its_opus_track_in_the_same_chunks() {
    let (files, m) = (files("webm"), manifest("webm"));
    let (page, all) = sound_of(&files, &m).unwrap();
    let config = page.demux.config(all[0].config).unwrap();
    assert_eq!((config.codec.as_str(), config.sample_rate, config.channels), ("opus", 48_000, 2));
    // `OpusHead`, version 1, two channels, 312 samples to leave out: 6.5 ms, and the recorder heard 55 ms late.
    assert_eq!((&config.description[..10], &config.description[10..12]), (b"OpusHead\x01\x02".as_slice(), 312u16.to_le_bytes().as_slice()));
    assert_eq!(page.demux.delay_ns(), 61_500_000);
    let offset = m.video.as_ref().unwrap().offset_ns;
    assert_eq!(all[0].t_ns, offset);
    assert!(all.len() > 120 && all.iter().all(|f| f.keyframe && f.len > 0 && page.data(f)[0] >> 3 != 0), "{}", all.len());
    // 20 ms each, in whole milliseconds.
    assert!(all.windows(2).all(|w| (19_000_000..=21_000_000).contains(&(w[1].t_ns - w[0].t_ns))));
    assert!(all.last().unwrap().t_ns + 100_000_000 > m.span.t1_ns);
    // The video asks for the same bytes, so a page that keeps them fetches nothing for the sound.
    let mut video = Page::open(&files, &m, Form::Webm).unwrap();
    video.walk().unwrap();
    assert_eq!((page.requests, page.bytes), (video.requests, video.bytes));
}

#[test]
fn sound_that_waits_for_the_transcode_is_a_frame_for_each_file() {
    let (files, m) = (files("audio-pcm"), manifest("audio-pcm"));
    let (mut page, all) = sound_of(&files, &m).unwrap();
    let seen: Vec<_> = all.iter().map(|f| (f.t_ns, f.len, page.demux.config(f.config).unwrap().sample_rate)).collect();
    assert_eq!(seen, [(500_000_000, 48_000, 8_000), (2_000_000_000, 6_400, 8_000), (2_300_000_000, 19_200, 16_000)]);
    assert!(all.iter().all(|f| f.len == files[&f.file].len() as u64));
    assert_eq!((page.requests, page.demux.delay_ns()), (1, 55_000_000), "the list says it all");
    let at = page.find(|d| d.frame_at(2_250_000_000)).unwrap().unwrap();
    assert_eq!(page.demux.frame(at).unwrap(), all[1], "in a gap, the one before it");

    // The list grows with the recording, and its last line may be torn.
    let list = &files["audio/index.jsonl"];
    let first = list.iter().position(|b| *b == b'\n').unwrap() + 1;
    let mut early = files.clone();
    early.insert("audio/index.jsonl".into(), list[..first + 20].to_vec());
    let (mut page, begun) = sound_of(&early, &m).unwrap();
    assert_eq!(begun, all[..1]);
    page.files = &files;
    page.fetch(page.demux.need_more()).unwrap();
    assert_eq!(page.walk().unwrap(), all);
    page.files = &early;
    assert_eq!(page.fetch(page.demux.need_more()).unwrap_err().kind(), "changed");
}

#[test]
fn a_list_of_sound_from_somebody_else_stays_within_the_limits() {
    let m = manifest("audio-pcm");
    let read = |list: &str| {
        let files = Files::from([("audio/index.jsonl".to_owned(), list.as_bytes().to_vec())]);
        sound_of(&files, &m).map(|(_, all)| all.iter().map(|f| (f.t_ns, f.len)).collect::<Vec<_>>())
    };
    assert_eq!(read(""), Ok(vec![]));
    let odd = "{\"seq\":0,\"t_ns\":9,\"samples\":1,\"rate\":0}\n[]\n{\"seq\":1,\"t_ns\":9,\"samples\":0}\n{\"seq\":2,\"t_ns\":7,\"samples\":2}\n{\"seq\":3,\"t_ns\":5,\"samples\":2}\n";
    assert_eq!(read(odd), Ok(vec![(7, 8), (7, 8)]), "times never go back");
    assert_eq!(read(&format!("{{\"seq\":0,\"t_ns\":0,\"samples\":{}}}\n", u64::MAX)).unwrap_err().kind(), "limit");
    let lines = |n: u32, rate: fn(u32) -> u32| -> String {
        (0..n).map(|seq| format!("{{\"seq\":{seq},\"t_ns\":{seq},\"samples\":1,\"rate\":{}}}\n", rate(seq))).collect()
    };
    assert_eq!(read(&lines((1 << 18) + 1, |_| 48_000)).unwrap_err().kind(), "limit");
    assert_eq!(read(&lines(16, |n| 8_000 + n)).unwrap().len(), 16);
    assert_eq!(read(&lines(17, |n| 8_000 + n)).unwrap_err().kind(), "limit", "each rate is looked for among the others");
    assert_eq!(read(&"{\"seq\":0,\"t_ns\":0,\"samples\":1}\n".repeat(2)).unwrap_err().kind(), "format", "one file twice");
    let mut none = m.clone();
    none.audio = None;
    assert!(Demux::sound(&none).unwrap().is_none());
    // The manifest says it is in the WebM, and that has none.
    let (files, mut m) = (files("fold-duo"), manifest("fold-duo"));
    m.audio = manifest("webm").audio;
    assert_eq!(sound_of(&files, &m).map(|(_, all)| all.len()).unwrap_err().kind(), "missing");
}

/// A WebM cut at any byte gives the sound that is before the cut, or an error.
#[test]
fn a_webm_cut_short_has_the_sound_before_the_cut() {
    let (whole, m) = (files("webm"), manifest("webm"));
    let all = sound_of(&whole, &m).unwrap().1;
    let mut cut = whole.clone();
    let mut heard = 0;
    for len in (0..whole["video.webm"].len()).step_by(97) {
        cut.insert("video.webm".into(), whole["video.webm"][..len].to_vec());
        if let Ok((_, some)) = sound_of(&cut, &m) {
            assert_eq!(some, all[..some.len()], "cut at {len}");
            heard += usize::from(!some.is_empty());
        }
    }
    assert!(heard > 100, "{heard}");
}

/// A new demuxer for each time, so nothing that was read before helps.
#[test]
fn a_seek_finds_the_frame_and_the_keyframe_of_the_files_reader() {
    for name in names() {
        let (files, m) = (files(&name), manifest(&name));
        for form in forms(&files) {
            let theirs = frames_of_files(&name, &files, form);
            let refs = theirs.iter().map(|(t_ns, keyframe, _)| playback::FrameRef {
                t_ns: *t_ns,
                keyframe: *keyframe,
                loc: playback::Loc::Webm { pts_ns: 0 },
            });
            let index = playback::FrameIndex::new(refs.collect());
            let mut whole = Page::open(&files, &m, form).unwrap();
            let all = whole.walk().unwrap();
            let step = (index.len() / 40).max(1);
            let times = index.times().iter().step_by(step).flat_map(|&t| [t.saturating_sub(1), t, t + 1, t + 12_000, t + 16_000_000]);
            for t in times.chain([0, m.span.t1_ns, u64::MAX]) {
                let mut page = Page::open(&files, &m, form).unwrap();
                let at = page.find(|d| d.frame_at(t)).unwrap().unwrap();
                let want = index.frame_at(t).unwrap();
                assert_eq!(page.demux.frame(at).unwrap(), all[want], "{name} {form:?} at {t}");
                let key = page.find(|d| d.keyframe_of(at)).unwrap().unwrap();
                assert_eq!(page.demux.frame(key).unwrap(), all[index.gop(want).start], "{name} {form:?} at {t}");
                assert_eq!(whole.demux.frame_at(t), Found::Frame(at), "{name} {form:?} at {t}: whatever else was read");
            }
        }
    }
}

#[test]
fn a_seek_fetches_only_its_part_of_the_file() {
    let (files, m) = (files("fold-duo"), manifest("fold-duo"));
    let mut page = Page::open(&files, &m, Form::Webm).unwrap();
    assert_eq!(page.requests, 2, "the start and the Cues");
    page.bytes = 0;
    page.find(|d| d.frame_at(3_000_000_000)).unwrap().unwrap();
    assert_eq!(page.requests, 3);
    assert!(page.bytes < files["video.webm"].len() * 3 / 5, "{} of {}", page.bytes, files["video.webm"].len());
}

#[test]
fn a_fetch_that_came_short_or_of_another_file_is_an_error() {
    let (files, m) = (files("webm"), manifest("webm"));
    let file = &files["video.webm"];
    let total = file.len() as u64;
    let mut d = Demux::new(&m, Form::Webm).unwrap();
    assert_eq!(d.feed("video.webm", 0, &file[..100], total).unwrap_err().kind(), "format");
    assert_eq!(d.feed("video.webm", 0, &file[..100], 50).unwrap_err().kind(), "changed");
    // More than was asked for is as good.
    let need = d.need_open().unwrap().remove(0);
    d.feed(&need.file, need.start, &file[need.start as usize..], total).unwrap();
    assert_eq!(d.need_open().unwrap().len(), 1, "only the part that was asked for is kept");
    assert_eq!(d.feed("video.webm", 0, file, total + 1).unwrap_err().kind(), "changed");
    let mut no_video = m.clone();
    no_video.video = None;
    assert_eq!(Demux::new(&no_video, Form::Webm).unwrap_err().kind(), "missing");
}

/// A WebM cut at any byte gives the frames that the files' reader gives of it, or an error.
#[test]
fn a_webm_cut_short_plays_as_far_as_the_files_reader_reads_it() {
    let mut played = 0;
    for (name, step) in [("both-video-forms", 1), ("fold-duo", 331), ("webm", 97)] {
        let (mut files, m) = (files(name), manifest(name));
        let whole = files["video.webm"].clone();
        for len in (0..whole.len()).step_by(step) {
            files.insert("video.webm".into(), whole[..len].to_vec());
            let mine = Page::open(&files, &m, Form::Webm).and_then(|mut p| p.walk());
            let theirs = webm::video_blocks(std::io::Cursor::new(&whole[..len]));
            match (mine, theirs) {
                (Ok(mine), Ok(theirs)) => {
                    let offsets: Vec<_> = theirs.iter().map(|b| (b.offset, b.len)).collect();
                    assert_eq!(mine.iter().map(|f| (f.offset, f.len)).collect::<Vec<_>>(), offsets, "{name} cut at {len}");
                    played += usize::from(!mine.is_empty());
                }
                (Err(_), theirs) => assert!(theirs.is_err() || theirs.unwrap().is_empty(), "{name} cut at {len}"),
                (Ok(mine), Err(e)) => panic!("{name} cut at {len}: {} frames, and {e}", mine.len()),
            }
        }
    }
    assert!(played > 1_000, "{played}");
}

#[test]
fn segments_cut_short_are_errors_and_the_others_play() {
    let (whole, m) = (files("segments"), manifest("segments"));
    for file in ["video/init.mp4", "video/seg-000001.m4s", "video/index.jsonl"] {
        for len in 0..whole[file].len() {
            let mut files = whole.clone();
            files.insert(file.into(), whole[file][..len].to_vec());
            let mut page = Page::open(&files, &m, Form::Segments).unwrap();
            let first = page.find(|d| d.frame_at(0));
            let all = page.walk();
            match file {
                "video/init.mp4" => assert!(first.is_err() && all.is_err(), "cut at {len}"),
                "video/seg-000001.m4s" => assert!(first.unwrap().is_some() && all.is_err(), "cut at {len}"),
                // Whole lines count, whatever comes after.
                _ => assert!(all.unwrap().len() <= 78, "cut at {len}"),
            }
        }
    }
}

fn load(m: &Manifest, files: &Files, piece: usize) -> Result<Rows, Error> {
    let mut l = Loader::new(m)?;
    for i in 0..l.files().len() {
        let Some(bytes) = files.get(&l.files()[i].path) else { continue };
        bytes.chunks(piece).try_for_each(|part| l.feed(i, part))?;
        l.end(i)?;
    }
    Ok(l.finish())
}

/// The lines of a track by the files' reader, those that are JSON.
fn lines(track: &Path) -> Vec<Value> {
    let page = TrackReader::open(track).unwrap().range(i64::MIN, i64::MAX, usize::MAX, None).unwrap();
    page.rows.iter().filter_map(|r| r.parse().ok()).collect()
}

#[test]
fn every_row_is_the_files_readers_whatever_the_pieces() {
    for name in names() {
        let (files, m) = (files(&name), manifest(&name));
        let rows = load(&m, &files, usize::MAX).unwrap();
        let pieces = load(&m, &files, 7).unwrap();
        for lane in rows.lanes() {
            assert_eq!((rows.name(lane), rows.times(lane)), (pieces.name(lane), pieces.times(lane)), "{name}");
            for i in 0..rows.count(lane) {
                let d = rows.detail(lane, i).unwrap();
                assert_eq!(pieces.detail(lane, i).as_ref(), Some(&d), "{name} {lane:?} {i}");
                assert_eq!(rows.time(lane, i), Some(d.t_ns), "{name} {lane:?} {i}");
                assert!(serde_json::from_str::<Value>(&d.json).unwrap().is_object());
            }
            // The timeline's number of a row is the row's.
            let track = match lane {
                Lane::Track(track) => Some(track),
                Lane::Client(i) => Some(Track::Client(i as u8)),
                Lane::State => None,
            };
            if let Some(items) = track.and_then(|t| rows.data.items(t)) {
                assert_eq!(items.items.iter().map(|i| i.t).collect::<Vec<_>>(), rows.times(lane), "{name} {lane:?}");
            }
        }
        let shown = |track| {
            let lane = Lane::Track(track);
            (0..rows.count(lane)).map(|i| serde_json::from_str::<Value>(&rows.detail(lane, i).unwrap().json).unwrap()).collect::<Vec<_>>()
        };
        let t = &m.tracks;
        assert_eq!(shown(Track::Logs), lines(&dir(&name).join(&t.logs[0].file)), "{name}");
        assert_eq!(shown(Track::Network), lines(&dir(&name).join(&t.network.as_ref().unwrap().file)), "{name}");
        if let Some(perf) = &t.perf {
            assert_eq!(shown(Track::Perf), lines(&dir(&name).join(&perf.file)), "{name}");
        }
        let events = lines(&dir(&name).join(&t.events.as_ref().unwrap().file));
        let of = |track: &str| events.iter().filter(|e| e["track"] == track).cloned().collect::<Vec<_>>();
        assert_eq!((shown(Track::Input), shown(Track::App), shown(Track::Markers)), (of("input"), of("app"), of("marker")), "{name}");
        if let Some(state) = &t.device_state {
            assert_eq!(rows.count(Lane::State), lines(&dir(&name).join(&state.file)).len(), "{name}");
            assert!(shown(Track::Device).len() > of("device").len() && rows.count(Lane::Track(Track::Signposts)) == 3, "{name}");
            assert_eq!(rows.gestures.len(), 4, "{name}");
        }
        assert_eq!(rows.count(Lane::Track(Track::Attachments)), m.attachments.len(), "{name}");
    }
}

/// What the pointer finds on the timeline is a row whose detail says the same.
#[test]
fn a_hit_on_the_timeline_names_a_row() {
    let m = manifest("fold-duo");
    let rows = load(&m, &files("fold-duo"), usize::MAX).unwrap();
    let view = View::new(m.span.t1_ns, 800.0);
    let mut found = 0;
    for track in [Track::Input, Track::Device, Track::App, Track::Network, Track::Signposts, Track::Markers] {
        for x in 0..800u16 {
            let hit = lanes::hit(&view, &rows.data, track, x.into(), 0.1);
            let lanes::Target::Row(track, row) = hit.target else { continue };
            let detail = rows.detail(Lane::Track(track), row).unwrap();
            assert!(hit.text.starts_with(detail.summary.unwrap()), "{hit:?} {detail:?}");
            found += 1;
        }
    }
    assert!(found > 50, "{found}");
}

/// The rows of the program that drove the device are on the timeline, and each can be found there (#6296).
#[test]
fn every_row_of_a_clients_track_can_be_hit() {
    let m = manifest("webm");
    let rows = load(&m, &files("webm"), usize::MAX).unwrap();
    let shown: Vec<_> = lanes::layout_of(&rows.data, &[], 2.0).iter().map(|l| rows.data.lane_label(l.track).to_owned()).collect();
    assert_eq!(shown[shown.len() - 2..], ["Agent", "Test steps"]);
    assert_eq!(rows.data.clients[0].color, Some([0x33, 0x66, 0xff]));
    for (i, lane) in rows.data.clients.iter().enumerate() {
        let track = Track::Client(i as u8);
        let mut found = std::collections::BTreeSet::new();
        // Near enough to tell rows of a few milliseconds apart.
        let mut view = View::new(rows.data.end_ns(), 1_000.0);
        view.zoom(4.0, 0.0);
        while found.len() < lane.items.len() {
            for (x, row) in (0..1_000u16).flat_map(|x| (0..lane.row_count()).map(move |row| (x, row))) {
                let hit = lanes::hit(&view, &rows.data, track, x.into(), (f32::from(row) + 0.5) / f32::from(lane.row_count()));
                let lanes::Target::Row(track, n) = hit.target else { continue };
                let detail = rows.detail(Lane::Track(track), n).unwrap();
                assert!(hit.text.starts_with(detail.summary.unwrap()), "{hit:?} {detail:?}");
                found.insert(n);
            }
            if view.t1() == view.duration_ns() {
                break;
            }
            view.pan(-1_000.0);
        }
        assert_eq!(found.len(), lane.items.len(), "{}: {found:?}", lane.name);
        // A secret that wasn't marked isn't in what the timeline says.
        assert!(lane.items.items.iter().all(|item| !item.text.contains("not-marked")), "{:?}", lane.items);
    }
}

#[test]
fn the_index_says_which_bytes_hold_a_time_range() {
    for name in names() {
        for track in files(&name).keys().filter(|f| f.ends_with(".idx")) {
            let idx = dir(&name).join(track);
            let path = idx.with_extension("jsonl");
            assert_eq!(index_path(&path), idx);
            let data = fs::read(&path).unwrap();
            let index = TrackIndex::parse(&fs::read(&idx).unwrap(), data.len() as u64);
            let mut file = TrackReader::open(&path).unwrap();
            for from in (0..7_000_000_000).step_by(700_000_000) {
                let part = index.bytes_for(from, from + 900_000_000);
                let rows = TrackIndex::rows(&data[part.start as usize..part.end as usize], from, from + 900_000_000);
                let theirs = file.range(from, from + 900_000_000, usize::MAX, None).unwrap().rows;
                assert_eq!(rows, theirs, "{name}/{track} from {from}");
            }
        }
    }
}

/// A page over these files with another `video/index.jsonl`.
fn listed(list: &str) -> Result<(), Error> {
    let mut files = files("segments");
    files.insert("video/index.jsonl".into(), list.as_bytes().to_vec());
    Page::open(&files, &manifest("segments"), Form::Segments)?.walk().map(drop)
}

/// A list may name one segment for ever, another file as an init segment, or a name as long as itself.
#[test]
fn a_list_that_would_be_fetched_or_kept_again_and_again_is_refused() {
    let start = Instant::now();
    assert_eq!(listed(&"{\"seq\":0,\"t_ns\":0}\n".repeat(200_000)).unwrap_err().kind(), "format");
    for init in ["index.jsonl", "seg-000000.m4s", "../video.webm", "", &"x".repeat(1 << 19)] {
        let list = format!("{{\"seq\":0,\"init\":\"{init}\"}}\n{{\"seq\":1}}\n");
        let error = listed(&list).unwrap_err();
        assert_eq!(error.kind(), "format");
        assert!(error.to_string().len() < 200, "the name isn't quoted");
    }
    let many: String = (1..100_000).map(|seq| format!("{{\"seq\":{seq}}}\n")).collect();
    assert_eq!(listed(&format!("{{\"seq\":0,\"init\":\"{}\"}}\n{many}", "x".repeat(1 << 19))).unwrap_err().kind(), "format");
    // A line too long to be one is skipped, like any that isn't one.
    assert!(listed(&format!("{{\"seq\":9,\"x\":\"{}\"}}\n{{\"seq\":0}}\n", "x".repeat(2 << 20))).is_ok());
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

/// While it records, a page asks for the list again: what it has more is added, and frames keep their places.
#[test]
fn a_list_that_has_grown_adds_its_segments_to_the_open_video() {
    let (whole, m) = (files("segments"), manifest("segments"));
    let list = String::from_utf8(whole["video/index.jsonl"].clone()).unwrap();
    let want = Page::open(&whole, &m, Form::Segments).unwrap().walk().unwrap();
    // One line, a torn second one, then all.
    let first = list.find('\n').unwrap() + 1;
    let mut early = whole.clone();
    early.insert("video/index.jsonl".into(), list.as_bytes()[..first + 5].to_vec());
    let mut page = Page::open(&early, &m, Form::Segments).unwrap();
    let begun = page.walk().unwrap();
    assert!(!begun.is_empty() && begun.len() < want.len());
    let last = page.find(|d| d.frame_at(u64::MAX)).unwrap().unwrap();
    page.files = &whole;
    for _ in 0..2 {
        page.fetch(page.demux.need_more()).unwrap();
        assert_eq!(page.demux.frame(last), begun.last().cloned(), "it is where it was");
        assert_eq!(page.walk().unwrap(), want);
    }
    // A list without what it had is of another recording, or lost its start.
    let total = |s: &str| s.len() as u64;
    for other in ["", &list[..first], &list[first..]] {
        assert_eq!(page.demux.feed("video/index.jsonl", 0, other.as_bytes(), total(other)).unwrap_err().kind(), "changed");
    }
    assert_eq!(page.walk().unwrap(), want, "and what was there stays");
    assert!(Page::open(&files("webm"), &manifest("webm"), Form::Webm).unwrap().demux.need_more().is_empty());
}

/// A list whose times are all wrong costs a bounded number of requests, not one for each segment.
#[test]
fn a_list_far_from_its_segments_ends_the_search() {
    let mut files = files("segments");
    let segment = files["video/seg-000001.m4s"].clone();
    // 500 segments that are all 2 s into the video, and are said to be a nanosecond apart from 0 on.
    let list = (0..500).map(|seq| format!("{{\"seq\":{seq},\"t_ns\":{seq}}}\n")).collect::<String>();
    files.insert("video/index.jsonl".into(), list.into_bytes());
    (0..500).for_each(|seq| drop(files.insert(format!("video/seg-{seq:06}.m4s"), segment.clone())));
    let mut page = Page::open(&files, &manifest("segments"), Form::Segments).unwrap();
    assert_eq!(page.find(|d| d.frame_at(1_000)).unwrap(), None);
    assert!(page.requests < 100, "{}", page.requests);
}

/// A rebuilt manifest doesn't say what to take off a ring save's times: the first segment does.
#[test]
fn a_ring_save_whose_manifest_was_rebuilt_has_its_times() {
    let (mut files, saved) = (files("ring-save"), manifest("ring-save"));
    let base = saved.video.as_ref().unwrap().tfdt_base_ns;
    assert!(base > 1_000_000_000);
    let mut m = saved.clone();
    m.video.as_mut().unwrap().tfdt_base_ns = 0;
    m.warnings.push("manifest_rebuilt".into());
    let known = playback::read_index(&dir("ring-save"), saved.video.as_ref().unwrap()).unwrap();
    let list = String::from_utf8(files["video/index.jsonl"].clone()).unwrap();
    let mut lines: Vec<Value> = list.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut first = |t_ns: u64| {
        lines[0]["t_ns"] = t_ns.into();
        files.insert("video/index.jsonl".into(), lines.iter().map(|l| format!("{l}\n")).collect::<String>().into_bytes());
        files.clone()
    };
    // As it was saved, and one that says another time.
    for t0 in [known.times()[0], 700_000_000] {
        let files = first(t0);
        let video = dir_of(&files, &format!("rebuilt-{t0}"));
        let theirs = playback::read_index(&video, m.video.as_ref().unwrap()).unwrap();
        fs::remove_dir_all(&video).unwrap();
        assert_eq!(theirs.times()[0], t0, "the first frame is where the list says");
        let shift = |t: u64| t - known.times()[0] + t0;
        assert!(theirs.times().iter().zip(known.times()).all(|(t, was)| t.abs_diff(shift(*was)) < 12_000));
        let mut page = Page::open(&files, &m, Form::Segments).unwrap();
        // A seek into the last segment: that one, and the first with their init segments.
        let last = *theirs.times().last().unwrap();
        let at = page.find(|d| d.frame_at(last)).unwrap().unwrap();
        assert!((page.demux.frame(at).unwrap().t_ns, page.requests <= 5) == (last, true), "{}", page.requests);
        let mine: Vec<_> = Page::open(&files, &m, Form::Segments).unwrap().walk().unwrap().iter().map(|f| f.t_ns).collect();
        assert_eq!(mine, theirs.times());
    }
}

/// These files in a directory of their own.
fn dir_of(files: &Files, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("simee-fetched-{}-{name}", std::process::id()));
    for (file, bytes) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    dir
}

/// The most memory this process has had, where the system says so.
fn peak_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    line.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok().map(|kb| kb << 10)
}

/// Runs one damaged recording: files of a few hundred KB take neither long nor much memory.
fn use_damaged(files: &Files, what: &str) {
    let start = Instant::now();
    use_all(files);
    assert!(start.elapsed().as_secs() < 5, "{what}: {:?}", start.elapsed());
    assert!(peak_bytes().is_none_or(|b| b < 1 << 30), "{what}: {:?} bytes", peak_bytes());
}

/// Everything a page asks of a recording, whatever is in its files.
fn use_all(files: &Files) {
    let Ok(m) = untrusted::manifest(&files["manifest.json"]) else { return };
    for form in [Form::Webm, Form::Segments] {
        let Ok(mut page) = Page::open(files, &m, form) else { continue };
        for t in [0, 1_500_000_000, m.span.t1_ns, u64::MAX] {
            if let Ok(Some(at)) = page.find(|d| d.frame_at(t)) {
                let f = page.demux.frame(at).unwrap();
                // A frame's bytes are in its file.
                page.data(&f);
                let _ = page.find(|d| d.keyframe_of(at));
            }
        }
        let _ = page.walk();
    }
    if let Some(v) = &m.video {
        for t in [0, m.span.t1_ns, u64::MAX] {
            let _ = (playback::picture_at(&v.pictures, t), playback::glass_at(&v.pictures, "inner", t));
        }
    }
    let Ok(rows) = load(&m, files, 4_096) else { return };
    let mut view = View::new(m.span.t1_ns, 300.0);
    for _ in 0..2 {
        for track in rows.data.tracks() {
            for x in [0.0, 150.0, 300.0] {
                lanes::hit(&view, &rows.data, track, x, 0.5);
            }
            if let Some(items) = rows.data.items(track) {
                lanes::marks(&view, items);
            }
        }
        lanes::flows(&view, &rows.data);
        lanes::signposts(&view, &rows.data);
        lanes::logs(&view, &rows.data);
        lanes::attachments(&view, &rows.data);
        lanes::PERF_METRICS.iter().for_each(|m| drop(lanes::spark(&view, &rows.data, m)));
        lanes::ruler(&view);
        view.zoom(1e6, 299.0);
        view.reveal(m.span.t1_ns);
    }
    for t in [0, 1_500_000_000, i64::MAX] {
        rows.states.at(t);
        rows.gestures.marks(&Default::default(), t);
    }
    for lane in rows.lanes() {
        (0..rows.count(lane)).for_each(|i| drop(rows.detail(lane, i).unwrap()));
        rows.nearest(lane, 1_500_000_000);
    }
}

/// The recordings that differ in their form.
const DAMAGED: [&str; 4] = ["fold-duo", "fold-duo-segments", "both-video-forms", "unknown-fields"];

/// No page panics or asks for ever over a file cut anywhere. Every cut of the small files, and some of the large ones.
#[test]
fn no_cut_file_panics() {
    for name in DAMAGED {
        let whole = files(name);
        use_all(&whole);
        for (file, bytes) in &whole {
            let mut files = whole.clone();
            for len in (0..bytes.len()).step_by(bytes.len() / 60 + 1) {
                files.insert(file.clone(), bytes[..len].to_vec());
                use_damaged(&files, &format!("{name}/{file} cut at {len}"));
            }
        }
    }
}

/// Bytes changed, taken out and put in, the same ones on every run.
#[test]
fn no_damaged_file_panics() {
    let mut seed = 6_293u64;
    let mut random = |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below.max(1)
    };
    // Numbers at the edges, where sums and lengths go wrong.
    const TEXTS: [&[u8]; 6] = [b"18446744073709551615", b"9223372036854775807", b"-9223372036854775808", b"1e308", b"null", b"\"\\ud800\""];
    for name in DAMAGED {
        let whole = files(name);
        for (file, bytes) in whole.iter().filter(|(_, b)| !b.is_empty()) {
            let mut files = whole.clone();
            for round in 0..60 {
                let mut bad = bytes.clone();
                for _ in 0..=random(4) {
                    // Near the start as often as anywhere: that is where the headers are.
                    let near = if random(2) == 0 { bad.len() } else { bad.len().min(400) };
                    let at = random(near);
                    match random(5) {
                        0 => bad[at] = random(256) as u8,
                        1 => bad[at] ^= 1 << random(8),
                        2 => bad[at..].iter_mut().take(8).for_each(|b| *b = 0xff),
                        3 => drop(bad.drain(at..(at + random(9)).min(near))),
                        _ => {
                            // A number of a JSON file for another one.
                            let from = (at..bad.len()).find(|&i| bad[i].is_ascii_digit()).unwrap_or(at);
                            let to = (from..bad.len()).find(|&i| !bad[i].is_ascii_digit()).unwrap_or(from);
                            bad.splice(from..to, TEXTS[random(TEXTS.len())].iter().copied());
                        }
                    }
                    if bad.is_empty() {
                        break;
                    }
                }
                files.insert(file.clone(), bad);
                use_damaged(&files, &format!("{name}/{file}, round {round}"));
            }
        }
    }
}
