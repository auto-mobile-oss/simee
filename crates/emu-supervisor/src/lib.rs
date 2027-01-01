//! The system calls Android makes at boot that a container without host root isn't allowed, answered
//! by a process outside it through seccomp user notification (#210).
//!
//! `start` runs in the container's launcher, as root of its user namespace and before its pid
//! namespace: it starts the supervisor, which is this executable again and calls `supervise`.
//! `hand_over` runs as the last thing before `/init`: it installs the filter ([`filter`]) and
//! sends the supervisor its listener. From then on the calls the filter names wait for an answer:
//!
//! - `mount`: init's `/proc` (the launcher's stays), `/sys`, `bpf`, and a loop device's filesystem,
//!   which is the directory its APEX was unpacked to under [`APEX_ROOT`]
//! - the loop devices' `ioctl`s ([`loops`])
//! - `bpf`: maps, programs and pins kept here ([`table`]). No program ever runs: the kernel's nftables
//!   applies Android's per-app firewall rules ([`rules`]) and counts its data usage ([`usage`])
//! - raised limits, priorities and socket buffers, as far as the user's own go
//! - buffers from a DMA-BUF heap, as shared memory
//! - timers that would wake a sleeping host, as ones that don't
//!
//! Everything else goes on to the kernel, which decides as before. This is no security boundary: the
//! supervisor has nothing the container's root doesn't, and a caller can change its memory after an
//! answer was decided.

pub mod attr;
pub mod errno;
pub mod filter;
pub mod loops;
pub mod nft;
pub mod rules;
pub mod status;
pub mod table;
pub mod usage;

#[cfg(target_os = "linux")]
mod caller;
#[cfg(target_os = "linux")]
mod mounts;
#[cfg(target_os = "linux")]
mod serve;
#[cfg(target_os = "linux")]
mod start;
#[cfg(target_os = "linux")]
mod sys;
#[cfg(target_os = "linux")]
mod traffic;

#[cfg(target_os = "linux")]
pub use start::{hand_over, receive, send, start, supervise};
#[cfg(target_os = "linux")]
pub use sys::tap;

/// Where in the container the images of its APEXes are unpacked, each under the path of its file.
pub const APEX_ROOT: &str = "/simee/apex";
