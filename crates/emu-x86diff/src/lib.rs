//! What decides between the interpreter and the code generator of simee's own CPU translator (#4827,
//! docs/design/x86-translator.md section 7): a real CPU. This makes a state and up to 8 instructions, runs
//! them on two engines, compares registers, memory, faults and the flags the manual defines, and shrinks
//! what differs to a line that can be pasted into a test.
//!
//! - [`generate`] makes a [`case::Case`] of any form in [`forms`] from a seed;
//! - an [`engine::Engine`] runs it: `kvm::Kvm` on a real CPU (x86-64 Linux only), [`interpreter::Interpreter`]
//!   on every host. All use one memory image ([`layout`]), so a case sees the same machine on each;
//! - [`compare`] says what differs, but for what [`undefined`] and [`leeway`] say the manual leaves open;
//! - [`shrink`] makes the case small, and [`campaign`] does all of it for many forms.
//!
//! `x86-diff` (src/main.rs) is the same from a command line; .github/workflows/x86-diff.yml runs it.
//!
//! "SDM" is Intel's manual (325462-093) and "APM" AMD's (40332 revision 4.08).

pub mod accesses;
pub mod campaign;
pub mod case;
pub mod compare;
pub mod disassemble;
pub mod engine;
pub mod forms;
pub mod generate;
pub mod interpreter;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod kvm;
pub mod layout;
pub mod leeway;
#[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code, reason = "only the KVM engine enters it"))]
mod monitor;
pub mod outcome;
mod privileged;
pub mod rng;
pub mod shrink;
pub mod undefined;
pub mod values;
pub mod vectors;
