//! Differential testing (#2585, #2587, docs/research/differential-testing.md): one plan for one app
//! across a matrix of devices, then a diff of what each did. This module is the pure part both the
//! API and the engines share: [`spec`] parses and validates the matrix, [`report`] is the report
//! model and the A/A noise floor, [`tree`] matches and diffs two devices' observe frames, and
//! [`pixels`] diffs their screenshots, naming each changed region by a tree node, with [`delta_e`]
//! as its CIEDE2000 metric, and [`screen`] scores whether two frames show the same screen.

// The engines live in `sim_core::diff` (`sim-api` compares screens with them too); these keep the
// paths differential testing and the desktop already use.
pub use sim_core::diff::{delta_e, pixels, screen, tree};
pub mod report;
pub mod spec;

#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod spec_tests;
