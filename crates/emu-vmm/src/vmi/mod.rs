//! Virtual machine introspection: reads of guest kernel memory from the host, through
//! [`crate::profile::mmu::PhysMem`] only, so the same code runs against guest RAM and a fixture.

pub mod kva;
