//! What compares the arm64 interpreter with another executor of the same instructions (#6231): the
//! host's CPU (`tests/host_*.rs`) now, simee's translator next.
//!
//! - [`exec`]: [`exec::Executor`], the one trait a thing that runs A64 words implements, the
//!   [`exec::State`] and [`exec::Image`] it runs on, [`exec::Outcome`], the [`exec::Interpreter`]
//!   as an executor, and [`exec::compare`].
//! - [`corpus`]: the words and the random registers, grouped by operation and shape.
//! - [`flow`]: random programs of branches of every kind, and their shrinking.
//! - [`guest`]: the interpreter's memory and translation tables.
//! - [`rng`]: the seed.
//! - [`system`]: whole machines: page tables, exceptions, interrupts, cache maintenance and a second vCPU.
//!
//! Nothing here needs an arm64 host or `unsafe`; the executor that runs words on the CPU is in
//! `tests/common`.

pub mod corpus;
pub mod exec;
pub mod flow;
pub mod guest;
pub mod rng;
pub mod system;

pub use exec::{Allowed, Executor, Flow, Image, Interpreter, Outcome, Refusal, Run, State, compare, refusal};
pub use guest::{Access, BASE, CODE, DATA, Guest, MEMORY, TABLE};
pub use rng::{Random, run_of, setting};
