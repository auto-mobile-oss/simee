//! Prototype specs: validation against the shared contract, the revision store, the patch
//! protocol with its conflict answers, and per-prototype event buffers. Pure logic, no device
//! code.

#![forbid(unsafe_code)]

pub mod budget;
pub mod capability;
mod check_pattern;
pub mod conflict;
pub mod contract;
mod derive;
pub mod events;
mod fields;
mod gates;
pub mod json;
mod links;
mod object_rules;
pub mod patch;
mod platform;
mod platform_blocks;
mod platform_gates;
pub mod pointer;
mod policy;
mod repeat;
pub mod revisions;
mod routes;
mod semantic;
mod shared_element;
mod state_types;
mod strings;
mod template;
pub mod validate;
mod widgets;

pub use validate::{ValidationError, ValidationOptions, validate_spec, validate_spec_bytes, validate_value};
