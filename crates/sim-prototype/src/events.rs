//! Per-prototype event buffering: a bounded, ordered ledger of the events a device reported,
//! delivered once each.

use crate::contract::contract;
use serde_json::Value;
use std::collections::BTreeMap;

/// Pending events kept per (session, device, prototype); overflow drops the oldest.
pub const EVENT_BUFFER_CAPACITY: usize = 64;

/// One event a device reported.
#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeEvent {
    /// The device's sequence number; strictly increasing within one showing.
    pub sequence: u64,
    /// The event kind; a kind this build does not know is acknowledged but never delivered.
    pub kind: String,
    /// The event name (the `emit` action's name, for an `emit`).
    pub name: Option<String>,
    pub payload: Value,
}

impl PrototypeEvent {
    /// Whether the contract names this event's kind.
    pub fn is_deliverable(&self) -> bool {
        contract()
            .raw
            .get("eventKinds")
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some(self.kind.as_str())))
    }
}

/// Which pending events `take` may deliver.
#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    /// Only events with a sequence above this.
    pub after_sequence: Option<u64>,
    pub name: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventCounts {
    pub pending: usize,
    pub last_sequence: Option<u64>,
    pub dropped: u64,
}

/// Destructive single-event delivery. Filters and cursors leave unmatched events pending. The
/// wire high-water rule drops even previously unseen late lower sequences, so accepted arrivals
/// are already ordered. A reconnect must reuse its buffer.
#[derive(Debug, Clone, Default)]
pub struct EventBuffer {
    events: Vec<PrototypeEvent>,
    last_sequence: Option<u64>,
    dropped: u64,
}

impl EventBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the event was buffered. A duplicate or late sequence is not, and neither
    /// is an event of a kind this host does not know (a newer device): it only raises the
    /// high-water mark, so the ledger stays in step with the device.
    pub fn push(&mut self, event: PrototypeEvent) -> bool {
        if self.last_sequence.is_some_and(|last| event.sequence <= last) {
            return false;
        }
        self.last_sequence = Some(event.sequence);
        if !event.is_deliverable() {
            return false;
        }
        self.events.push(event);
        if self.events.len() > EVENT_BUFFER_CAPACITY {
            self.events.remove(0);
            self.dropped += 1;
        }
        true
    }

    /// Raises the high-water mark to a sequence the device reported without sending the events,
    /// so a later duplicate at or below it is rejected.
    pub fn advance_to(&mut self, sequence: u64) {
        if self.last_sequence.is_none_or(|last| sequence > last) {
            self.last_sequence = Some(sequence);
        }
    }

    /// Removes and returns the first pending event the filter accepts.
    pub fn take(&mut self, filter: &EventFilter) -> Option<PrototypeEvent> {
        let index = self.events.iter().position(|event| {
            filter.after_sequence.is_none_or(|after| event.sequence > after)
                && filter.name.as_ref().is_none_or(|name| event.name.as_ref() == Some(name))
                && filter.kind.as_ref().is_none_or(|kind| &event.kind == kind)
        })?;
        Some(self.events.remove(index))
    }

    pub fn status(&self) -> EventCounts {
        EventCounts { pending: self.events.len(), last_sequence: self.last_sequence, dropped: self.dropped }
    }

    /// Begins a new sequence epoch (a fresh show): drops pending events and the high-water mark.
    /// The dropped count stays: it is cumulative until the prototype is dismissed.
    pub fn start_epoch(&mut self) {
        self.events.clear();
        self.last_sequence = None;
    }

    /// Clears pending events, keeping the high-water mark for reconnect deduplication.
    pub fn clear(&mut self) {
        self.events.clear();
    }
}

/// Where an event buffer lives: one per session, device and prototype id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EventKey {
    pub session: Option<String>,
    pub device: String,
    pub prototype: String,
}

/// The buffers of every shown prototype.
#[derive(Debug, Default)]
pub struct EventBuffers {
    buffers: BTreeMap<EventKey, EventBuffer>,
}

impl EventBuffers {
    pub fn new() -> Self {
        Self::default()
    }

    /// The buffer of a prototype, created on first use.
    pub fn buffer(&mut self, key: &EventKey) -> &mut EventBuffer {
        self.buffers.entry(key.clone()).or_default()
    }

    pub fn get(&self, key: &EventKey) -> Option<&EventBuffer> {
        self.buffers.get(key)
    }

    /// Forgets a prototype's buffer (it was dismissed or released).
    pub fn release(&mut self, key: &EventKey) -> Option<EventBuffer> {
        self.buffers.remove(key)
    }

    pub fn len(&self) -> usize {
        self.buffers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffers.is_empty()
    }
}
