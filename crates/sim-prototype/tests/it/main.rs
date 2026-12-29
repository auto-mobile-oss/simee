//! Every integration test of this crate, in one binary: each `tests/*.rs` file would link its own
//! (docs/build.md "One test binary per crate"). A new file goes here as a module.

mod a11y;
mod action_traces;
mod bench_specs;
mod bundle;
mod capability_gates;
mod compose_export;
mod contract_walk;
mod corpus;
mod embed_export;
mod library_modules;
mod limits;
mod media_upload;
mod mock;
mod mock_rooms;
mod motion;
mod patch;
mod placeholders;
mod platform_blocks;
mod platform_calls;
mod platform_uses;
mod properties;
mod repeat;
mod request_checks;
mod routes;
mod runtime;
mod saved;
mod shared_elements;
mod state_types;
mod stores;
mod swiftui_export;
mod web_page;
mod widgets;
