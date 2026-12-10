//! Spec documents, above `sim-core`: AutoMobile's plan format and its mapping to API calls, the agent
//! gym's task files, and differential testing (the matrix spec, tree and pixel diffs, the report).
//! Nothing else in the workspace uses them yet, so `sim-core` and its dependents don't build them.

pub mod diff;
pub mod gym;
pub mod plan;
