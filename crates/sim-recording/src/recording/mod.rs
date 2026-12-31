//! Recordings on disk (#1035, design: docs/design/record-playback.md, sections 1 and "Ownership"):
//! one directory per recording, `recordings/<device>/<id>/`, with a versioned `manifest.json`
//! first.
//!
//! ```text
//! recordings/<device>/owner.lock             the device's recorder owner (held by it; `recover` probes it)
//! recordings/<device>/<id>/manifest.json     [`Manifest`], rewritten atomically
//! recordings/<device>/<id>/manifest.lock     the one lock every manifest write goes through
//! ```
//!
//! [`manifest`] is the manifest's types, [`store`] is the directory: [`RecordingStore`] creates,
//! lists, opens, deletes and recovers recordings and rewrites a manifest only through
//! [`RecordingStore::update`], which holds `manifest.lock`, re-reads the manifest and applies the
//! caller's change to that fresh copy, so no writer in any process can bring back what another
//! changed (a transcode's `video.state: "webm"` is not undone by a writer that started before it).
//! The track files (`events.jsonl`, logs, flows) are [`track`]'s, their lines [`events`]'; the
//! device audio's PCM segments are [`audio`]'s, a client's own tracks [`client`]'s, and how the device was
//! held is [`device_state`]'s. [`files`] says which files a client may copy, while it records and after, and
//! [`hold`] keeps them there until it has. An export's bundle is a [`tar`] archive.
//!
//! Like [`sim_core::perf`], this module reads and writes files, is tested against temporary
//! directories and makes its directories 0700 and its files 0600.
//!
//! On wasm there are no files: what reads or writes them is left out there, and the web player reads the
//! same types from bytes it fetched ([`crate::untrusted`], [`crate::demux`], [`crate::rows`]).

/// A live recording's video segment: about two GOPs of 1 s, cut at an IDR (design: "Segments").
pub const SEGMENT_NS: u64 = 2_000_000_000;

#[cfg(not(target_family = "wasm"))]
pub mod attach;
#[cfg(not(target_family = "wasm"))]
pub mod audio;
pub mod client;
pub mod device_state;
pub mod events;
pub mod feed;
#[cfg(not(target_family = "wasm"))]
pub mod files;
pub mod har;
#[cfg(not(target_family = "wasm"))]
pub mod hold;
#[cfg(not(target_family = "wasm"))]
pub mod host_text;
pub mod listing;
pub mod manifest;
pub mod perfetto_export;
pub mod plan_export;
#[cfg(not(target_family = "wasm"))]
pub mod queue;
pub mod ring;
#[cfg(not(target_family = "wasm"))]
pub mod store;
pub mod tar;
pub mod touch;
pub mod track;

pub use manifest::{
    Attachment, Audio, ClientTrack, Clock, Device, DeviceDisplay, DeviceStateTrack, EventsTrack, Extra, LogTrack, Manifest, NetworkTrack,
    Origin, OriginKind, PerfTrack, Picture, Rect, Redaction, SCHEMA_VERSION, Screen, Span, State, Tracks, Transcode, Video, VideoState,
    valid_relative_path,
};
#[cfg(not(target_family = "wasm"))]
pub use store::{Candidate, Recording, RecordingStore, Recovery, Usage, valid_attachment_name, valid_id};
