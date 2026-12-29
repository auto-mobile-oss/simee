//! The host side of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1, 2, 4 and
//! 8): the memory that holds translated code, each vCPU's area, entering and leaving translated code,
//! and the host faults that are the guest's. x86-64 Linux only; it builds on every host, and
//! elsewhere [`CodeMemory::new`], [`Area::new`] and [`Vector::new`] answer [`Error::Unavailable`].
//!
//! All of the translator's `unsafe` is here. What it can't check is the code it is given: that has to be what
//! `emu_x86gen::generate` made, whose crate description is the contract between that code and this crate ([`Vector`] checks its own).
//! So a type says where a value came from: only the generator fills a `Unit`, only a cache makes a `NewCode`, `Patch` or `Block`, and each
//! of these names its cache, whose code goes to one [`CodeMemory`]. Another's is refused. What safe code outside these crates still has to
//! get right: a unit is of the [`Area`]'s model and of the key it is published for, moved only with its own `Moves`; `Host::read` gives back
//! the bytes that are there; and a block isn't run after its vCPU may have been told to forget it (`emu_x86cache::Grace`).
//!
//! Who owns what, which is most of why this is sound:
//!
//! - A vCPU's tables (both TLBs, the jump caches, page numbers) are written by its own thread only.
//!   Another thread that wants something done to them leaves an order in [`Remote`] and sets a bit in the
//!   request word; the owner carries it out before it next runs translated code.
//! - A TLB entry's host address comes from a [`HostPage`], which only a [`Memory`] makes. An area forgets
//!   its entries when it is run with another memory, or after one of the memory's mappings went away.

mod apart;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod area;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod code;
mod counter;
mod doorbell;
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod elsewhere;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod enter;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod fault;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod flags;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod held;
mod link;
mod ram;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod random;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod second;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sys;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod vector;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use area::{Area, Remote};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use code::{AHEAD, COLLAPSED, CodeMemory};
pub use counter::Counter;
pub use doorbell::Doorbell;
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub use elsewhere::{Area, CodeMemory, Remote, Vector, has_rdrand, has_rdseed, rdrand, rdseed, sha_aes};
pub use ram::{HostPage, Memory, aligned_pieces};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use random::{has_rdrand, has_rdseed, rdrand, rdseed};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use vector::{Vector, sha_aes};

use emu_x86cache::BlockId;
use emu_x86cpu::Exception;
use emu_x86gen::{Key, Point};
use emu_x86walk::Access;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Unavailable(String),
    /// The host's CPU doesn't have these of the instructions that the guest is offered.
    #[error(
        "simee's own x86-64 CPU offers the guest {0}, which this host's CPU lacks. If this host is a virtual machine, its CPU type is probably an old one, such as Proxmox's `kvm64`: set it to `host` or `x86-64-v2-AES`"
    )]
    Lacks(String),
    /// The system refused to run code from a memory file: what it answered.
    #[error(
        "this host doesn't let a program run code from a memory file ({0}), which simee's own x86-64 CPU needs. `sysctl vm.memfd_noexec` is probably 2: root can set it to 0 or 1 on the host, which nobody can from inside a container. A security policy can forbid it too"
    )]
    NoCode(std::io::Error),
    #[error("{0}: {1}")]
    Os(&'static str, std::io::Error),
}

/// How often a vCPU's CPU serialized on its way into translated code, by the first reason there was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Serialized {
    /// A block it found is newer than the last time, or it was told to forget some.
    pub wanted: u64,
    /// Every CPU had to, for links.
    pub all: u64,
    /// It is on another CPU, or on one that can't be told.
    pub moved: u64,
}

/// Why generated code stopped. RIP is the instruction to go on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// No TLB entry allows this access, by the instruction at RIP. After [`Area::insert`], [`Area::resume`].
    ///
    /// Where the page tables don't allow it either, have the interpreter run the instruction, and don't raise the #PF that the
    /// walk found: generated code looks for the page before anything else, but CPUs raise the #GP of an operand that isn't
    /// aligned and the #MF of an x87 exception that waits first, and an x87 store that raises an exception doesn't access
    /// memory at all.
    Miss { va: u64, access: Access },
    /// RIP has no block yet, or this exit isn't linked to it. `from` is the exit, when it was one that
    /// can be linked.
    NoBlock { from: Option<(BlockId, u16)> },
    /// At RIP a check for several accesses has failed: the block to go on with is the one there without such checks, whose key has
    /// `CodeMode::ALONE`. `from` is as for [`Left::NoBlock`].
    Alone { from: Option<(BlockId, u16)> },
    /// A poll found the request word set: [`Area::take_requests`].
    Request,
    /// The instruction at RIP is for the interpreter.
    Interpret,
    /// A host fault that is the guest's.
    Exception(Exception),
}

/// The blocks in the code cache, as much as it takes to make a vCPU's state exact. `host` is an offset
/// in the [`CodeMemory`]. The block at it may have been forgotten since, but it is still running.
pub trait Blocks {
    /// The guest instruction and flags at `host`: `Cache::point`.
    fn point(&self, host: u32) -> Option<(Key, Point)>;
    /// The block that holds `host`, for [`Left::NoBlock`]. `None` leaves the exit unlinked.
    fn block(&self, host: u32) -> Option<BlockId>;
    /// The guest accesses `va`, and `area` has no entry for it. The block goes on at a fraction of what leaving and
    /// [`Area::resume`] cost, unless the answer is [`Filled::No`] or it misses again right away: then [`Area::run`] answers
    /// [`Left::Miss`].
    ///
    /// `len` is the size of the access. `None`: only an entry will do, as for the pages of a `rep movs`.
    ///
    /// `host` is where the block is. One that must not run any more has to leave.
    ///
    /// `area`'s RIP and arithmetic flags aren't exact here; what a page walk asks for is. The vCPU stays in translated code as
    /// far as `emu_x86cache::Grace` is concerned.
    fn fill(&self, _area: &mut Area, _host: u32, _va: u64, _access: Access, _len: Option<u16>) -> Filled {
        Filled::No
    }
}

/// What [`Blocks::fill`] did for an access.
#[derive(Clone, Copy, Debug)]
pub enum Filled {
    /// Nothing.
    No,
    /// [`Area::insert`] was called with an entry that allows it.
    Entry,
    /// This access may go to this page, and no other: there is no entry.
    Once(HostPage),
}

/// The bits of the request word that this crate uses itself. [`Remote::request`] takes the others.
pub const RESERVED_REQUESTS: u32 = 0xc000_0000;
