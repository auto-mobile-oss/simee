//! Movies for tests, written box by box: any codec's sample entry, the sample table the test
//! asks for (durations, composition offsets, keyframes, chunking, 32- or 64-bit offsets), the
//! track's matrix, and the `moov` before or after the media data.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&u32::try_from(len).expect("atom size").to_be_bytes());
    out.extend_from_slice(kind);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn be32(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

fn be16(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}

/// Atom types spelled with an escape, since the spell checker reads them as typos: an alias data
/// reference and a track.
const ALIAS: &[u8; 4] = b"\x61lis";
const TRACK: &[u8; 4] = b"\x74rak";

/// A 16.16 fixed-point number.
fn fixed(v: i32) -> i32 {
    v << 16
}

/// The matrix of a clockwise rotation by `quarter_turns`, after a mirror of x when `mirror`.
pub(crate) fn matrix(quarter_turns: u8, mirror: bool) -> [i32; 9] {
    let (a, b, c, d) = match quarter_turns % 4 {
        0 => (1, 0, 0, 1),
        1 => (0, 1, -1, 0),
        2 => (-1, 0, 0, -1),
        _ => (0, -1, 1, 0),
    };
    // The rotation times the mirror `diag(-1, 1)` negates its first column.
    let (a, b) = if mirror { (-a, -b) } else { (a, b) };
    [fixed(a), fixed(b), 0, fixed(c), fixed(d), 0, 0, 0, 0x4000_0000]
}

/// One edit of an edit list: the segment's length in the movie's time scale, where it starts in
/// the media (-1 for an empty edit), and its rate (16.16).
#[derive(Clone, Copy)]
pub(crate) struct Edit {
    pub duration: u64,
    pub media_time: i64,
    pub rate: i32,
}

impl Edit {
    pub(crate) fn new(duration: u64, media_time: i64) -> Edit {
        Edit { duration, media_time, rate: 0x0001_0000 }
    }
}

/// A movie to write.
pub(crate) struct Build {
    /// The sample entry's type: `raw `, `jpeg`, `avc1`, `hvc1`, ...
    pub codec: [u8; 4],
    pub width: u16,
    pub height: u16,
    /// The entry's pixel depth (24 for `raw `).
    pub depth: u16,
    pub timescale: u32,
    /// Each sample's bytes, in decoding order.
    pub samples: Vec<Vec<u8>>,
    /// Each sample's duration; a shorter list repeats its last entry.
    pub durations: Vec<u32>,
    /// Each sample's composition offset (version 1 `ctts` when any is negative).
    pub composition: Option<Vec<i32>>,
    /// The keyframes, 1-based; `None` leaves out `stss` (every frame is one).
    pub sync: Option<Vec<u32>>,
    pub matrix: [i32; 9],
    /// The `avcC` box's body for an H.264 entry.
    pub avcc: Option<Vec<u8>>,
    /// Samples in a chunk.
    pub per_chunk: usize,
    /// `co64` instead of `stco`.
    pub co64: bool,
    pub moov_first: bool,
    /// The handler: `vide`, or another to make a track that isn't video.
    pub handler: [u8; 4],
    /// A `mvex` box in `moov`, as a fragmented file has.
    pub fragmented: bool,
    /// The track's edit list, if any, and whether it is a version 1 (64-bit) one.
    pub edits: Option<Vec<Edit>>,
    pub edits_v1: bool,
    /// The movie's time scale (`mvhd`), when it isn't the media's.
    pub movie_timescale: Option<u32>,
}

impl Build {
    pub(crate) fn new(codec: &[u8; 4], width: u16, height: u16, samples: Vec<Vec<u8>>) -> Build {
        Build {
            codec: *codec,
            width,
            height,
            depth: 24,
            timescale: 1000,
            samples,
            durations: vec![100],
            composition: None,
            sync: None,
            matrix: matrix(0, false),
            avcc: None,
            per_chunk: usize::MAX,
            co64: false,
            moov_first: false,
            handler: *b"vide",
            fragmented: false,
            edits: None,
            edits_v1: false,
            movie_timescale: None,
        }
    }

    fn duration(&self, i: usize) -> u32 {
        self.durations.get(i).or(self.durations.last()).copied().unwrap_or(0)
    }

    fn moov(&self, data_start: u64) -> Vec<u8> {
        let n = self.samples.len();
        let per = self.per_chunk.min(n.max(1));
        let total: u32 = (0..n).map(|i| self.duration(i)).sum();
        let zero4 = be32(0);
        let matrix_bytes: Vec<u8> = self.matrix.iter().flat_map(|v| v.to_be_bytes()).collect();
        let mvhd = atom(
            b"mvhd",
            &[
                &zero4,
                &zero4,
                &zero4,
                &be32(self.movie_timescale.unwrap_or(self.timescale)),
                &be32(total),
                &be32(0x0001_0000),
                &be16(0x0100),
                &[0; 10],
                &matrix_bytes,
                &[0; 24],
                &be32(2),
            ],
        );
        let tkhd = atom(
            b"tkhd",
            &[
                &be32(3),
                &zero4,
                &zero4,
                &be32(1),
                &zero4,
                &be32(total),
                &[0; 8],
                &be16(0),
                &be16(0),
                &be16(0),
                &be16(0),
                &matrix_bytes,
                &be32(u32::from(self.width) << 16),
                &be32(u32::from(self.height) << 16),
            ],
        );
        let mdhd = atom(b"mdhd", &[&zero4, &zero4, &zero4, &be32(self.timescale), &be32(total), &be16(0), &be16(0)]);
        let hdlr = |class: &[u8; 4], sub: &[u8; 4]| atom(b"hdlr", &[&zero4, class, sub, &zero4, &zero4, &zero4, &[0]]);
        let vmhd = atom(b"vmhd", &[&be32(1), &be16(0x0040), &[0x80, 0, 0x80, 0, 0x80, 0]]);
        let dinf = atom(b"dinf", &[&atom(b"dref", &[&zero4, &be32(1), &atom(ALIAS, &[&be32(1)])])]);
        let mut compressor = [0u8; 32];
        compressor[0] = 4;
        compressor[1..5].copy_from_slice(b"none");
        let avcc = self.avcc.as_ref().map(|body| atom(b"avcC", &[body])).unwrap_or_default();
        let entry = atom(
            &self.codec,
            &[
                &[0; 6],
                &be16(1),
                &be16(0),
                &be16(0),
                &zero4,
                &zero4,
                &zero4,
                &be16(self.width),
                &be16(self.height),
                &be32(72 << 16),
                &be32(72 << 16),
                &zero4,
                &be16(1),
                &compressor,
                &be16(self.depth),
                &be16(0xFFFF),
                &avcc,
            ],
        );
        // Run-length tables.
        let mut stts = Vec::new();
        let mut runs = 0u32;
        let mut i = 0;
        while i < n {
            let d = self.duration(i);
            let len = (i..n).take_while(|&j| self.duration(j) == d).count();
            stts.extend_from_slice(&[be32(len as u32), be32(d)].concat());
            runs += 1;
            i += len;
        }
        let ctts = self.composition.as_ref().map(|offsets| {
            let version = u8::from(offsets.iter().any(|&o| o < 0));
            let mut body = Vec::new();
            let mut runs = 0u32;
            let mut i = 0;
            while i < n {
                let o = offsets[i];
                let len = (i..n).take_while(|&j| offsets[j] == o).count();
                body.extend_from_slice(&[be32(len as u32), o.to_be_bytes()].concat());
                runs += 1;
                i += len;
            }
            atom(b"ctts", &[&[version, 0, 0, 0], &be32(runs), &body])
        });
        let sizes: Vec<u8> = self.samples.iter().flat_map(|s| be32(s.len() as u32)).collect();
        // Chunks: `per` samples each, laid out one after another from `data_start`.
        let mut offsets = Vec::new();
        let mut at = data_start;
        for chunk in self.samples.chunks(per) {
            offsets.push(at);
            at += chunk.iter().map(|s| s.len() as u64).sum::<u64>();
        }
        let chunk_table = if self.co64 {
            let body: Vec<u8> = offsets.iter().flat_map(|o| o.to_be_bytes()).collect();
            atom(b"co64", &[&zero4, &be32(offsets.len() as u32), &body])
        } else {
            let body: Vec<u8> = offsets.iter().flat_map(|&o| be32(o as u32)).collect();
            atom(b"stco", &[&zero4, &be32(offsets.len() as u32), &body])
        };
        // One run for the full chunks and, when there is a short one, a second.
        let mut stsc = [be32(1), be32(per as u32), be32(1)].concat();
        let mut stsc_runs = 1u32;
        if !n.is_multiple_of(per) {
            stsc.extend_from_slice(&[be32(n.div_ceil(per) as u32), be32((n % per) as u32), be32(1)].concat());
            stsc_runs += 1;
        }
        let stss = self.sync.as_ref().map(|s| {
            let body: Vec<u8> = s.iter().flat_map(|&n| be32(n)).collect();
            atom(b"stss", &[&zero4, &be32(s.len() as u32), &body])
        });
        let stbl = atom(
            b"stbl",
            &[
                &atom(b"stsd", &[&zero4, &be32(1), &entry]),
                &atom(b"stts", &[&zero4, &be32(runs), &stts]),
                &ctts.unwrap_or_default(),
                &atom(b"stsc", &[&zero4, &be32(stsc_runs), &stsc]),
                &atom(b"stsz", &[&zero4, &zero4, &be32(n as u32), &sizes]),
                &chunk_table,
                &stss.unwrap_or_default(),
            ],
        );
        let minf = atom(b"minf", &[&vmhd, &hdlr(b"dhlr", ALIAS), &dinf, &stbl]);
        let mdia = atom(b"mdia", &[&mdhd, &hdlr(b"mhlr", &self.handler), &minf]);
        let mvex = if self.fragmented { atom(b"mvex", &[&atom(b"trex", &[&[0; 24]])]) } else { Vec::new() };
        let edts = self
            .edits
            .as_ref()
            .map(|edits| {
                let body: Vec<u8> = edits
                    .iter()
                    .flat_map(|e| {
                        let mut v = Vec::new();
                        if self.edits_v1 {
                            v.extend_from_slice(&e.duration.to_be_bytes());
                            v.extend_from_slice(&e.media_time.to_be_bytes());
                        } else {
                            v.extend_from_slice(&be32(e.duration as u32));
                            v.extend_from_slice(&(e.media_time as i32).to_be_bytes());
                        }
                        v.extend_from_slice(&e.rate.to_be_bytes());
                        v
                    })
                    .collect();
                let version = [u8::from(self.edits_v1), 0, 0, 0];
                atom(b"edts", &[&atom(b"elst", &[&version, &be32(edits.len() as u32), &body])])
            })
            .unwrap_or_default();
        atom(b"moov", &[&mvhd, &atom(TRACK, &[&tkhd, &edts, &mdia]), &mvex])
    }

    /// The file's bytes.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let ftyp = atom(b"ftyp", &[b"isom", &be32(0), b"isom"]);
        let media: Vec<u8> = self.samples.concat();
        let mdat = atom(b"mdat", &[&media]);
        // The size of `moov` doesn't depend on the offsets in it.
        let moov_len = self.moov(0).len() as u64;
        if self.moov_first {
            let start = ftyp.len() as u64 + moov_len + 8;
            [ftyp, self.moov(start), mdat].concat()
        } else {
            let start = ftyp.len() as u64 + 8;
            [ftyp, mdat, self.moov(start)].concat()
        }
    }

    /// Writes the file under `/tmp` and returns it, removed when dropped. Each call has a file of
    /// its own: tests run on parallel threads of one process.
    pub(crate) fn write(&self, name: &str) -> Clip {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let clip =
            Clip(std::env::temp_dir().join(format!("simee-{name}-{}-{}.mp4", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        std::fs::write(&clip.0, self.bytes()).expect("write the movie");
        clip
    }
}

/// A movie file a test wrote, removed when dropped.
pub(crate) struct Clip(pub PathBuf);

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
