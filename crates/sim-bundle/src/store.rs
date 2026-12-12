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
use crate::{
    CHUNK_SIZE, COMPRESSION, Contents, Error, Extracted, FORMAT, MANIFEST, Manifest, Options, Origin, Reader, Result, Sink, Source,
    Summary, TarReader, TarWriter, Targets, beneath, is_archive, is_zero, origins, plan_file, read_at, safe_path,
};

/// The BLAKE3 of `data`, as the manifest writes it.
pub fn hash(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// The BLAKE3 of the file at `path`, read in 1 MiB pieces (a 4.4 GB system image: ~3 s).
pub fn hash_file(path: &Path) -> Result<String> {
    let f = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    let mut h = blake3::Hasher::new();
    h.update_reader(std::io::BufReader::with_capacity(1 << 20, f)).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    Ok(h.finalize().to_hex().to_string())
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

/// A file's holes, asked about range by range at offsets that never go back.
pub(crate) struct Holes {
    pub(crate) data: Option<Vec<(u64, u64)>>,
    pub(crate) at: usize,
}

impl Holes {
    pub(crate) fn of(f: &fs::File, len: u64) -> Holes {
        Holes { data: data_ranges(f, len), at: 0 }
    }

    /// Whether `[offset, offset + len)` lies wholly in a hole. Offsets must not decrease from
    /// one call to the next.
    pub(crate) fn is_hole(&mut self, offset: u64, len: u64) -> bool {
        let Some(data) = &self.data else { return false };
        while data.get(self.at).is_some_and(|&(_, end)| end <= offset) {
            self.at += 1;
        }
        data.get(self.at).is_none_or(|&(start, _)| start >= offset + len)
    }
}

/// One side of [`plan_disk_against`]: a file read chunk by chunk, its holes unread, hashed whole.
struct Side {
    file: fs::File,
    path: PathBuf,
    size: u64,
    holes: Holes,
    whole: blake3::Hasher,
    buf: Vec<u8>,
}

impl Side {
    fn open(path: &Path, chunk_size: u64) -> Result<Side> {
        let file = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
        let size = file.metadata().map_err(|e| Error::Io(path.to_path_buf(), e))?.len();
        let holes = Holes::of(&file, size);
        Ok(Side { file, path: path.to_path_buf(), size, holes, whole: blake3::Hasher::new(), buf: vec![0; chunk_size as usize] })
    }

    /// The chunk at `offset` (shorter at the end, empty past it), hashed into the whole, and
    /// whether it lies in a hole (then it is zeros, unread).
    fn chunk<'a>(&'a mut self, offset: u64, zeros: &'a [u8]) -> Result<(&'a [u8], bool)> {
        let want = self.size.saturating_sub(offset).min(self.buf.len() as u64) as usize;
        if want > 0 && self.holes.is_hole(offset, want as u64) {
            self.whole.update(&zeros[..want]);
            return Ok((&zeros[..want], true));
        }
        if read_at(&self.file, &self.path, &mut self.buf[..want], offset)? != want {
            return Err(Error::Changed(self.path.display().to_string()));
        }
        self.whole.update(&self.buf[..want]);
        Ok((&self.buf[..want], false))
    }
}

/// Cuts disk `path` (the host file `file`) into extents, hashing each chunk and the whole disk:
/// holes and all-zero chunks become zero extents (holes unread), and, with a `base` (what the
/// manifest says of it and its host file), every other chunk that equals the base's same range
/// becomes `from_base`. Runs of zeros and of base ranges coalesce. The base is read whole for
/// its hash; the disk records it (`blake3`, `size` filled in) only if some extent is from it.
pub(crate) fn plan_disk_against(path: &str, file: &Path, base: Option<(&Base, &Path)>, chunk_size: u64) -> Result<Disk> {
    let mut disk = Side::open(file, chunk_size)?;
    let mut base = base.map(|(b, p)| Side::open(p, chunk_size).map(|s| (b, s))).transpose()?;
    let zeros = vec![0u8; chunk_size as usize];
    let end = disk.size.max(base.as_ref().map_or(0, |(_, s)| s.size));
    let mut extents: Vec<Extent> = Vec::new();
    let mut offset = 0;
    while offset < end {
        let (data, hole) = disk.chunk(offset, &zeros)?;
        let same = match &mut base {
            Some((_, b)) => {
                let (old, _) = b.chunk(offset, &zeros)?;
                !data.is_empty() && old == data
            }
            None => false,
        };
        let len = data.len() as u64;
        if len > 0 {
            let zero = hole || is_zero(data);
            match extents.last_mut() {
                Some(last) if zero && last.zero => last.len += len,
                _ if zero => extents.push(Extent::zero(offset, len)),
                Some(last) if same && last.from_base => last.len += len,
                _ if same => extents.push(Extent { offset, len, hash: None, zero: false, from_base: true }),
                _ => extents.push(Extent::chunk(offset, len, crate::hash(data))),
            }
        }
        offset += chunk_size;
    }
    let used = extents.iter().any(|e| e.from_base);
    let base = base.filter(|_| used).map(|(b, s)| Base { blake3: s.whole.finalize().to_hex().to_string(), size: s.size, ..b.clone() });
    Ok(Disk { path: path.to_owned(), size: disk.size, blake3: disk.whole.finalize().to_hex().to_string(), base, extents })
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
        manifest.disks = contents
            .disks
            .iter()
            .map(|(p, f)| {
                let base = bases.iter().find(|(d, ..)| d == p).map(|(_, b, file)| (b, file.as_path()));
                plan_disk_against(p, f, base, CHUNK_SIZE)
            })
            .collect::<Result<_>>()?;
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
        match write_chunks(&manifest, contents, to, &partial, opts, &mut summary) {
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
/// will be, compressing on `opts.threads`; each chunk read back from its disk is checked against
/// the plan. Returns the bundle's size.
fn write_chunks(manifest: &Manifest, contents: &Contents, to: &Path, partial: &Path, opts: &Options, summary: &mut Summary) -> Result<u64> {
    let mut sink = if is_archive(to) {
        let f = fs::File::create_new(partial).map_err(|e| Error::Io(partial.to_path_buf(), e))?;
        let mut w = TarWriter::new(BufWriter::with_capacity(1 << 20, f));
        w.entry(MANIFEST, &manifest.to_json())?;
        Sink::Tar(w)
    } else {
        fs::create_dir(partial).map_err(|e| Error::Io(partial.to_path_buf(), e))?;
        Sink::Dir(ChunkStore::new(partial))
    };
    // One disk open at a time, as `export` does: the origins come disk by disk, in order.
    let mut open: Option<(usize, fs::File)> = None;
    let threads = match opts.threads {
        0 => std::thread::available_parallelism().map_or(4, |n| n.get()).min(8),
        n => n,
    };
    for batch in origins(manifest).chunks(threads * 2) {
        let mut raw = Vec::with_capacity(batch.len());
        for (h, origin) in batch {
            let data = match *origin {
                Origin::Disk { disk, offset, len } => {
                    let mut buf = vec![0u8; len as usize];
                    let path = &contents.disks[disk].1;
                    let f = match &mut open {
                        Some((at, f)) if *at == disk => &*f,
                        slot => {
                            *slot = None;
                            &slot.insert((disk, fs::File::open(path).map_err(|e| Error::Io(path.clone(), e))?)).1
                        }
                    };
                    if read_at(f, path, &mut buf, offset)? != buf.len() || hash(&buf) != *h {
                        return Err(Error::Changed(path.display().to_string()));
                    }
                    buf
                }
                Origin::File { file, offset, len } => contents.files[file].1[offset as usize..(offset + len) as usize].to_vec(),
            };
            raw.push(data);
        }
        let packed: Vec<Vec<u8>> = std::thread::scope(|s| {
            let per = raw.len().div_ceil(threads).max(1);
            let handles: Vec<_> =
                raw.chunks(per).map(|group| s.spawn(move || group.iter().map(|d| compress(d)).collect::<Vec<_>>())).collect();
            handles
                .into_iter()
                .map(|h| h.join().map_err(|_| Error::Unsupported("a compression thread panicked".into())))
                .collect::<Result<Vec<_>>>()
        })?
        .into_iter()
        .flatten()
        .collect();
        for (((h, _), data), z) in batch.iter().zip(&raw).zip(packed) {
            summary.unique_bytes += data.len() as u64;
            summary.unique_chunks += 1;
            summary.compressed_bytes += z.len() as u64;
            sink.put(h, &z)?;
        }
    }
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
    holes: &mut Holes,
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
                let mut holes = Holes::of(&base, d.base.as_ref().map_or(0, |b| b.size));
                let (path, to) = targets.get(t)?;
                for e in d.extents.iter().filter(|e| e.from_base) {
                    copy_base_range(&base, file, &mut holes, to, &path, e, &mut buf)?;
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
        match self.source {
            Source::Dir(root) => {
                let store = ChunkStore::new(&root);
                for h in m.chunk_hashes() {
                    let data = store.get(h, m.chunk_size)?;
                    place(h, &data, &mut places)?;
                }
            }
            Source::Tar(mut tar) => {
                let max = max_compressed(m.chunk_size);
                while let Some((name, z)) = tar.next_entry(max)? {
                    let h = parse_chunk_name(&name).ok_or_else(|| Error::Tar(format!("unexpected entry `{name}`")))?;
                    let data = decompress_verified(h, &z, m.chunk_size)?;
                    place(h, &data, &mut places)?;
                }
            }
        }
        if let Some(first) = places.keys().next() {
            return Err(Error::Missing { first: first.clone(), count: places.len() });
        }
        let wholes = m.disks.iter().map(|d| (&d.path, &d.blake3)).chain(m.files.iter().map(|f| (&f.path, &f.blake3)));
        for (t, (name, want)) in wholes.enumerate() {
            let (path, f) = targets.take(t)?;
            let mut h = blake3::Hasher::new();
            let mut r = BufReader::with_capacity(1 << 20, f);
            std::io::Seek::rewind(&mut r).map_err(|e| Error::Io(path.clone(), e))?;
            h.update_reader(&mut r).map_err(|e| Error::Io(path.clone(), e))?;
            if h.finalize().to_hex().as_str() != want.as_str() {
                return Err(Error::Hash(name.clone()));
            }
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
