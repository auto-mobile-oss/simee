//! The session broker's pure logic (docs/design/session-broker.md "Where it lives"): no I/O, no
//! clock, no randomness. Today: the requirement model.

pub mod requirement;
