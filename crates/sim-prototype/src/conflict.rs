//! Conflict answers: when a host `/data` patch and a device data write would silently lose each
//! other, and the reply shapes a device answers a patch with.

use crate::pointer::pointer_tokens;
use serde_json::{Map, Value};

/// Device `/data` writes the host has seen for one prototype, oldest first, bounded.
const MAX_TRACKED_DATA_WRITES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataWrite {
    pub path: String,
    pub revision: u64,
}

/// Whether a host `/data` patch may be built on a `baseRevision` given the device writes seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataPatchGuard {
    Ok,
    BaseRevisionRequired,
    /// A newer device write touched an overlapping path (or the host no longer remembers which
    /// paths were written). `paths` are the patch's paths, or the written ones that overlap.
    Conflict {
        revision: u64,
        paths: Vec<String>,
    },
}

/// The device data writes seen for one prototype.
#[derive(Debug, Clone, Default)]
pub struct DataWriteLog {
    /// Writes at or below this revision were dropped from `writes`, so their paths are unknown.
    floor: u64,
    writes: Vec<DataWrite>,
}

fn data_tokens(path: &str) -> Vec<String> {
    if path == "/data" { Vec::new() } else { pointer_tokens(path.get("/data".len()..).unwrap_or_default()) }
}

/// Two `/data` paths overlap when one addresses the other or something inside it.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    let (left, right) = (data_tokens(a), data_tokens(b));
    left.iter().zip(&right).all(|(l, r)| l == r)
}

impl DataWriteLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a device write; the oldest are forgotten past the bound, raising the floor.
    pub fn record(&mut self, path: impl Into<String>, revision: u64) {
        self.writes.push(DataWrite { path: path.into(), revision });
        while self.writes.len() > MAX_TRACKED_DATA_WRITES {
            let dropped = self.writes.remove(0);
            self.floor = self.floor.max(dropped.revision);
        }
    }

    /// The rule that keeps a host `/data` patch and a device data write from silently losing
    /// each other. Once the device has written this prototype's data, a patch with `/data` ops
    /// needs the `baseRevision` its author last saw, and it conflicts when a write newer than
    /// that revision touched an overlapping path. `paths` are the patch's `/data` op paths.
    pub fn guard(&self, paths: &[String], base_revision: Option<u64>) -> DataPatchGuard {
        if paths.is_empty() {
            return DataPatchGuard::Ok;
        }
        let Some(base) = base_revision else {
            return DataPatchGuard::BaseRevisionRequired;
        };
        // Writes at or below the floor were forgotten, so a base that old cannot be shown safe.
        let unknown = base < self.floor;
        let touched: Vec<&DataWrite> =
            self.writes.iter().filter(|w| w.revision > base && paths.iter().any(|p| paths_overlap(p, &w.path))).collect();
        if !unknown && touched.is_empty() {
            return DataPatchGuard::Ok;
        }
        let newest = self.writes.iter().map(|w| w.revision).fold(base.max(self.floor), u64::max);
        let mut named: Vec<String> = if unknown { paths.to_vec() } else { touched.iter().map(|w| w.path.clone()).collect() };
        let mut seen = std::collections::BTreeSet::new();
        named.retain(|p| seen.insert(p.clone()));
        DataPatchGuard::Conflict { revision: newest, paths: named }
    }
}

/// What a device answers a conflicting patch with.
#[derive(Debug, Clone, PartialEq)]
pub struct PatchConflict {
    pub revision: u64,
    /// The device's current state.
    pub state: Map<String, Value>,
    /// `/data` paths a newer device write touched; absent for a `/state` conflict.
    pub data: Option<Vec<String>>,
}

/// The well-formed fields of a patch reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PatchReplyFields {
    pub revision: Option<u64>,
    pub conflict: Option<PatchConflict>,
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn revision_of(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (value.is_number() && n.is_finite() && n.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&n)).then_some(n as u64)
}

fn conflict_of(value: &Value) -> Option<PatchConflict> {
    let object = value.as_object()?;
    if object.keys().any(|k| !matches!(k.as_str(), "revision" | "state" | "data")) {
        return None;
    }
    let revision = revision_of(object.get("revision")?)?;
    let state = object.get("state")?.as_object()?;
    let stored = state.iter().all(|(key, v)| {
        crate::contract::contract().pattern_matches("stateKey", key)
            && (v.is_string() || v.is_boolean() || v.as_f64().is_some_and(f64::is_finite))
    });
    if !stored {
        return None;
    }
    let data = match object.get("data") {
        None => None,
        Some(Value::Array(paths)) if paths.len() <= 64 => {
            let named: Option<Vec<String>> = paths.iter().map(|p| p.as_str().filter(|s| !s.is_empty()).map(str::to_owned)).collect();
            Some(named?)
        }
        Some(_) => return None,
    };
    Some(PatchConflict { revision, state: state.clone(), data })
}

/// Keeps only the well-formed fields of a patch reply: a malformed `revision` or `conflict` is
/// dropped without losing the other.
pub fn parse_patch_reply(reply: &Value) -> PatchReplyFields {
    let Some(envelope) = reply.as_object() else {
        return PatchReplyFields::default();
    };
    PatchReplyFields { revision: envelope.get("revision").and_then(revision_of), conflict: envelope.get("conflict").and_then(conflict_of) }
}

/// [`DataWriteLog::guard`] for a prototype that may have no log: the device never wrote its data.
pub fn data_patch_guard(log: Option<&DataWriteLog>, paths: &[String], base_revision: Option<u64>) -> DataPatchGuard {
    log.map_or(DataPatchGuard::Ok, |log| log.guard(paths, base_revision))
}
