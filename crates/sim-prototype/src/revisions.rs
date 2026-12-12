//! The spec revision store: the specs the host saw land, per prototype id, bounded by count and
//! by bytes. The first show is revision 1; each later show or landed patch adds one. A device
//! state edit never adds one.

use crate::json::json_bytes;
use serde_json::Value;

/// Revisions kept per prototype id.
pub const MAX_REVISIONS: usize = 20;
/// Spec JSON bytes kept across every id. Older revisions go first; each id's latest revision is
/// kept until only latest revisions remain, then the least recently revised ids are dropped whole.
pub const MAX_REVISION_BYTES: usize = 32 * 1024 * 1024;

/// Host-side grouping of design alternatives; never sent to the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub group: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Android,
    Ios,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Show,
    Patch,
}

/// One spec the host saw land.
#[derive(Debug, Clone, PartialEq)]
pub struct Revision {
    pub revision: u64,
    pub operation: Operation,
    pub spec: Value,
    /// The device `revision` a landed patch reported, when it reported one.
    pub device_revision: Option<u64>,
    pub platform: Option<Platform>,
    /// Host clock time the revision was recorded, milliseconds.
    pub time_ms: u64,
    pub variant: Option<Variant>,
    /// The MCP connection whose show or patch produced the revision, when the call had one.
    pub session: Option<String>,
    /// UTF-8 size of the spec JSON, counted against the byte cap.
    pub bytes: usize,
}

/// What a show reports when it is acknowledged.
#[derive(Debug, Clone, Default)]
pub struct Shown {
    pub platform: Option<Platform>,
    pub variant: Option<Variant>,
    pub session: Option<String>,
}

/// What a landed patch reports.
#[derive(Debug, Clone, Default)]
pub struct Patched {
    pub platform: Option<Platform>,
    pub device_revision: Option<u64>,
    pub session: Option<String>,
}

/// A change the store made, for resource notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionEvent {
    Revision {
        id: String,
        revision: u64,
    },
    /// The byte cap dropped older revisions of an id other than the one just revised.
    Pruned {
        id: String,
    },
    Evicted {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RevisionError {
    #[error(
        "Unknown prototype \"{id}\": no show of it was acknowledged in this daemon session. Known prototypes: {known}. Show it with the prototype tool first."
    )]
    UnknownPrototype { id: String, known: String },
    #[error("Revision {revision} of prototype \"{id}\" was evicted; the oldest kept revision is {oldest}. Kept revisions: {kept}.")]
    Evicted { id: String, revision: u64, oldest: u64, kept: String },
    #[error("Prototype \"{id}\" has no revision {revision}. Kept revisions: {kept} (latest {latest}).")]
    NoSuchRevision { id: String, revision: u64, kept: String, latest: u64 },
    #[error(
        "Revision {revision} of prototype \"{id}\" was produced by another MCP session. Kept revisions of session \"{session}\": {own}."
    )]
    OtherSession { id: String, revision: u64, session: String, own: String },
    #[error("Prototype \"{id}\" has no kept revision from MCP session \"{session}\"; show or patch it from that session first.")]
    NoSessionRevision { id: String, session: String },
}

struct Kept {
    revision: Revision,
    sequence: u64,
}

struct History {
    id: String,
    order: u64,
    /// The next revision number to assign.
    next: u64,
    last_sequence: u64,
    variant: Option<Variant>,
    kept: Vec<Kept>,
}

/// Revision limits; the defaults are the contract's caps.
#[derive(Debug, Clone, Copy)]
pub struct RevisionLimits {
    pub revisions: usize,
    pub bytes: usize,
}

impl Default for RevisionLimits {
    fn default() -> Self {
        RevisionLimits { revisions: MAX_REVISIONS, bytes: MAX_REVISION_BYTES }
    }
}

/// In-memory spec revisions for one daemon session.
pub struct Revisions {
    histories: Vec<History>,
    /// The next revision number of each id evicted whole, so a later show never reuses a number.
    retired: Vec<(String, u64)>,
    sequence: u64,
    order: u64,
    total_bytes: usize,
    limits: RevisionLimits,
}

impl Default for Revisions {
    fn default() -> Self {
        Self::new(RevisionLimits::default())
    }
}

fn list(revisions: impl Iterator<Item = u64>) -> String {
    revisions.map(|r| r.to_string()).collect::<Vec<_>>().join(", ")
}

impl Revisions {
    pub fn new(limits: RevisionLimits) -> Self {
        Revisions { histories: Vec::new(), retired: Vec::new(), sequence: 0, order: 0, total_bytes: 0, limits }
    }

    /// Records an acknowledged show. Each show states its variant afresh; one without leaves the
    /// group.
    pub fn record_show(&mut self, id: &str, spec: &Value, shown: Shown, now_ms: u64) -> Vec<RevisionEvent> {
        let slot = self.history_for(id);
        self.histories[slot].variant = shown.variant;
        self.append(slot, Operation::Show, spec, shown.platform, None, shown.session, now_ms)
    }

    /// Records a landed patch.
    pub fn record_patch(&mut self, id: &str, spec: &Value, patched: Patched, now_ms: u64) -> Vec<RevisionEvent> {
        let slot = self.history_for(id);
        self.append(slot, Operation::Patch, spec, patched.platform, patched.device_revision, patched.session, now_ms)
    }

    /// Ids with at least one kept revision, in the order they first appeared.
    pub fn ids(&self) -> Vec<&str> {
        let mut ordered: Vec<&History> = self.histories.iter().collect();
        ordered.sort_by_key(|h| h.order);
        ordered.into_iter().map(|h| h.id.as_str()).collect()
    }

    /// Kept revisions of an id, oldest first, optionally only those one MCP session produced.
    pub fn history(&self, id: &str, session: Option<&str>) -> Result<Vec<&Revision>, RevisionError> {
        Ok(self.known(id)?.kept.iter().map(|k| &k.revision).filter(|r| session.is_none_or(|s| r.session.as_deref() == Some(s))).collect())
    }

    /// One kept revision, by default the latest the filter matches.
    pub fn revision(&self, id: &str, revision: Option<u64>, session: Option<&str>) -> Result<&Revision, RevisionError> {
        let kept = self.history(id, None)?;
        let (Some(first), Some(latest)) = (kept.first(), kept.last()) else {
            return Err(self.unknown(id));
        };
        if let Some(session) = session {
            return self.session_revision(id, &kept, revision, session);
        }
        let Some(revision) = revision else { return Ok(latest) };
        if let Some(found) = kept.iter().find(|r| r.revision == revision) {
            return Ok(found);
        }
        let kept_list = list(kept.iter().map(|r| r.revision));
        if revision >= 1 && revision < first.revision {
            return Err(RevisionError::Evicted { id: id.into(), revision, oldest: first.revision, kept: kept_list });
        }
        Err(RevisionError::NoSuchRevision { id: id.into(), revision, kept: kept_list, latest: latest.revision })
    }

    fn session_revision<'a>(
        &'a self,
        id: &str,
        kept: &[&'a Revision],
        revision: Option<u64>,
        session: &str,
    ) -> Result<&'a Revision, RevisionError> {
        let own: Vec<&Revision> = kept.iter().copied().filter(|r| r.session.as_deref() == Some(session)).collect();
        let found = match revision {
            None => own.last().copied(),
            Some(n) => own.iter().copied().find(|r| r.revision == n),
        };
        if let Some(found) = found {
            return Ok(found);
        }
        if let Some(n) = revision {
            if kept.iter().any(|r| r.revision == n) {
                let own_list = if own.is_empty() { "none".to_owned() } else { list(own.iter().map(|r| r.revision)) };
                return Err(RevisionError::OtherSession { id: id.into(), revision: n, session: session.into(), own: own_list });
            }
            // Not kept at all: the unfiltered lookup names the evicted or unknown revision.
            self.revision(id, Some(n), None)?;
        }
        Err(RevisionError::NoSessionRevision { id: id.into(), session: session.into() })
    }

    fn unknown(&self, id: &str) -> RevisionError {
        let known = self.ids();
        RevisionError::UnknownPrototype { id: id.into(), known: if known.is_empty() { "none".into() } else { known.join(", ") } }
    }

    fn known(&self, id: &str) -> Result<&History, RevisionError> {
        self.histories.iter().find(|h| h.id == id && !h.kept.is_empty()).ok_or_else(|| self.unknown(id))
    }

    fn history_for(&mut self, id: &str) -> usize {
        if let Some(slot) = self.histories.iter().position(|h| h.id == id) {
            return slot;
        }
        let next = self.retired.iter().position(|(r, _)| r == id).map_or(1, |i| self.retired.remove(i).1);
        self.order += 1;
        self.histories.push(History { id: id.into(), order: self.order, next, last_sequence: 0, variant: None, kept: Vec::new() });
        self.histories.len() - 1
    }

    #[allow(clippy::too_many_arguments)]
    fn append(
        &mut self,
        slot: usize,
        operation: Operation,
        spec: &Value,
        platform: Option<Platform>,
        device_revision: Option<u64>,
        session: Option<String>,
        now_ms: u64,
    ) -> Vec<RevisionEvent> {
        let bytes = json_bytes(spec);
        self.sequence += 1;
        let sequence = self.sequence;
        let history = &mut self.histories[slot];
        let revision = history.next;
        history.next += 1;
        history.last_sequence = sequence;
        let id = history.id.clone();
        history.kept.push(Kept {
            revision: Revision {
                revision,
                operation,
                spec: spec.clone(),
                device_revision,
                platform,
                time_ms: now_ms,
                variant: history.variant.clone(),
                session,
                bytes,
            },
            sequence,
        });
        self.total_bytes += bytes;
        while self.histories[slot].kept.len() > self.limits.revisions {
            let dropped = self.histories[slot].kept.remove(0);
            self.total_bytes -= dropped.revision.bytes;
        }
        let (pruned, evicted) = self.enforce_byte_cap(&id);
        let mut events = vec![RevisionEvent::Revision { id: id.clone(), revision }];
        for other in pruned {
            if other != id && !evicted.contains(&other) {
                events.push(RevisionEvent::Pruned { id: other });
            }
        }
        events.extend(evicted.into_iter().map(|id| RevisionEvent::Evicted { id }));
        events
    }

    /// Drops the oldest non-latest revisions, then whole least recently revised ids, never `current`.
    fn enforce_byte_cap(&mut self, current: &str) -> (Vec<String>, Vec<String>) {
        let mut pruned: Vec<String> = Vec::new();
        while self.total_bytes > self.limits.bytes {
            let older = self
                .histories
                .iter()
                .enumerate()
                .filter(|(_, h)| h.kept.len() > 1)
                .min_by_key(|(_, h)| h.kept[0].sequence)
                .map(|(slot, _)| slot);
            let Some(slot) = older else { break };
            let dropped = self.histories[slot].kept.remove(0);
            self.total_bytes -= dropped.revision.bytes;
            if !pruned.contains(&self.histories[slot].id) {
                pruned.push(self.histories[slot].id.clone());
            }
        }
        let mut evicted = Vec::new();
        while self.total_bytes > self.limits.bytes {
            let stale = self
                .histories
                .iter()
                .enumerate()
                .filter(|(_, h)| h.id != current)
                .min_by_key(|(_, h)| h.last_sequence)
                .map(|(slot, _)| slot);
            let Some(slot) = stale else { break };
            let gone = self.histories.remove(slot);
            self.total_bytes -= gone.kept.iter().map(|k| k.revision.bytes).sum::<usize>();
            self.retired.push((gone.id.clone(), gone.next));
            evicted.push(gone.id);
        }
        (pruned, evicted)
    }
}
