//! `ext4-image`: `emu_ext4`'s `format`, `Editor` and `Reader` over a small image file, and
//! `emu_sparse::compact` over the same file.
//!
//! The image is a 16 MiB file in a temp directory, formatted by `emu_ext4::format`. An `Editor`
//! borrows its file, so the host keeps the adds since the last `Apply` as a log and rebuilds the
//! editor from it for each action (the editor is deterministic). `Apply` lays `Editor::writes`
//! over the file and reopens, as `emu-avd`'s image fill does.
//!
//! Actions: `AddFile`, `AddDir`, `AddLike` (copy another file's mode and owner), `AddDuplicate`
//! and `AddTooBig` (both must be refused), `Apply`, `Read`, `List`, and `Compact` (punch the
//! image's zero runs). Paths are picked by index from what the host knows exists, so every action
//! is valid in every state.
//!
//! Invariants: `round-trip`: every applied file reads back byte for byte through `Reader`, and
//! every directory lists what was added; `refused-stages-nothing`: a refused add leaves
//! `Editor::writes` as it was; `untouched-until-apply`: the image's bytes don't change until
//! `Apply`; `compact-keeps-bytes`: compaction changes no byte; `fsck` (when e2fsprogs is
//! installed): `e2fsck -fn` passes after each `Apply`.
//!
//! `--plant-bug` (`reused-extent`): `Apply` drops the write of the block bitmap, so the next
//! editor's allocator hands out blocks the files already hold.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use emu_ext4::edit::Editor;
use emu_ext4::read::Reader;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "reused-extent";
const IMAGE: u64 = 16 << 20;
/// What `untouched-until-apply` compares byte for byte: the metadata at the image's start.
const HEAD: usize = 256 << 10;
const BLOCK: u64 = 4096;
/// File and directory names the actions pick from: few, so duplicates happen.
const NAMES: u8 = 5;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A file of `len` bytes (from `seed`) in the directory `dir` indexes.
    AddFile {
        dir: u8,
        name: u8,
        len: u16,
        seed: u8,
    },
    AddDir {
        parent: u8,
        name: u8,
    },
    /// A file like the file `like` indexes.
    AddLike {
        dir: u8,
        name: u8,
        len: u16,
        seed: u8,
        like: u8,
    },
    /// A name the directory already has: must be refused.
    AddDuplicate {
        dir: u8,
        which: u8,
    },
    /// More data than the image holds: must be refused.
    AddTooBig {
        dir: u8,
    },
    Apply,
    Read {
        file: u8,
    },
    List {
        dir: u8,
    },
    Compact {
        dry: bool,
    },
}

/// One add, kept to rebuild the editor.
#[derive(Clone)]
enum Op {
    File { dir: String, name: String, data: Vec<u8>, like: Option<String> },
    Dir { dir: String, name: String },
}

pub struct Rig {
    file: File,
    path: PathBuf,
    planted: bool,
    /// What the image holds after the last `Apply`: directories and file contents.
    dirs: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
    /// The adds since.
    log: Vec<Op>,
    /// The image's bytes after the last write the host made to it.
    image: Vec<u8>,
    mtime: std::time::SystemTime,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{dir}/{name}") }
}

fn data_of(len: u16, seed: u8) -> Vec<u8> {
    (0..usize::from(len)).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed).wrapping_add((i >> 8) as u8)).collect()
}

fn name_of(n: u8) -> String {
    format!("n{}", n % NAMES)
}

fn pick<T: Clone>(set: &[T], i: u8) -> T {
    set[usize::from(i) % set.len()].clone()
}

impl Rig {
    fn bytes(&self) -> Result<Vec<u8>, Failure> {
        let mut b = vec![0u8; IMAGE as usize];
        self.file.read_exact_at(&mut b, 0).map_err(|e| fail("image", format!("reading the image: {e}")))?;
        Ok(b)
    }

    /// Every directory and file the model knows: applied and staged.
    fn known(&self) -> (Vec<String>, Vec<String>) {
        let mut dirs: Vec<String> = self.dirs.iter().cloned().collect();
        let mut files: Vec<String> = self.files.keys().cloned().collect();
        for op in &self.log {
            match op {
                Op::Dir { dir, name } => dirs.push(join(dir, name)),
                Op::File { dir, name, .. } => files.push(join(dir, name)),
            }
        }
        dirs.sort();
        files.sort();
        (dirs, files)
    }

    fn exists(&self, path: &str) -> bool {
        let (dirs, files) = self.known();
        dirs.iter().chain(files.iter()).any(|p| p == path)
    }

    /// An editor with the log replayed.
    fn editor(&self) -> Result<Editor<'_>, Failure> {
        let mut ed = Editor::open(&self.file, 0, IMAGE).map_err(|e| fail("open", format!("Editor::open: {e}")))?;
        for op in &self.log {
            let r = match op {
                Op::File { dir, name, data, like: None } => ed.add_file(dir, name, data),
                Op::File { dir, name, data, like: Some(l) } => ed.add_file_like(dir, name, data, l),
                Op::Dir { dir, name } => ed.add_dir(dir, name),
            };
            r.map_err(|e| fail("replay", format!("replaying an add that succeeded before: {e}")))?;
        }
        Ok(ed)
    }

    /// The image's head byte for byte (a full compare per step would dominate the run) and its
    /// modification time, which any write anywhere moves.
    fn check_untouched(&self) -> Result<(), Failure> {
        let mut head = vec![0u8; HEAD];
        self.file.read_exact_at(&mut head, 0).map_err(|e| fail("image", format!("reading the image: {e}")))?;
        if let Some(at) = head.iter().zip(&self.image).position(|(a, b)| a != b) {
            return Err(fail("untouched-until-apply", format!("the image's byte {at} changed before an Apply")));
        }
        let mtime = self.file.metadata().and_then(|m| m.modified()).map_err(|e| fail("image", e.to_string()))?;
        if mtime != self.mtime {
            return Err(fail("untouched-until-apply", "the image was written before an Apply"));
        }
        Ok(())
    }

    /// Records the image as the host left it.
    fn settle(&mut self) -> Result<(), Failure> {
        self.image = self.bytes()?;
        self.mtime = self.file.metadata().and_then(|m| m.modified()).map_err(|e| fail("image", e.to_string()))?;
        Ok(())
    }

    /// Reads the image back through `Reader` and compares it with the model.
    fn check_round_trip(&self) -> Result<(), Failure> {
        let r = Reader::open(&self.file, 0, IMAGE).map_err(|e| fail("round-trip", format!("Reader::open: {e}")))?;
        for (path, want) in &self.files {
            let got = r.read(path).map_err(|e| fail("round-trip", format!("reading {path}: {e}")))?;
            if &got != want {
                return Err(fail(
                    "round-trip",
                    format!("{path} reads back {} bytes, different from the {} written", got.len(), want.len()),
                ));
            }
        }
        for dir in &self.dirs {
            let mut want: Vec<String> = self
                .dirs
                .iter()
                .chain(self.files.keys())
                .filter(|p| p.rsplit_once('/').is_some_and(|(parent, _)| if dir == "/" { parent.is_empty() } else { parent == dir }))
                .map(|p| p.rsplit('/').next().unwrap_or_default().to_string())
                .filter(|n| !n.is_empty())
                .collect();
            if dir == "/" {
                want.push("lost+found".into());
            }
            want.sort();
            want.dedup();
            let mut got = r.list(dir).map_err(|e| fail("round-trip", format!("listing {dir}: {e}")))?;
            got.retain(|n| n != "." && n != "..");
            got.sort();
            if got != want {
                return Err(fail("round-trip", format!("{dir} lists {got:?}, expected {want:?}")));
            }
        }
        Ok(())
    }

    fn fsck(&self) -> Result<Value, Failure> {
        let out = Command::new("e2fsck").arg("-fn").arg(&self.path).stdin(Stdio::null()).output();
        match out {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(json!("skipped")),
            Err(e) => Err(fail("fsck", format!("e2fsck: {e}"))),
            Ok(o) if o.status.success() => Ok(json!("clean")),
            Ok(o) => Err(fail("fsck", format!("e2fsck -fn failed ({}): {}", o.status, String::from_utf8_lossy(&o.stdout)))),
        }
    }

    /// Tries one add through a fresh editor: on success logs it, on refusal checks nothing was staged.
    fn add(&mut self, op: Op, must_refuse: Option<ErrorKind>) -> Result<Value, Failure> {
        let mut ed = self.editor()?;
        let before = ed.writes();
        let r = match &op {
            Op::File { dir, name, data, like: None } => ed.add_file(dir, name, data),
            Op::File { dir, name, data, like: Some(l) } => ed.add_file_like(dir, name, data, l),
            Op::Dir { dir, name } => ed.add_dir(dir, name),
        };
        let after = ed.writes();
        drop(ed);
        self.check_untouched()?;
        match r {
            Ok(()) => {
                if let Some(kind) = must_refuse {
                    return Err(fail("refused-stages-nothing", format!("an add that must be refused ({kind:?}) succeeded")));
                }
                self.log.push(op);
                Ok(json!({ "added": true }))
            }
            Err(e) => {
                if after != before {
                    return Err(fail("refused-stages-nothing", format!("a refused add ({e}) changed the staged writes")));
                }
                if let Some(kind) = must_refuse
                    && e.kind() != kind
                {
                    return Err(fail("refused-stages-nothing", format!("refused with {:?}, expected {kind:?}: {e}", e.kind())));
                }
                if must_refuse.is_none() {
                    return Err(fail("round-trip", format!("a valid add was refused: {e}")));
                }
                Ok(json!({ "refused": e.kind().to_string() }))
            }
        }
    }
}

pub struct ExtHost;

impl Host for ExtHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        // An image of this trial's own.
        static TRIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::create_dir_all(&ctx.data_dir).map_err(|e| fail("open", format!("data dir: {e}")))?;
        let path = PathBuf::from(&ctx.data_dir).join(format!("ext4-{}-{n}.img", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| fail("open", format!("creating the image: {e}")))?;
        emu_ext4::format(&file, IMAGE, "tear", [7; 16]).map_err(|e| fail("open", format!("format: {e}")))?;
        let mut rig = Rig {
            file,
            path,
            planted: ctx.bug.as_deref() == Some(BUG),
            dirs: ["/", "/lost+found"].iter().map(|s| s.to_string()).collect(),
            files: BTreeMap::new(),
            log: Vec::new(),
            image: Vec::new(),
            mtime: std::time::UNIX_EPOCH,
        };
        rig.settle()?;
        rig.check_round_trip()?;
        rig.fsck()?;
        Ok(rig)
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let (dirs, files) = rig.known();
        let reply = match action {
            Act::AddFile { dir, name, len, seed } => {
                let dir = pick(&dirs, dir);
                let name = name_of(name);
                if rig.exists(&join(&dir, &name)) {
                    return rig.add(Op::File { dir, name, data: data_of(len, seed), like: None }, Some(ErrorKind::AlreadyExists));
                }
                rig.add(Op::File { dir, name, data: data_of(len, seed), like: None }, None)?
            }
            Act::AddDir { parent, name } => {
                let dir = pick(&dirs, parent);
                let name = name_of(name);
                if rig.exists(&join(&dir, &name)) {
                    return rig.add(Op::Dir { dir, name }, Some(ErrorKind::AlreadyExists));
                }
                rig.add(Op::Dir { dir, name }, None)?
            }
            Act::AddLike { dir, name, len, seed, like } => {
                if files.is_empty() {
                    return Ok(json!({ "skipped": true }));
                }
                let (dir, name, like) = (pick(&dirs, dir), name_of(name), pick(&files, like));
                let op = Op::File { dir: dir.clone(), name: name.clone(), data: data_of(len, seed), like: Some(like) };
                if rig.exists(&join(&dir, &name)) {
                    return rig.add(op, Some(ErrorKind::AlreadyExists));
                }
                rig.add(op, None)?
            }
            Act::AddDuplicate { dir, which } => {
                let dir = pick(&dirs, dir);
                let prefix = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
                let names: Vec<String> = dirs
                    .iter()
                    .chain(files.iter())
                    .filter_map(|p| p.strip_prefix(&prefix))
                    .filter(|n| !n.is_empty() && !n.contains('/'))
                    .map(str::to_string)
                    .collect();
                if names.is_empty() {
                    return Ok(json!({ "skipped": true }));
                }
                let name = pick(&names, which);
                rig.add(Op::File { dir, name, data: vec![1; 10], like: None }, Some(ErrorKind::AlreadyExists))?
            }
            Act::AddTooBig { dir } => {
                let dir = pick(&dirs, dir);
                let data = vec![0xAB; (IMAGE * 2) as usize];
                rig.add(Op::File { dir, name: "toobig".into(), data, like: None }, Some(ErrorKind::StorageFull))?
            }
            Act::Apply => {
                let writes = rig.editor()?.writes();
                let bitmap_block = {
                    let mut b = [0u8; 4];
                    rig.file.read_exact_at(&mut b, BLOCK).map_err(|e| fail("image", e.to_string()))?;
                    u64::from(u32::from_le_bytes(b))
                };
                for (off, block) in &writes {
                    if rig.planted && *off == bitmap_block * BLOCK {
                        continue;
                    }
                    rig.file.write_all_at(block, *off).map_err(|e| fail("image", format!("applying a write: {e}")))?;
                }
                for op in std::mem::take(&mut rig.log) {
                    match op {
                        Op::Dir { dir, name } => {
                            rig.dirs.insert(join(&dir, &name));
                        }
                        Op::File { dir, name, data, .. } => {
                            rig.files.insert(join(&dir, &name), data);
                        }
                    }
                }
                rig.settle()?;
                rig.check_round_trip()?;
                let fsck = rig.fsck()?;
                json!({ "applied": writes.len(), "fsck": fsck })
            }
            Act::Read { file } => {
                if files.is_empty() {
                    return Ok(json!({ "skipped": true }));
                }
                let path = pick(&files, file);
                let r = Reader::open(&rig.file, 0, IMAGE).map_err(|e| fail("round-trip", format!("Reader::open: {e}")))?;
                match rig.files.get(&path) {
                    Some(want) => {
                        let got = r.read(&path).map_err(|e| fail("round-trip", format!("reading {path}: {e}")))?;
                        if &got != want {
                            return Err(fail("round-trip", format!("{path} reads back different bytes")));
                        }
                    }
                    None => {
                        if r.read(&path).is_ok() {
                            return Err(fail("untouched-until-apply", format!("{path} reads from the image before an Apply")));
                        }
                        // Staged: the editor reads it.
                        let want = rig.log.iter().rev().find_map(|op| match op {
                            Op::File { dir, name, data, .. } if join(dir, name) == path => Some(data.clone()),
                            _ => None,
                        });
                        let got = rig.editor()?.read(&path).map_err(|e| fail("round-trip", format!("Editor::read {path}: {e}")))?;
                        if Some(got) != want {
                            return Err(fail("round-trip", format!("the editor reads {path} back differently")));
                        }
                    }
                }
                json!({ "read": path })
            }
            Act::List { dir } => {
                let dir = pick(&dirs, dir);
                let mut want: Vec<String> = Vec::new();
                let prefix = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
                for p in dirs.iter().chain(files.iter()) {
                    if let Some(n) = p.strip_prefix(&prefix)
                        && !n.is_empty()
                        && !n.contains('/')
                    {
                        want.push(n.to_string());
                    }
                }
                want.sort();
                let mut got = rig.editor()?.list(&dir).map_err(|e| fail("round-trip", format!("Editor::list {dir}: {e}")))?;
                got.sort();
                if got != want {
                    return Err(fail("round-trip", format!("the editor lists {dir} as {got:?}, expected {want:?}")));
                }
                json!({ "listed": got.len() })
            }
            Act::Compact { dry } => {
                match emu_sparse::compact(&rig.file, dry) {
                    Ok(_) => {}
                    Err(e) if emu_sparse::is_unsupported(&e) => return Ok(json!({ "skipped": "no holes" })),
                    Err(e) => return Err(fail("compact-keeps-bytes", format!("compact: {e}"))),
                }
                let now = rig.bytes()?;
                if now != rig.image {
                    return Err(fail("compact-keeps-bytes", "compaction changed the image's bytes"));
                }
                // A punch may move the modification time.
                rig.settle()?;
                rig.check_round_trip()?;
                json!({ "compacted": !dry })
            }
        };
        Ok(reply)
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "files": rig.files.len(), "dirs": rig.dirs.len(), "staged": rig.log.len() }))
    }
}

pub struct Ext4ImageTest;

impl Test for Ext4ImageTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ext4-image".into(),
            description: Some("emu_ext4 format, Editor and Reader over a small image, and emu_sparse compaction".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            hosts: vec!["image".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("image", ExtHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for dir in 0..3u8 {
            for name in 0..NAMES {
                c.push(Choice::exact(Act::AddFile { dir, name, len: 100, seed: name }).weight(2));
                c.push(Choice::exact(Act::AddFile { dir, name, len: 20_000, seed: dir + 9 }));
                c.push(Choice::exact(Act::AddFile { dir, name, len: 0, seed: 0 }));
                c.push(Choice::exact(Act::AddDir { parent: dir, name }));
                c.push(Choice::exact(Act::AddLike { dir, name, len: 5000, seed: name + 3, like: dir }));
            }
            c.push(Choice::exact(Act::AddDuplicate { dir, which: dir }));
            c.push(Choice::exact(Act::AddTooBig { dir }));
            c.push(Choice::exact(Act::Read { file: dir }));
            c.push(Choice::exact(Act::List { dir }));
        }
        c.push(Choice::exact(Act::Apply).weight(12));
        c.push(Choice::exact(Act::Compact { dry: false }));
        c.push(Choice::exact(Act::Compact { dry: true }));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("image", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
