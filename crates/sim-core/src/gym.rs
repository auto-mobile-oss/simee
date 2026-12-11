//! The agent gym's pure logic (#2567, design: `docs/research/agent-gym.md`).
//!
//! `task` parses a task file: goal template, seeded parameters, fixture, budget and the success
//! and precondition checks, with line and column on every error. `check` decides each check kind's
//! verdict from what its read-only method answered, and scores a set of them (#2563). The method
//! that reads the answers from a device is `gym_check` in `sim-api`; nothing here touches one.

pub mod check;
pub mod task;
