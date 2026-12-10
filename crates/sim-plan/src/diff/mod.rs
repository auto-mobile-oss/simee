//! Differential testing (#2585, #2587, docs/research/differential-testing.md): one plan for one app
//! across a matrix of devices, then a diff of what each did. This module is the pure part both the
//! API and the engines share: [`spec`] parses and validates the matrix, [`report`] is the report
//! model and the A/A noise floor, [`tree`] matches and diffs two devices' observe frames, and
//! [`pixels`] diffs their screenshots, naming each changed region by a tree node.

pub mod pixels;
pub mod report;
pub mod spec;
pub mod tree;

#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod spec_tests;
