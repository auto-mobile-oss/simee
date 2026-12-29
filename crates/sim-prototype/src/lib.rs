//! Prototype specs: validation against the shared contract, the revision store, the patch
//! protocol with its conflict answers, and per-prototype event buffers. Pure logic, no device
//! code.

#![forbid(unsafe_code)]

pub mod a11y;
mod accessory;
pub mod asset;
mod ble;
pub mod budget;
pub mod bundle;
pub mod capability;
mod chat_scroll;
mod check_pattern;
pub mod compose_export;
pub mod conflict;
pub mod contract;
mod derive;
pub mod embed_export;
pub mod events;
mod export_common;
mod fields;
mod gates;
pub mod host;
mod http_url;
pub mod json;
mod links;
mod media;
pub mod media_item;
pub mod media_upload;
pub mod mock;
mod motion;
mod notify;
mod object_rules;
mod order;
pub mod patch;
pub mod placeholders;
mod platform;
mod platform_blocks;
mod platform_gates;
pub mod pointer;
mod policy;
mod realtime;
mod repeat;
mod request_checks;
pub mod revisions;
mod routes;
pub mod runtime;
pub mod saved;
mod semantic;
mod sensitive_sinks;
mod shared_element;
pub mod simulate;
pub mod stamp;
mod state_types;
mod strings;
pub mod swiftui_export;
mod template;
mod timers;
mod tree;
pub mod validate;
pub mod web_export;
pub mod web_page;
pub mod web_preview;
mod widgets;

pub use validate::{ValidationError, ValidationOptions, validate_spec, validate_spec_bytes, validate_value};
