//! The content-addressed chunk store: `chunks/<aa>/<blake3>`, each chunk one LZ4 block of the
//! data whose BLAKE3 names it. Identical data is stored once, and a reader checks every chunk
//! against its name.

//!
//! Also here: deltas against a base disk and hole detection (#171). A disk exported against a
//! base records each chunk that equals the base's same range as `from_base` (stored nowhere; the
//! receiver copies it from its own base, checked by length and hash first), and the ranges a file
//! system reports as holes are taken as zeros without being read.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sim_core::hostfs::{FileExt, allocated_bytes};

use crate::manifest::{Base, Disk, Extent};
use crate::threads::{self, Kept};
use crate::{
    CHUNK_SIZE, COMPRESSION, Contents, Error, Extracted, FORMAT, MANIFEST, Manifest, Options, Origin, Reader, Result, Sink, Source,
    Summary, TarReader, TarWriter, Targets, beneath, is_archive, is_zero, origins, plan_file, read_at, safe_path,
};

/// The BLAKE3 of `data`, as the manifest writes it.
pub fn hash(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// The BLAKE3 of the file at `path`, read in 1 MiB pieces on up to 8 threads.
pub fn hash_file(path: &Path) -> Result<String> {
    let io = |e| Error::Io(path.to_path_buf(), e);
    let size = fs::File::open(path).and_then(|f| f.metadata()).map_err(io)?.len();
    let hashes = threads::hash_files(&[size], threads::count(0), |_| Ok((path.to_path_buf(), fs::File::open(path).map_err(io)?)))?;
    Ok(hashes.concat())
}

/// The most a chunk of `len` bytes takes compressed (LZ4's bound for data that doesn't compress).
pub fn max_compressed(len: u64) -> u64 {
    lz4_flex::block::get_maximum_output_size(len as usize) as u64
}

/// `data` as one LZ4 block (no size header: the manifest gives each chunk's length).
pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; max_compressed(data.len() as u64) as usize];
    // The buffer is LZ4's own bound for this input, so the block always fits.
    let n = lz4_flex::block::compress_into(data, &mut out).unwrap_or(0);
    out.truncate(n);
    out
}

/// Decompresses chunk `hash` into at most `max` bytes (a block that would decompress past it is
/// refused) and checks it is what its name says.
pub fn decompress_verified(hash_hex: &str, compressed: &[u8], max: u64) -> Result<Vec<u8>> {
    let mut data = vec![0u8; max as usize];
    let n = lz4_flex::block::decompress_into(compressed, &mut data).map_err(|_| Error::ChunkHash(hash_hex.to_owned()))?;
    data.truncate(n);
    if hash(&data) != hash_hex {
        return Err(Error::ChunkHash(hash_hex.to_owned()));
    }
    Ok(data)
}

/// Reads bundle file `path` whole: a regular file (not a symlink, a device or a FIFO) of at most
/// `limit` bytes, so a directory bundle can't make a reader follow a link to `/dev/zero`.
pub fn read_regular(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    if !meta.file_type().is_file() {
        return Err(Error::Unsupported(format!("{} isn't a regular file", path.display())));
    }
    if meta.len() > limit {
        return Err(Error::Unsupported(format!("{} is {} bytes, more than {limit}", path.display(), meta.len())));
    }
    let f = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    let mut v = Vec::with_capacity(meta.len() as usize);
    f.take(limit + 1).read_to_end(&mut v).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    if v.len() as u64 > limit {
        return Err(Error::Unsupported(format!("{} grew past {limit} bytes", path.display())));
    }
    Ok(v)
}

/// The name a chunk has in a bundle: `chunks/<first two hex digits>/<hash>`.
pub fn chunk_name(hash: &str) -> String {
    format!("chunks/{}/{hash}", &hash[..2])
}

/// The hash a bundle entry named like [`chunk_name`] holds, if it is named so.
pub fn parse_chunk_name(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("chunks/")?;
    let (dir, hash) = rest.split_once('/')?;
    (crate::manifest::is_hash(hash) && dir == &hash[..2]).then_some(hash)
}

/// A bundle directory's chunks.
pub struct ChunkStore {
    root: PathBuf,
}

impl ChunkStore {
    /// The store of the bundle directory `root` (its `chunks/`).
    pub fn new(root: &Path) -> ChunkStore {
        ChunkStore { root: root.to_path_buf() }
    }

    pub fn path(&self, hash: &str) -> PathBuf {
        self.root.join(chunk_name(hash))
    }

    pub fn has(&self, hash: &str) -> bool {
        self.path(hash).is_file()
    }

    /// Stores `compressed` as chunk `hash` unless the store has it; whether it was new. Written
    /// beside and renamed, so a chunk file is whole or absent.
    pub fn put(&self, hash: &str, compressed: &[u8]) -> Result<bool> {
        let path = self.path(hash);
        if path.is_file() {
            return Ok(false);
        }
        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir).map_err(|e| Error::Io(dir.to_path_buf(), e))?;
        let tmp = dir.join(format!(".{hash}.partial"));
        fs::write(&tmp, compressed).map_err(|e| Error::Io(tmp.clone(), e))?;
        fs::rename(&tmp, &path).map_err(|e| Error::Io(path.clone(), e))?;
        Ok(true)
    }

    /// Chunk `hash`, decompressed (at most `max` bytes) and checked against its name.
    pub fn get(&self, hash: &str, max: u64) -> Result<Vec<u8>> {
        let path = self.path(hash);
        let compressed = match read_regular(&path, max_compressed(max)) {
            Err(Error::Io(_, e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::Missing { first: hash.to_owned(), count: 1 });
            }
            r => r?,
        };
        decompress_verified(hash, &compressed, max)
    }
}

/// The ranges of `f` (`len` bytes long) that hold data, as `SEEK_DATA`/`SEEK_HOLE` report them;
/// the rest is holes, which read as zeros. None where the host or file system can't say (then
/// every byte is read). A range reported as data may still be zeros: callers check.
#[cfg(any(target_vendor = "apple", target_os = "linux"))]
pub(crate) fn data_ranges(f: &fs::File, len: u64) -> Option<Vec<(u64, u64)>> {
    use rustix::fs::{SeekFrom, seek};
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < len {
        let start = match seek(f, SeekFrom::Data(pos)) {
            Ok(d) => d,
            // No data from `pos` on.
            Err(rustix::io::Errno::NXIO) => break,
            Err(_) => return None,
        };
        if start >= len {
            break;
        }
        let end = seek(f, SeekFrom::Hole(start)).ok()?.min(len);
        if end <= start {
            return None;
        }
        out.push((start, end));
        pos = end;
    }
    Some(out)
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
pub(crate) fn data_ranges(_: &fs::File, _: u64) -> Option<Vec<(u64, u64)>> {
    None
}

/// Where a file's data is, for telling its holes.
pub(crate) struct Holes(pub(crate) Option<Vec<(u64, u64)>>);

impl Holes {
    pub(crate) fn of(f: &fs::File, len: u64) -> Holes {
        Holes(data_ranges(f, len))
    }

    /// Whether `[offset, offset + len)` lies wholly in a hole.
    pub(crate) fn is_hole(&self, offset: u64, len: u64) -> bool {
        let Some(data) = &self.0 else { return false };
        let next = data.partition_point(|&(_, end)| end <= offset);
        data.get(next).is_none_or(|&(start, _)| start >= offset + len)
    }
}

/// One side of a disk's plan, the disk or its base: how long the file is and where its holes are.
struct Side {
    size: u64,
    holes: Holes,
}

impl Side {
    fn of(path: &Path) -> Result<Side> {
        let file = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
        let size = file.metadata().map_err(|e| Error::Io(path.to_path_buf(), e))?.len();
        Ok(Side { size, holes: Holes::of(&file, size) })
    }
}

/// One thread's view of the disks, or of their bases: the file it last read and a chunk of it.
#[derive(Default)]
struct Window {
    file: Kept<fs::File>,
    buf: Vec<u8>,
}

impl Window {
    /// The chunk at `offset` of file `i` at `path` (shorter at the end, empty past it), and
    /// whether it lies in a hole (then it is zeros, unread).
    fn chunk<'a>(&'a mut self, i: usize, path: &Path, side: &Side, offset: u64, zeros: &'a [u8]) -> Result<(&'a [u8], bool)> {
        let want = side.size.saturating_sub(offset).min(zeros.len() as u64) as usize;
        if want > 0 && side.holes.is_hole(offset, want as u64) {
            return Ok((&zeros[..want], true));
        }
        if self.buf.len() < want {
            self.buf.resize(want, 0);
        }
        let file = self.file.get(i, || fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e)))?;
        if read_at(file, path, &mut self.buf[..want], offset)? != want {
            return Err(Error::Changed(path.display().to_string()));
        }
        Ok((&self.buf[..want], false))
    }
}

/// A disk to plan: its path in the bundle, its host file, and what it is a delta against (what
/// the manifest says of the base, and the base's host file).
pub(crate) struct ToPlan<'a> {
    pub(crate) path: &'a str,
    pub(crate) file: &'a Path,
    pub(crate) base: Option<(&'a Base, &'a Path)>,
}

/// What a chunk of a disk turned out to be.
enum Cut {
    Zero,
    FromBase,
    Data(String),
}

/// Cuts each disk into extents on up to `threads` threads, hashing each chunk and the whole disk:
/// holes and all-zero chunks become zero extents (holes unread), and, with a base, every other
/// chunk that equals the base's same range becomes `from_base`. Runs of zeros and of base ranges
/// coalesce. The base is read whole for its hash; the disk records it (`blake3`, `size` filled in)
/// only if some extent is from it. `chunk_size` is a power of two, 1 KiB or more.
pub(crate) fn plan_disks(disks: &[ToPlan], chunk_size: u64, threads: usize) -> Result<Vec<Disk>> {
    let sides = threads::map(
        disks.len(),
        threads,
        || (),
        |(), i| Ok((Side::of(disks[i].file)?, disks[i].base.map(|(_, file)| Side::of(file)).transpose()?)),
    )?;
    let ends: Vec<u64> = sides.iter().map(|(disk, base)| disk.size.max(base.as_ref().map_or(0, |b| b.size))).collect();
    let zeros = vec![0u8; chunk_size as usize];
    // Each chunk's length, what it is, and its part of the disk's hash (None past the disk's
    // end), then its part of the base's hash.
    let cut = threads::pieces(&ends, chunk_size, threads, <(Window, Window)>::default, |(window, base_window), i, offset| {
        let (plan, (disk, base)) = (&disks[i], &sides[i]);
        let (data, hole) = window.chunk(i, plan.file, disk, offset, &zeros)?;
        let old = match (plan.base, base) {
            (Some((_, file)), Some(side)) => Some((base_window.chunk(i, file, side, offset, &zeros)?.0, side.size)),
            _ => None,
        };
        let piece = (!data.is_empty()).then(|| {
            let cut = if hole || is_zero(data) {
                Cut::Zero
            } else if old.is_some_and(|(old, _)| old == data) {
                Cut::FromBase
            } else {
                Cut::Data(hash(data))
            };
            (data.len() as u64, cut, threads::part(data, offset, disk.size))
        });
        Ok((piece, old.filter(|(old, _)| !old.is_empty()).map(|(old, size)| threads::part(old, offset, size))))
    })?;
    let plans = disks.iter().zip(sides).zip(cut).map(|((plan, (disk, base)), pieces)| {
        let (mut extents, mut offset): (Vec<Extent>, _) = (Vec::new(), 0);
        let (mut parts, mut base_parts) = (Vec::new(), Vec::new());
        for (piece, base_part) in pieces {
            base_parts.extend(base_part);
            let Some((len, cut, part)) = piece else { continue };
            parts.push(part);
            match (cut, extents.last_mut()) {
                (Cut::Zero, Some(last)) if last.zero => last.len += len,
                (Cut::Zero, _) => extents.push(Extent::zero(offset, len)),
                (Cut::FromBase, Some(last)) if last.from_base => last.len += len,
                (Cut::FromBase, _) => extents.push(Extent { offset, len, hash: None, zero: false, from_base: true }),
                (Cut::Data(h), _) => extents.push(Extent::chunk(offset, len, h)),
            }
            offset += len;
        }
        let used = extents.iter().any(|e| e.from_base);
        let base = plan.base.zip(base).filter(|_| used);
        let base = base.map(|((b, _), side)| Base { blake3: threads::whole(&base_parts), size: side.size, ..b.clone() });
        Disk { path: plan.path.to_owned(), size: disk.size, blake3: threads::whole(&parts), base, extents }
    });
    Ok(plans.collect())
}

impl Manifest {
    /// [`crate::export`] with bases: each `(disk path, base, host file)` names the disk a disk of
    /// `contents` is exported against (#171), whose `blake3` and `size` are filled in here. A
    /// disk's chunks that equal its base's same range are `from_base` and never stored; a disk
    /// that shares no chunk with its base records none, so the bundle needs no base for it.
    /// Holes in every disk are found without reading them where the file system can say.
    pub fn export_against(
        self,
        contents: &Contents,
        bases: &[(String, Base, PathBuf)],
        to: &Path,
        opts: &Options,
    ) -> Result<(Manifest, Summary)> {
        let mut manifest = self;
        let start = Instant::now();
        if to.exists() {
            return Err(Error::Exists(to.to_path_buf()));
        }
        if let Some((p, ..)) = bases.iter().find(|(p, ..)| !contents.disks.iter().any(|(d, _)| d == p)) {
            return Err(Error::Manifest(format!("a base for `{p}`, which isn't a disk of the bundle")));
        }
        manifest.format = FORMAT;
        manifest.links = opts.links.clone();
        manifest.chunk_size = CHUNK_SIZE;
        manifest.compression = COMPRESSION.to_owned();
        let threads = threads::count(opts.threads);
        let disks: Vec<ToPlan> = contents
            .disks
            .iter()
            .map(|(path, file)| ToPlan {
                path,
                file,
                base: bases.iter().find(|(d, ..)| d == path).map(|(_, base, file)| (base, file.as_path())),
            })
            .collect();
        manifest.disks = plan_disks(&disks, CHUNK_SIZE, threads)?;
        manifest.files = contents.files.iter().map(|(p, d)| plan_file(p, d, CHUNK_SIZE)).collect();
        manifest.validate()?;
        let mut summary = Summary { form: if is_archive(to) { "tar" } else { "dir" }.into(), ..Summary::default() };
        for ((_, file), d) in contents.disks.iter().zip(&manifest.disks) {
            summary.disk_bytes += d.size;
            summary.allocated_bytes += fs::metadata(file).map(|m| allocated_bytes(&m)).unwrap_or(0);
            for e in &d.extents {
                if e.zero {
                    summary.zero_bytes += e.len;
                } else if e.hash.is_some() {
                    summary.data_bytes += e.len;
                    summary.chunks += 1;
                }
            }
        }
        for f in &manifest.files {
            summary.data_bytes += f.size;
            summary.chunks += f.chunks.len() as u64;
        }
        let partial = to.with_file_name(format!(".{}.partial", to.file_name().and_then(|n| n.to_str()).unwrap_or("bundle")));
        match write_chunks(&manifest, contents, to, &partial, threads, &mut summary) {
            Ok(bytes) => {
                fs::rename(&partial, to).map_err(|e| Error::Io(to.to_path_buf(), e))?;
                summary.bundle_bytes = bytes;
                summary.seconds = (start.elapsed().as_secs_f64() * 100.0).round() / 100.0;
                Ok((manifest, summary))
            }
            Err(e) => {
                let _ = if partial.is_dir() { fs::remove_dir_all(&partial) } else { fs::remove_file(&partial) };
                Err(e)
            }
        }
    }
}

/// Writes `manifest`'s distinct stored chunks (and the manifest) into `partial`, the bundle `to`
/// will be, reading and compressing on `threads` threads while another writes; each chunk read
/// back from its disk is checked against the plan. Returns the bundle's size.
fn write_chunks(manifest: &Manifest, contents: &Contents, to: &Path, partial: &Path, threads: usize, summary: &mut Summary) -> Result<u64> {
    let mut sink = if is_archive(to) {
        let f = fs::File::create_new(partial).map_err(|e| Error::Io(partial.to_path_buf(), e))?;
        let mut w = TarWriter::new(BufWriter::with_capacity(1 << 20, f));
        w.entry(MANIFEST, &manifest.to_json())?;
        Sink::Tar(w)
    } else {
        fs::create_dir(partial).map_err(|e| Error::Io(partial.to_path_buf(), e))?;
        Sink::Dir(ChunkStore::new(partial))
    };
    // The bundle's chunk at `origin`, checked against the plan's hash of it, and compressed.
    let pack = |(kept, buf): &mut (Kept<fs::File>, Vec<u8>), want: &str, origin: &Origin| match *origin {
        Origin::Disk { disk, offset, len } => {
            let path = &contents.disks[disk].1;
            let file = kept.get(disk, || fs::File::open(path).map_err(|e| Error::Io(path.clone(), e)))?;
            buf.resize(len as usize, 0);
            if read_at(file, path, buf, offset)? != buf.len() || hash(buf) != want {
                return Err(Error::Changed(path.display().to_string()));
            }
            Ok(compress(buf))
        }
        Origin::File { file, offset, len } => Ok(compress(&contents.files[file].1[offset as usize..(offset + len) as usize])),
    };
    let all = origins(manifest);
    let sink = std::thread::scope(|s| {
        // One batch waits while another is written and a third is made.
        let (tx, rx) = std::sync::mpsc::sync_channel::<(&[(String, Origin)], Vec<Vec<u8>>)>(1);
        let writer = s.spawn(move || -> Result<Sink> {
            for (batch, packed) in rx {
                for ((h, _), z) in batch.iter().zip(&packed) {
                    sink.put(h, z)?;
                }
            }
            Ok(sink)
        });
        let mut made = Ok(());
        for batch in all.chunks(threads * 2) {
            match threads::map(batch.len(), threads, Default::default, |state, i| pack(state, &batch[i].0, &batch[i].1)) {
                Ok(packed) => {
                    for ((_, origin), z) in batch.iter().zip(&packed) {
                        let (Origin::Disk { len, .. } | Origin::File { len, .. }) = *origin;
                        summary.unique_bytes += len;
                        summary.unique_chunks += 1;
                        summary.compressed_bytes += z.len() as u64;
                    }
                    // The writer is gone only when it failed, and its error is the one returned.
                    if tx.send((batch, packed)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    made = Err(e);
                    break;
                }
            }
        }
        drop(tx);
        let sink = writer.join().unwrap_or_else(|p| std::panic::resume_unwind(p))?;
        made.map(|()| sink)
    })?;
    Ok(match sink {
        Sink::Tar(w) => {
            let written = w.written() + 1024;
            w.finish()?;
            written
        }
        Sink::Dir(_) => {
            let json = manifest.to_json();
            let path = partial.join(MANIFEST);
            fs::write(&path, &json).map_err(|e| Error::Io(path, e))?;
            summary.compressed_bytes + json.len() as u64
        }
    })
}

/// Copies `extent`'s range of `base` into `to` at the same offset, a chunk at a time, leaving
/// zeros (the base's holes and its all-zero chunks) as holes in `to`, which is new and empty.
fn copy_base_range(
    base: &fs::File,
    base_path: &Path,
    holes: &Holes,
    to: &fs::File,
    to_path: &Path,
    extent: &Extent,
    buf: &mut [u8],
) -> Result<()> {
    let end = extent.offset + extent.len;
    let mut at = extent.offset;
    while at < end {
        let n = (end - at).min(buf.len() as u64) as usize;
        if !holes.is_hole(at, n as u64) {
            if read_at(base, base_path, &mut buf[..n], at)? != n {
                return Err(Error::Changed(base_path.display().to_string()));
            }
            if !is_zero(&buf[..n]) {
                to.write_all_at(&buf[..n], at).map_err(|e| Error::Io(to_path.to_path_buf(), e))?;
            }
        }
        at += n as u64;
    }
    Ok(())
}

impl Reader {
    /// [`Reader::open`] for a caller that can supply bases: a bundle with base deltas (#171) is
    /// opened too, for [`Reader::extract_with_bases`].
    pub fn open_with_deltas(path: &Path) -> Result<Reader> {
        let (manifest, source) = if path.is_dir() {
            let bytes = read_regular(&path.join(MANIFEST), crate::MAX_MANIFEST)?;
            (Manifest::parse(&bytes)?, Source::Dir(path.to_path_buf()))
        } else {
            let f = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
            let mut tar = TarReader::new(BufReader::with_capacity(1 << 20, f));
            match tar.next_entry(crate::MAX_MANIFEST)? {
                Some((name, bytes)) if name == MANIFEST => (Manifest::parse(&bytes)?, Source::Tar(tar)),
                Some((name, _)) => return Err(Error::Tar(format!("the first entry is `{name}`, not {MANIFEST}"))),
                None => return Err(Error::Tar("the archive is empty".into())),
            }
        };
        Ok(Reader { manifest, source })
    }

    /// [`Reader::extract`] with bases: `bases` gives, by disk path, the host file of each base
    /// the manifest names. Each is checked against its length and hash before anything is
    /// written ([`Error::Refused`] when one is missing or differs), and a disk's `from_base`
    /// ranges are copied from it (its zeros left as holes) before the disk's chunks arrive.
    /// Everything else is as [`Reader::extract`]: every chunk and every disk's whole hash checked,
    /// nothing written through a symlink under `dest`.
    pub fn extract_with_bases(self, dest: &Path, bases: &[(String, PathBuf)]) -> Result<Extracted> {
        let start = Instant::now();
        let m = self.manifest;
        let mut base_files = BTreeMap::new();
        for d in &m.disks {
            let Some(b) = &d.base else { continue };
            let Some((_, file)) = bases.iter().find(|(p, _)| *p == d.path) else {
                return Err(Error::Refused(format!(
                    "{} is a delta against {} `{}`, and no copy of it was given",
                    d.path, b.kind, b.identity
                )));
            };
            let len = fs::metadata(file).map_err(|e| Error::Io(file.clone(), e))?.len();
            if len != b.size || hash_file(file)? != b.blake3 {
                return Err(Error::Refused(format!(
                    "{} is a delta against {} `{}`, and {} isn't that disk (its length or hash differs)",
                    d.path,
                    b.kind,
                    b.identity,
                    file.display()
                )));
            }
            base_files.insert(d.path.as_str(), file);
        }
        let root = beneath::Beneath::new(dest)?;
        let need = m.stored_bytes();
        if let Some(free) = root.free_bytes()
            && need > free
        {
            return Err(Error::Refused(format!(
                "the bundle holds {need} bytes of data and {} has {free} free; free some space and import again",
                dest.display()
            )));
        }
        let mut targets = Targets { root: &root, paths: Vec::new(), open: VecDeque::new() };
        let mut places: BTreeMap<String, Vec<(usize, u64, u64)>> = BTreeMap::new();
        let mut buf = vec![0u8; m.chunk_size as usize];
        for d in &m.disks {
            if !safe_path(&d.path) {
                return Err(Error::Path(d.path.clone()));
            }
            let t = targets.create(&d.path, d.size)?;
            if let Some(file) = base_files.get(d.path.as_str()) {
                let base = fs::File::open(file).map_err(|e| Error::Io(file.to_path_buf(), e))?;
                let holes = Holes::of(&base, d.base.as_ref().map_or(0, |b| b.size));
                let (path, to) = targets.get(t)?;
                for e in d.extents.iter().filter(|e| e.from_base) {
                    copy_base_range(&base, file, &holes, to, &path, e, &mut buf)?;
                }
            }
            for e in &d.extents {
                if let Some(h) = &e.hash {
                    places.entry(h.clone()).or_default().push((t, e.offset, e.len));
                }
            }
        }
        for f in &m.files {
            if !safe_path(&f.path) {
                return Err(Error::Path(f.path.clone()));
            }
            let t = targets.create(&f.path, f.size)?;
            for (i, h) in f.chunks.iter().enumerate() {
                let offset = i as u64 * m.chunk_size;
                places.entry(h.clone()).or_default().push((t, offset, (f.size - offset).min(m.chunk_size)));
            }
        }
        let mut out = Extracted::default();
        let mut place = |h: &str, data: &[u8], places: &mut BTreeMap<String, Vec<(usize, u64, u64)>>| -> Result<()> {
            let spots = places.remove(h).ok_or_else(|| Error::Tar(format!("chunk {h} isn't in the manifest, or comes twice")))?;
            for (t, offset, len) in spots {
                if len != data.len() as u64 {
                    return Err(Error::ChunkHash(h.to_owned()));
                }
                let (path, f) = targets.get(t)?;
                f.write_all_at(data, offset).map_err(|e| Error::Io(path, e))?;
                out.written_bytes += len;
            }
            out.chunks += 1;
            Ok(())
        };
        // Chunks are decompressed and checked a batch at a time, then written in order.
        let threads = threads::count(0);
        let most = threads * 2;
        match self.source {
            Source::Dir(root) => {
                let store = ChunkStore::new(&root);
                for batch in m.chunk_hashes().chunks(most) {
                    let data = threads::map(batch.len(), threads, || (), |(), i| store.get(batch[i], m.chunk_size))?;
                    for (h, data) in batch.iter().zip(&data) {
                        place(h, data, &mut places)?;
                    }
                }
            }
            Source::Tar(mut tar) => {
                // A chunk that doesn't compress is a little larger than itself.
                let max = max_compressed(m.chunk_size);
                let mut batch = Vec::with_capacity(most);
                loop {
                    batch.clear();
                    while batch.len() < most
                        && let Some((name, z)) = tar.next_entry(max)?
                    {
                        let h = parse_chunk_name(&name).ok_or_else(|| Error::Tar(format!("unexpected entry `{name}`")))?;
                        batch.push((h.to_owned(), z));
                    }
                    let data =
                        threads::map(batch.len(), threads, || (), |(), i| decompress_verified(&batch[i].0, &batch[i].1, m.chunk_size))?;
                    for ((h, _), data) in batch.iter().zip(&data) {
                        place(h, data, &mut places)?;
                    }
                    if batch.len() < most {
                        break;
                    }
                }
            }
        }
        if let Some(first) = places.keys().next() {
            return Err(Error::Missing { first: first.clone(), count: places.len() });
        }
        drop(targets);
        let disks = m.disks.iter().map(|d| (d.path.as_str(), d.size, &d.blake3));
        let wholes: Vec<_> = disks.chain(m.files.iter().map(|f| (f.path.as_str(), f.size, &f.blake3))).collect();
        let sizes: Vec<u64> = wholes.iter().map(|w| w.1).collect();
        let hashes = threads::hash_files(&sizes, threads, |i| Ok((root.path().join(wholes[i].0), root.open(wholes[i].0)?)))?;
        if let Some(((path, ..), _)) = wholes.iter().zip(&hashes).find(|((_, _, want), got)| want != got) {
            return Err(Error::Hash((*path).to_owned()));
        }
        out.seconds = (start.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_chunks_are_stored_once_and_checked_on_read() {
        let root = std::env::temp_dir().join(format!("sim-bundle-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = ChunkStore::new(&root);
        let data = vec![42u8; 100_000];
        let h = hash(&data);
        let z = compress(&data);
        assert!(z.len() < 1000, "a run compresses");
        // A block that decompresses past what the chunk may hold is refused, not grown into.
        assert!(matches!(decompress_verified(&h, &z, 99_999), Err(Error::ChunkHash(_))));
        assert_eq!(decompress_verified(&h, &z, 100_000).expect("exact"), data);
        assert!(store.put(&h, &z).expect("put"));
        assert!(!store.put(&h, &z).expect("put again"), "already stored");
        assert_eq!(fs::read_dir(root.join("chunks")).expect("chunks").count(), 1);
        assert_eq!(store.path(&h), root.join(format!("chunks/{}/{h}", &h[..2])));
        assert_eq!(parse_chunk_name(&chunk_name(&h)), Some(h.as_str()));
        assert_eq!(parse_chunk_name(&format!("chunks/zz/{h}")), None, "the directory is the hash's prefix");
        assert_eq!(parse_chunk_name("chunks/../x"), None);
        assert_eq!(store.get(&h, 1 << 20).expect("get"), data);
        assert!(store.get(&h, 10).is_err(), "longer than allowed");
        // A chunk whose content isn't what its name says.
        fs::write(store.path(&h), compress(b"other")).expect("overwrite");
        assert!(matches!(store.get(&h, 1 << 20), Err(Error::ChunkHash(_))));
        assert!(matches!(store.get(&hash(b"absent"), 1 << 20), Err(Error::Missing { .. })));
        // A chunk that is a link (to /dev/zero, which would read forever) is refused unread.
        #[cfg(unix)]
        {
            fs::remove_file(store.path(&h)).expect("rm");
            std::os::unix::fs::symlink("/dev/zero", store.path(&h)).expect("symlink");
            assert!(matches!(store.get(&h, 1 << 20), Err(Error::Unsupported(m)) if m.contains("regular file")));
            assert!(read_regular(Path::new("/dev/zero"), 1 << 20).is_err(), "a device");
        }
        let _ = fs::remove_dir_all(root);
    }
}
