//! Recordings and their playback, above `sim-core`: the on-disk store and manifest, the player's
//! transport and timeline, and the WebM and fragmented-MP4 readers and writers. Used by
//! `sim-api`, `sim-mcp` and the desktop, so the emulator side doesn't build it.

pub mod avcc_stream;
pub mod fmp4;
pub mod fmp4_read;
pub mod mp4;
pub mod playback;
pub mod recording;
pub mod timeline;
pub mod webm;
