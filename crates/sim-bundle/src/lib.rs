//! Portable device bundles (#170).
//!
//! A bundle describes a device with no host path in it: a [`Manifest`] (`manifest.json`) and
//! content-addressed chunks (`chunks/<aa>/<blake3>`, each compressed alone with LZ4). Disk images
//! are cut at fixed [`CHUNK_SIZE`] boundaries; all-zero chunks and holes are recorded as extents
//! and never stored. It is a directory, or the same as one plain uncompressed tar with the
//! manifest first, so an import streams it and checks each chunk as it arrives.
//!
//! Platforms fill in the manifest's identity and say what goes where (`emu-avd` for AVDs); this
//! crate packs, unpacks and verifies: every chunk against its hash, every disk and file against
//! its whole hash, every path (relative, no `..`), and the format's major version.

pub mod app;
pub mod app_ios;
mod apptar;
mod beneath;
pub mod ios;
mod manifest;
mod store;
mod tar;
mod threads;

use sim_core::hostfs::FileExt;
use std::collections::VecDeque;
use std::fs;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

pub use manifest::{
    AndroidImage, Base, CHUNK_SIZE, COLD_BOOT, COMPRESSION, Captures, Device, Disk, Entry, EntryKind, Extent, FORMAT, File, GuestIdentity,
    Identity, IosSimulator, LinkHint, MAX_HINT_BYTES, MAX_LINK_HINTS, MAX_SIZE, MAX_TARGET, Manifest, PeerHint, Secret, ignorable, is_hash,
    safe_path, safe_target,
};
pub use store::{ChunkStore, chunk_name, compress, decompress_verified, hash, hash_file, max_compressed, parse_chunk_name, read_regular};
pub use tar::{TarReader, TarWriter};

/// A bundle directory's manifest file, and a bundle archive's first entry.
pub const MANIFEST: &str = "manifest.json";

/// The largest manifest a reader accepts: a 64 GiB disk in 1 MiB chunks is ~7 MB of JSON.
pub const MAX_MANIFEST: u64 = 32 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bundle format {0} isn't one this simee reads (it reads format {FORMAT}); update simee")]
    Format(u64),
    #[error("bad bundle manifest: {0}")]
    Manifest(String),
    #[error(
        "unsafe path `{0}` in the bundle (absolute, empty, with `.` or `..`, with an ignorable or format code point, or with a colon on Windows)"
    )]
    Path(String),
    #[error("chunk {0} doesn't match its hash")]
    ChunkHash(String),
    #[error("{0} doesn't match its hash in the manifest")]
    Hash(String),
    #[error("the bundle lacks {count} chunk(s) (first: {first})")]
    Missing { first: String, count: usize },
    #[error("bad bundle archive: {0}")]
    Tar(String),
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("reading the bundle: {0}")]
    Read(std::io::Error),
    #[error("writing the bundle: {0}")]
    Write(std::io::Error),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0} changed while it was exported")]
    Changed(String),
    #[error("{0} already exists")]
    Exists(PathBuf),
    /// A device or host that can't take part as asked (running, missing a runtime): why.
    #[error("{0}")]
    Refused(String),
    /// A write that would go through a symlink in the destination (`{0}`, at the bundle path
    /// where the link sits): refused, so an extract never writes outside it.
    #[error("`{0}` is a symlink, and nothing is written through one")]
    ThroughLink(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// How to write a bundle.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Threads that read, hash and compress (0: one per CPU, at most 8).
    pub threads: usize,
    /// The device's links, recorded in the manifest as hints ([`Manifest::links`]).
    pub links: Vec<LinkHint>,
}

/// What goes into a bundle: disk images read from host files, and small files given whole, each
/// at its path in the bundle.
#[derive(Clone, Debug, Default)]
pub struct Contents {
    pub disks: Vec<(String, PathBuf)>,
    pub files: Vec<(String, Vec<u8>)>,
}

/// What an export wrote, in the terms #169 measures: the disks' logical and allocated sizes
/// against the bundle's.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Summary {
    /// `dir` or `tar`.
    pub form: String,
    /// The disks' logical sizes, summed.
    pub disk_bytes: u64,
    /// What the disks take on the host (allocated blocks: holes cost nothing).
    pub allocated_bytes: u64,
    /// Bytes in all-zero chunks and holes, which the bundle records and never stores.
    pub zero_bytes: u64,
    /// Bytes in stored chunks, each time a disk or file refers to one.
    pub data_bytes: u64,
    /// Bytes in distinct chunks, uncompressed.
    pub unique_bytes: u64,
    pub chunks: u64,
    pub unique_chunks: u64,
    /// Bytes of compressed chunks the bundle holds.
    pub compressed_bytes: u64,
    /// The whole bundle: the archive, or the directory's manifest and chunk files.
    pub bundle_bytes: u64,
    pub seconds: f64,
}

/// Where one stored chunk's data is first found while exporting.
#[derive(Clone, Copy)]
enum Origin {
    Disk { disk: usize, offset: u64, len: u64 },
    File { file: usize, offset: u64, len: u64 },
}

fn is_zero(buf: &[u8]) -> bool {
    let (words, rest) = buf.as_chunks::<64>();
    words.iter().all(|w| w.iter().fold(0, |a, &b| a | b) == 0) && rest.iter().all(|&b| b == 0)
}

/// Reads `buf.len()` bytes at `offset`, or fewer at the end of the file.
fn read_at(f: &fs::File, path: &Path, buf: &mut [u8], offset: u64) -> Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match f.read_at(&mut buf[got..], offset + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::Io(path.to_path_buf(), e)),
        }
    }
    Ok(got)
}

fn plan_file(path: &str, data: &[u8], chunk_size: u64) -> File {
    let chunks = data.chunks(chunk_size as usize).map(hash).collect();
    File { path: path.to_owned(), size: data.len() as u64, blake3: hash(data), chunks }
}

/// Where each stored chunk is first found, in manifest order.
fn origins(m: &Manifest) -> Vec<(String, Origin)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (disk, d) in m.disks.iter().enumerate() {
        for e in &d.extents {
            if let Some(h) = &e.hash
                && seen.insert(h.clone())
            {
                out.push((h.clone(), Origin::Disk { disk, offset: e.offset, len: e.len }));
            }
        }
    }
    for (file, f) in m.files.iter().enumerate() {
        for (i, h) in f.chunks.iter().enumerate() {
            let offset = i as u64 * m.chunk_size;
            if seen.insert(h.clone()) {
                out.push((h.clone(), Origin::File { file, offset, len: (f.size - offset).min(m.chunk_size) }));
            }
        }
    }
    out
}

enum Sink {
    Dir(ChunkStore),
    Tar(TarWriter<BufWriter<fs::File>>),
}

impl Sink {
    fn put(&mut self, hash: &str, compressed: &[u8]) -> Result<()> {
        match self {
            Sink::Dir(store) => store.put(hash, compressed).map(|_| ()),
            Sink::Tar(w) => w.entry(&chunk_name(hash), compressed),
        }
    }
}

/// Whether `to` names the single-file form (`.tar`); anything else is a directory.
pub fn is_archive(to: &Path) -> bool {
    to.extension().is_some_and(|x| x == "tar")
}

/// Writes `contents` as a bundle at `to` (a `.tar` archive, else a new directory), with
/// `manifest`'s description and identity; its chunk fields, disks and files are filled in here.
/// Reads every disk twice: once to cut and hash it, once to compress the distinct chunks (each
/// checked against the first pass, so a disk that changes in between fails the export).
pub fn export(manifest: Manifest, contents: &Contents, to: &Path, opts: &Options) -> Result<(Manifest, Summary)> {
    manifest.export_against(contents, &[], to, opts)
}

/// The most of an extract's files open at once. An iOS data directory is thousands of files,
/// and a process launchd starts may have 256 descriptors.
pub const OPEN_FILES: usize = 32;

/// The files an extract writes, by index: at most [`OPEN_FILES`] open, the most recently used,
/// and any other reopened (under `root`, never through a link) when a chunk goes into it.
struct Targets<'a> {
    root: &'a beneath::Beneath,
    paths: Vec<String>,
    open: VecDeque<(usize, fs::File)>,
}

impl Targets<'_> {
    fn host_path(&self, t: usize) -> PathBuf {
        self.root.path().join(&self.paths[t])
    }

    fn keep(&mut self, t: usize, f: fs::File) {
        if self.open.len() >= OPEN_FILES {
            self.open.pop_front();
        }
        self.open.push_back((t, f));
    }

    /// Creates `path`, `size` bytes long (a hole), and returns its index.
    fn create(&mut self, path: &str, size: u64) -> Result<usize> {
        let f = self.root.create(path)?;
        let t = self.paths.len();
        self.paths.push(path.to_owned());
        f.set_len(size).map_err(|e| Error::Io(self.host_path(t), e))?;
        self.keep(t, f);
        Ok(t)
    }

    /// File `t`, open, and its host path (for errors).
    fn get(&mut self, t: usize) -> Result<(PathBuf, &fs::File)> {
        match self.open.iter().position(|(at, _)| *at == t) {
            Some(i) if i + 1 == self.open.len() => {}
            Some(i) => {
                if let Some(e) = self.open.remove(i) {
                    self.open.push_back(e);
                }
            }
            None => {
                let f = self.root.open(&self.paths[t])?;
                self.keep(t, f);
            }
        }
        let path = self.host_path(t);
        match self.open.back() {
            Some((_, f)) => Ok((path, f)),
            None => Err(Error::Io(path, std::io::ErrorKind::NotFound.into())),
        }
    }
}

enum Source {
    Dir(PathBuf),
    Tar(TarReader<BufReader<fs::File>>),
}

/// An opened bundle: its manifest, read and validated, and the chunks still to read.
pub struct Reader {
    manifest: Manifest,
    source: Source,
}

/// What [`Reader::extract`] wrote.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Extracted {
    /// Bytes written from chunks (zeros are left as holes).
    pub written_bytes: u64,
    pub chunks: u64,
    pub seconds: f64,
}

impl Reader {
    /// Opens bundle `path` (a directory, or an archive whose first entry is the manifest) and
    /// validates its manifest. A bundle with a base delta (#171) is refused here, before anything
    /// is written.
    pub fn open(path: &Path) -> Result<Reader> {
        let (manifest, source) = if path.is_dir() {
            let bytes = read_regular(&path.join(MANIFEST), MAX_MANIFEST)?;
            (Manifest::parse(&bytes)?, Source::Dir(path.to_path_buf()))
        } else {
            let f = fs::File::open(path).map_err(|e| Error::Io(path.to_path_buf(), e))?;
            let mut tar = TarReader::new(BufReader::with_capacity(1 << 20, f));
            match tar.next_entry(MAX_MANIFEST)? {
                Some((name, bytes)) if name == MANIFEST => (Manifest::parse(&bytes)?, Source::Tar(tar)),
                Some((name, _)) => return Err(Error::Tar(format!("the first entry is `{name}`, not {MANIFEST}"))),
                None => return Err(Error::Tar("the archive is empty".into())),
            }
        };
        if let Some(d) = manifest.disks.iter().find(|d| d.base.is_some()) {
            return Err(Error::Unsupported(format!("{} is a delta against a base disk (#171), which this simee can't apply yet", d.path)));
        }
        Ok(Reader { manifest, source })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Writes every disk and file under `dest` (an existing directory), each at its path. Disks
    /// are created at their size with nothing written where they are zero (holes); each chunk is
    /// checked against its hash as it arrives, the bundle must hold every chunk the manifest
    /// names and no other, and each disk and file is read back and checked against its whole
    /// hash. On an error, what was written stays for the caller to remove.
    ///
    /// Nothing is written through a symlink under `dest` ([`Error::ThroughLink`]), and at most
    /// [`OPEN_FILES`] of the files being written are open at once.
    pub fn extract(self, dest: &Path) -> Result<Extracted> {
        self.extract_with_bases(dest, &[])
    }
}

#[cfg(test)]
mod tests;
