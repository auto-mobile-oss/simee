//! The agent gym's pure logic (#2567, design: `docs/research/agent-gym.md`).
//!
//! `task` parses a task file: goal template, seeded parameters, fixture, budget and the success
//! and precondition checks, with line and column on every error. The method that evaluates the
//! checks against a device lives in `sim-api`; nothing here touches one.

pub mod task;
