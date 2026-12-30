//! `sparse`: `emu_sparse`'s `punch_hole`, `zero_runs`, `compact` and `allocated_bytes` over a
//! 1 MiB temp file, the way `simee` compacts a disk image in place.
//!
//! The model keeps the file's expected bytes. Actions: `Write` (data or zeros, at a byte offset
//! that may sit inside a block), `Punch` (a block-aligned hole), `Compact { dry }` and `Read`.
//!
//! Invariants: `content-unchanged`: the file reads back as the model expects after a compact,
//! dry or not; `never-grows`: `allocated_bytes` doesn't rise across a compact; `dry-is-dry`: a dry
//! compact leaves `allocated_bytes` as it was. A filesystem without holes (tmpfs on some kernels)
//! makes the last two vacuous, so the model first checks that a punch moves `allocated_bytes` at
//! all, and skips them when it doesn't.
//!
//! `--plant-bug` (`run-end-too-far`): a compact that punches each zero run one block past its
//! end, the rounding mistake of a run end taken up to the block instead of down.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use emu_sparse::{BLOCK, allocated_bytes, compact, punch_hole, zero_runs};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "run-end-too-far";
const SIZE: u64 = 1 << 20;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// `blocks` blocks of data or zeros starting `off` bytes into block `block`.
    Write {
        block: u8,
        off: u16,
        blocks: u8,
        zero: bool,
    },
    Punch {
        block: u8,
        blocks: u8,
    },
    Compact {
        dry: bool,
    },
    Read,
}

pub struct Rig {
    file: File,
    path: PathBuf,
    planted: bool,
    /// A punch frees space here: `never-grows` and `dry-is-dry` mean something.
    holes: bool,
    want: Vec<u8>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Rig {
    fn content(&self) -> Result<Vec<u8>, Failure> {
        let mut b = vec![0u8; SIZE as usize];
        self.file.read_exact_at(&mut b, 0).map_err(|e| fail("read", format!("reading the file: {e}")))?;
        Ok(b)
    }

    fn check_content(&self, name: &str) -> Result<(), Failure> {
        let got = self.content()?;
        if let Some(at) = got.iter().zip(&self.want).position(|(a, b)| a != b) {
            return Err(fail(name, format!("byte {at} reads {:#x}, expected {:#x}", got[at], self.want[at])));
        }
        Ok(())
    }

    fn allocated(&self) -> Result<u64, Failure> {
        allocated_bytes(&self.file).map_err(|e| fail("allocated", format!("allocated_bytes: {e}")))
    }

    /// The planted compact: every zero run is punched one block too far.
    fn compact_planted(&self) -> Result<(), Failure> {
        let mut reader = &self.file;
        std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(0)).map_err(|e| fail("compact", e.to_string()))?;
        zero_runs(reader, |off, len| punch_hole(&self.file, off, (len + BLOCK).min(SIZE - off)))
            .map_err(|e| fail("compact", format!("{e}")))?;
        Ok(())
    }
}

pub struct SparseHost;

impl Host for SparseHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        // A file of this trial's own.
        static TRIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::create_dir_all(&ctx.data_dir).map_err(|e| fail("open", format!("data dir: {e}")))?;
        let path = PathBuf::from(&ctx.data_dir).join(format!("sparse-{}-{n}.img", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| fail("open", format!("creating the file: {e}")))?;
        let want = vec![0xA5u8; SIZE as usize];
        file.write_all_at(&want, 0).map_err(|e| fail("open", format!("filling the file: {e}")))?;
        let mut rig = Rig { file, path, planted: ctx.bug.as_deref() == Some(BUG), holes: false, want };
        // Does a punch free anything here? Then put the data back.
        let full = rig.allocated()?;
        rig.holes = punch_hole(&rig.file, 0, SIZE).is_ok() && rig.allocated()? < full;
        rig.file.write_all_at(&rig.want, 0).map_err(|e| fail("open", format!("refilling the file: {e}")))?;
        Ok(rig)
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Write { block, off, blocks, zero } => {
                let at = u64::from(block) * BLOCK + u64::from(off);
                let len = (u64::from(blocks) * BLOCK).min(SIZE.saturating_sub(at));
                let data = vec![if zero { 0 } else { 0x5A }; len as usize];
                rig.file.write_all_at(&data, at).map_err(|e| fail("write", e.to_string()))?;
                rig.want[at as usize..(at + len) as usize].copy_from_slice(&data);
                json!({ "wrote": len })
            }
            Act::Punch { block, blocks } => {
                let at = u64::from(block) * BLOCK;
                let len = (u64::from(blocks) * BLOCK).min(SIZE.saturating_sub(at));
                if len == 0 {
                    return Ok(json!({ "skipped": true }));
                }
                if punch_hole(&rig.file, at, len).is_err() {
                    // No holes here: nothing was punched.
                    return Ok(json!({ "skipped": true }));
                }
                rig.want[at as usize..(at + len) as usize].fill(0);
                json!({ "punched": len })
            }
            Act::Compact { dry } => {
                let before = rig.allocated()?;
                if rig.planted && !dry {
                    rig.compact_planted()?;
                } else {
                    compact(&rig.file, dry).map_err(|e| fail("compact", format!("compact: {e}")))?;
                }
                rig.check_content("content-unchanged")?;
                let after = rig.allocated()?;
                if rig.holes {
                    if after > before {
                        return Err(fail("never-grows", format!("allocated bytes rose from {before} to {after} across a compact")));
                    }
                    if dry && after != before {
                        return Err(fail("dry-is-dry", format!("a dry compact changed allocated bytes from {before} to {after}")));
                    }
                }
                json!({ "before": before, "after": after })
            }
            Act::Read => {
                rig.check_content("content-unchanged")?;
                json!({ "read": true })
            }
        })
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "holes": rig.holes }))
    }
}

pub struct SparseTest;

impl Test for SparseTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "sparse".into(),
            description: Some("emu_sparse: punch, zero runs and compact over a temp file".into()),
            max_steps: Some(12),
            bug: Some(BUG.into()),
            hosts: vec!["file".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("file", SparseHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for block in [0u8, 5, 40, 100, 200] {
            for off in [0u16, 100] {
                for blocks in [1u8, 20, 60] {
                    c.push(Choice::exact(Act::Write { block, off, blocks, zero: true }));
                    c.push(Choice::exact(Act::Write { block, off, blocks, zero: false }));
                }
            }
            for blocks in [1u8, 20, 60] {
                c.push(Choice::exact(Act::Punch { block, blocks }));
            }
        }
        c.push(Choice::exact(Act::Compact { dry: false }).weight(12));
        c.push(Choice::exact(Act::Compact { dry: true }).weight(8));
        c.push(Choice::exact(Act::Read).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("file", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
