//! Recordings and their playback, above `sim-core`: the on-disk store and manifest, the player's
//! transport and timeline, and the WebM and fragmented-MP4 readers and writers. Used by
//! `sim-api`, `sim-mcp` and the desktop, so the emulator side doesn't build it.
//!
//! It also builds for `wasm32-unknown-unknown`, for the web player (#6293): without what needs files or
//! processes, and with readers that take the bytes a page fetched. [`untrusted`] has their limits and
//! errors, [`demux`] finds the video's frames, and [`rows`] reads the tracks.

pub mod avcc_stream;
pub mod demux;
pub mod fmp4;
pub mod fmp4_read;
pub mod mp4;
mod order;
pub mod playback;
pub mod recording;
pub mod rows;
pub mod timeline;
pub mod untrusted;
pub mod webm;
