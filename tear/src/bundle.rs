//! `bundle-roundtrip`: `sim_bundle`'s export and import over a small device tree that edits,
//! exports and imports in any order.
//!
//! The tree is three small files and one disk image (`simee/userdata.img`, made of 1 MiB blocks
//! that are zero or one of two patterns, so blocks repeat across versions, shrink, grow a short
//! tail, vanish and come back). `Export` is a full `export`, or with `incremental` the previous
//! export's disk as the base of `Manifest::export_against` (when that export had a disk and this
//! tree has one); each goes to a directory or a `.tar`. `Import` opens the last export the way
//! a receiver does (`Reader::open_with_deltas` and `extract_with_bases` with the base file for a
//! delta, `Reader::open` and `extract` otherwise) into a fresh directory. `Corrupt` damages one
//! chunk file of a copy of the last directory-form export. File modes aren't modeled: `Contents`
//! carries none (only the iOS tree path does).
//!
//! Invariants:
//! - `round-trip`: every import has exactly the exported paths, each with the exported bytes.
//! - `corrupt-refused`: a bundle with a damaged chunk fails to import.
//! - `delta-needs-base`: `Reader::open` refuses a delta bundle.
//!
//! `--plant-bug` hands the import, as a delta's base, the disk the delta holds (not the previous export's
//! disk it is against): a receiver whose copy of the base is wrong, which a correct import refuses.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_bundle::{
    AndroidImage, Base, CHUNK_SIZE, COLD_BOOT, Captures, Contents, Device, FORMAT, GuestIdentity, Identity, Manifest, Options, Reader,
    export, hash,
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "stale-base";
const DISK: &str = "simee/userdata.img";
const FILES: [&str; 3] = ["config.ini", "boot.prop", "data/state.bin"];
/// Disk lengths: empty, tiny, one block, a block and a bit, two blocks, three and a tail.
const DISK_LENS: [u64; 6] = [0, 100, CHUNK_SIZE, CHUNK_SIZE + 500, 2 * CHUNK_SIZE, 3 * CHUNK_SIZE + 7];
const FILE_LENS: [usize; 4] = [0, 1, 100, 3000];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A file (`path` 0 to 2) or, with `path` 3, the disk image: its length is `len`'s entry of a
    /// short list, its content from `seed`.
    Write {
        path: u8,
        len: u8,
        seed: u8,
    },
    Delete {
        path: u8,
    },
    Export {
        incremental: bool,
        tar: bool,
    },
    Import,
    /// Damages chunk file `chunk` (modulo the count) of a copy of the last export, by flipping a
    /// byte or, with `cut`, dropping its last one.
    Corrupt {
        chunk: u8,
        cut: bool,
    },
}

#[derive(Clone, Default, PartialEq)]
struct Tree {
    files: BTreeMap<String, Vec<u8>>,
    disk: Option<Vec<u8>>,
}

struct Exported {
    to: PathBuf,
    tree: Tree,
    /// The disk as a host file: what this export read, and the next incremental's base.
    disk_file: Option<PathBuf>,
    /// The base file a delta bundle needs.
    base: Option<PathBuf>,
}

pub struct Bench {
    root: PathBuf,
    tree: Tree,
    exports: Vec<Exported>,
    n: u64,
    planted: bool,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

static RUNS: AtomicU64 = AtomicU64::new(0);

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// `len` bytes of pattern `kind` (0 is zeros).
fn block(kind: u8, len: usize) -> Vec<u8> {
    let cycle: Vec<u8> = (0..251u32).map(|i| if kind == 0 { 0 } else { ((i * 7 + u32::from(kind) * 13) % 251) as u8 + 1 }).collect();
    cycle.iter().copied().cycle().take(len).collect()
}

fn disk_bytes(len: u64, seed: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(len as usize);
    let mut b = 0u8;
    while (out.len() as u64) < len {
        let n = (len - out.len() as u64).min(CHUNK_SIZE) as usize;
        out.extend(block((seed.wrapping_add(b)) % 3, n));
        b += 1;
    }
    out
}

fn header() -> Manifest {
    let image = AndroidImage {
        api: "36".into(),
        tag: "google_apis".into(),
        abi: "arm64-v8a".into(),
        revision: "7".into(),
        package: "system-images;android-36;google_apis;arm64-v8a".into(),
        files: [("system.img".to_owned(), hash(b"s"))].into_iter().collect(),
        fingerprint: "google/sdk_gphone64_arm64/emu64a:16/X/1:userdebug/dev-keys".into(),
    };
    Manifest {
        format: FORMAT,
        simee_version: "0.0.0".into(),
        platform: sim_core::platform::Platform::Android,
        device: Device { name: "tear".into(), form_factor: Some("phone".into()) },
        identity: Identity::Android(image),
        captures: Captures { disks: true, ram: false },
        resume: COLD_BOOT.into(),
        secrets: Vec::new(),
        guest_identity: GuestIdentity { on_import: "duplicated".into(), identifiers: Vec::new() },
        dropped: Vec::new(),
        chunk_size: 0,
        compression: String::new(),
        disks: Vec::new(),
        files: Vec::new(),
        tree: Vec::new(),
        links: Vec::new(),
        app: None,
    }
}

/// Every regular file under `dir`, as a path relative to it.
fn walk(dir: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let r = rel.join(e.file_name());
        if e.file_type()?.is_dir() {
            walk(&e.path(), &r, out)?;
        } else {
            out.push(r);
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()))?;
        } else {
            fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

impl Bench {
    fn fresh(&mut self, tag: &str) -> PathBuf {
        self.n += 1;
        self.root.join(format!("{tag}-{}", self.n))
    }

    fn export(&mut self, incremental: bool, tar: bool) -> Result<Value, Failure> {
        let to = self.fresh("bundle").with_extension(if tar { "tar" } else { "d" });
        let disk_file = match self.tree.disk.clone() {
            Some(d) => {
                let p = self.fresh("disk");
                fs::write(&p, &d).map_err(|e| breach("round-trip", format!("the model's disk file: {e}")))?;
                Some(p)
            }
            None => None,
        };
        let contents = Contents {
            disks: disk_file.iter().map(|p| (DISK.to_owned(), p.clone())).collect(),
            files: self.tree.files.iter().map(|(p, d)| (p.clone(), d.clone())).collect(),
        };
        let prev = self.exports.last().and_then(|e| e.disk_file.clone()).filter(|_| incremental && disk_file.is_some());
        let prev_len = prev.as_ref().map_or(0, |p| fs::metadata(p).map_or(0, |m| m.len()));
        let (base, result) = match prev.filter(|_| prev_len > 0) {
            Some(p) => {
                let b = Base { kind: "avd-golden".into(), identity: "previous".into(), blake3: String::new(), size: 0 };
                (
                    Some(p.clone()),
                    header().export_against(&contents, &[(DISK.to_owned(), b, p)], &to, &Options { threads: 1, links: Vec::new() }),
                )
            }
            None => (None, export(header(), &contents, &to, &Options { threads: 1, links: Vec::new() })),
        };
        let (manifest, _) = result.map_err(|e| breach("round-trip", format!("an export of the tree failed: {e}")))?;
        let delta = manifest.disks.iter().any(|d| d.base.is_some());
        if delta && Reader::open(&to).is_ok() {
            return Err(breach("delta-needs-base", "Reader::open accepted a bundle that is a delta against a base"));
        }
        self.exports.push(Exported { to, tree: self.tree.clone(), disk_file, base: base.filter(|_| delta) });
        Ok(json!({ "export": self.exports.len(), "delta": delta, "tar": tar }))
    }

    /// Opens `to` as a receiver does and extracts it into a new directory.
    fn import(&mut self, to: &Path, base: Option<&PathBuf>) -> Result<PathBuf, sim_bundle::Error> {
        let dest = self.fresh("import");
        fs::create_dir_all(&dest).map_err(|e| sim_bundle::Error::Io(dest.clone(), e))?;
        let reader = Reader::open_with_deltas(to)?;
        let bases: Vec<(String, PathBuf)> = base.map(|b| vec![(DISK.to_owned(), b.clone())]).unwrap_or_default();
        reader.extract_with_bases(&dest, &bases)?;
        Ok(dest)
    }
}

pub struct BundleHost;

impl Host for BundleHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let root = std::env::temp_dir().join(format!("simee-tear-bundle-{}-{}", std::process::id(), RUNS.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).map_err(|e| breach("round-trip", format!("the model's scratch directory: {e}")))?;
        Ok(Bench { root, tree: Tree::default(), exports: Vec::new(), n: 0, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Write { path, len, seed } => {
                match usize::from(path) % 4 {
                    3 => b.tree.disk = Some(disk_bytes(DISK_LENS[usize::from(len) % DISK_LENS.len()], seed)),
                    i => {
                        let n = FILE_LENS[usize::from(len) % FILE_LENS.len()];
                        let data = (0..n).map(|k| (k as u8).wrapping_mul(31).wrapping_add(seed)).collect();
                        b.tree.files.insert(FILES[i].to_owned(), data);
                    }
                }
                Ok(json!({ "write": path }))
            }
            Act::Delete { path } => {
                match usize::from(path) % 4 {
                    3 => b.tree.disk = None,
                    i => {
                        b.tree.files.remove(FILES[i]);
                    }
                }
                Ok(json!({ "delete": path }))
            }
            Act::Export { incremental, tar } => {
                if b.tree == Tree::default() {
                    return Ok(json!({ "skip": "empty tree" }));
                }
                b.export(incremental, tar)
            }
            Act::Import => {
                let Some(last) = b.exports.last() else { return Ok(json!({ "skip": "no export" })) };
                let (to, want, mut base) = (last.to.clone(), last.tree.clone(), last.base.clone());
                if b.planted && base.is_some() {
                    base = b.exports.last().and_then(|e| e.disk_file.clone());
                }
                let dest =
                    b.import(&to, base.as_ref()).map_err(|e| breach("round-trip", format!("importing the last export failed: {e}")))?;
                let mut found = Vec::new();
                walk(&dest, Path::new(""), &mut found).map_err(|e| breach("round-trip", format!("listing the import: {e}")))?;
                found.sort();
                let mut expect: Vec<(String, &Vec<u8>)> = want.files.iter().map(|(p, d)| (p.clone(), d)).collect();
                expect.extend(want.disk.as_ref().map(|d| (DISK.to_owned(), d)));
                let mut names: Vec<PathBuf> = expect.iter().map(|(p, _)| PathBuf::from(p)).collect();
                names.sort();
                if found != names {
                    return Err(breach("round-trip", format!("the import holds {found:?}, the export {names:?}")));
                }
                for (p, data) in expect {
                    let got = fs::read(dest.join(&p)).map_err(|e| breach("round-trip", format!("reading {p}: {e}")))?;
                    if &got != data {
                        let at = got.iter().zip(data.iter()).position(|(a, b)| a != b);
                        return Err(breach(
                            "round-trip",
                            format!("{p}: imported {} bytes, exported {}; first difference at {at:?}", got.len(), data.len()),
                        ));
                    }
                }
                let _ = fs::remove_dir_all(&dest);
                Ok(json!({ "import": b.exports.len(), "files": names.len() }))
            }
            Act::Corrupt { chunk, cut } => {
                let Some(last) = b.exports.last().filter(|e| e.to.is_dir()) else { return Ok(json!({ "skip": "no directory export" })) };
                let (to, base) = (last.to.clone(), last.base.clone());
                let mut chunks = Vec::new();
                let _ = walk(&to.join("chunks"), Path::new(""), &mut chunks);
                chunks.sort();
                if chunks.is_empty() {
                    return Ok(json!({ "skip": "no chunks" }));
                }
                let copy = b.fresh("damaged");
                copy_dir(&to, &copy).map_err(|e| breach("corrupt-refused", format!("copying the bundle: {e}")))?;
                let file = copy.join("chunks").join(&chunks[usize::from(chunk) % chunks.len()]);
                let mut data = fs::read(&file).map_err(|e| breach("corrupt-refused", format!("reading a chunk: {e}")))?;
                if cut || data.is_empty() {
                    data.pop();
                } else {
                    let mid = data.len() / 2;
                    data[mid] ^= 0x40;
                }
                fs::write(&file, &data).map_err(|e| breach("corrupt-refused", format!("writing a chunk: {e}")))?;
                let refused = b.import(&copy, base.as_ref()).is_err();
                let _ = fs::remove_dir_all(&copy);
                if !refused {
                    return Err(breach(
                        "corrupt-refused",
                        format!("a bundle with chunk {} damaged imported without an error", file.display()),
                    ));
                }
                Ok(json!({ "corrupt": chunks.len(), "refused": true }))
            }
        }
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "files": b.tree.files.len(), "disk": b.tree.disk.as_ref().map(Vec::len), "exports": b.exports.len() }))
    }
}

pub struct BundleTest;

impl Test for BundleTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "bundle-roundtrip".into(),
            description: Some(
                "sim_bundle's export, incremental export and import over a tree of files and a disk that shrinks, vanishes and returns"
                    .into(),
            ),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            hosts: vec!["bundle".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("bundle", BundleHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for path in 0..3u8 {
            for len in [0, 2] {
                c.push(Choice::exact(Act::Write { path, len, seed: path }));
            }
        }
        for len in 0..6u8 {
            for seed in 0..3u8 {
                c.push(Choice::exact(Act::Write { path: 3, len, seed }).weight(3));
            }
        }
        for path in 0..4u8 {
            c.push(Choice::exact(Act::Delete { path }));
        }
        for (incremental, tar) in [(false, false), (false, true), (true, false), (true, true)] {
            c.push(Choice::exact(Act::Export { incremental, tar }).weight(if incremental { 14 } else { 6 }));
        }
        c.push(Choice::exact(Act::Import).weight(24));
        for chunk in 0..3u8 {
            c.push(Choice::exact(Act::Corrupt { chunk, cut: false }));
            c.push(Choice::exact(Act::Corrupt { chunk, cut: true }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("bundle", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
