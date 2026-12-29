//! Realtime rooms: a WebSocket or an event stream to a room path joins that room. `onConnect` frames
//! greet each connection, `timeline` frames follow, `echo` returns a client's send, `relay` gives it
//! to the other members, and `publish` and a collection's broadcast reach every member. No socket is
//! involved: what a member is sent waits in its outbox. Ported from AutoMobile's
//! `prototypeMockRooms.ts`, with the caller's clock in place of its timers.

use super::binding::{BindingContext, bind_value, match_path};
use super::schema::{MAX_MOCK_ROOM_MEMBERS, MockRoom};
use crate::host::{max_frame_bytes, without_dots};
use crate::json::js_stringify;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

/// A connection to a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberId(u64);

/// Why a connection was not let in: the status a server would answer the handshake with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

/// What came for a member since it was last asked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Delivery {
    pub frames: Vec<String>,
    /// The close code and reason, when the backend went away. Nothing comes after.
    pub closed: Option<(u16, String)>,
}

struct Member {
    id: MemberId,
    path: String,
    room: usize,
    params: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    /// The timeline's entries still to come: when, and which.
    ahead: VecDeque<(u64, usize)>,
    outbox: Vec<String>,
}

#[derive(Default)]
pub(super) struct Rooms {
    rooms: Vec<MockRoom>,
    members: Vec<Member>,
    next: u64,
    /// Said to every member when the backend ended.
    ended: Option<String>,
}

/// A JSON frame on the wire: a string as written, anything else as JSON text.
fn frame_text(frame: &Value) -> String {
    match frame {
        Value::String(text) => text.clone(),
        other => js_stringify(other),
    }
}

/// The path as a URL would carry it, so `/rooms/a b` and `/rooms/a%20b` name one room; `?` and `#`
/// are part of the path here.
pub(super) fn url_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in without_dots(&path.replace('\\', "/")).bytes() {
        if b <= b' ' || b >= 0x7f || b"\"#<>?^`{}".contains(&b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

impl Member {
    /// Binds a scripted frame and puts it in the outbox; one that would be too large is dropped.
    fn deliver(&mut self, frame: &Value) {
        let context = BindingContext { params: &self.params, query: &self.query, body: None, item: None };
        if let Ok(bound) = bind_value(frame, &context, max_frame_bytes()) {
            let text = frame_text(&bound);
            if text.len() <= max_frame_bytes() {
                self.outbox.push(text);
            }
        }
    }
}

impl Rooms {
    pub fn new(rooms: Vec<MockRoom>) -> Rooms {
        Rooms { rooms, ..Rooms::default() }
    }

    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    fn count(&self, path: &str) -> usize {
        self.members.iter().filter(|m| m.path == path).count()
    }

    /// Joins the first room whose pattern matches `path`; its greeting is in the outbox at once.
    pub fn join(&mut self, path: &str, query: BTreeMap<String, String>, now: u64) -> Result<MemberId, Refused> {
        let path = url_path(path);
        let found = self.rooms.iter().enumerate().find_map(|(at, room)| match_path(&room.path, &path).map(|params| (at, params)));
        let Some((at, params)) = found.filter(|_| self.ended.is_none()) else {
            return Err(Refused { status: 404, message: format!("No mock room matches {path}.") });
        };
        if self.count(&path) >= MAX_MOCK_ROOM_MEMBERS {
            return Err(Refused { status: 503, message: format!("Mock room {path} already has {MAX_MOCK_ROOM_MEMBERS} connections.") });
        }
        let room = &self.rooms[at];
        let mut ahead: Vec<(u64, usize)> = room.timeline.iter().enumerate().map(|(entry, (after, _))| (now + after, entry)).collect();
        ahead.sort_by_key(|(due, _)| *due);
        let id = MemberId(self.next);
        self.next += 1;
        let mut member = Member { id, path, room: at, params, query, ahead: ahead.into(), outbox: Vec::new() };
        for frame in &room.on_connect {
            member.deliver(frame);
        }
        self.members.push(member);
        Ok(id)
    }

    /// Delivers the timeline frames that are due at `now`.
    pub fn advance(&mut self, now: u64) {
        for member in &mut self.members {
            while let Some((_, entry)) = member.ahead.front().copied().filter(|(due, _)| *due <= now) {
                member.ahead.pop_front();
                member.deliver(&self.rooms[member.room].timeline[entry].1);
            }
        }
    }

    /// Whether `text` fits a frame, and the path it goes to, for [`Rooms::spread`].
    pub fn addressed(path: &str, frame: &Value) -> Option<(String, String)> {
        let text = frame_text(frame);
        (text.len() <= max_frame_bytes()).then(|| (url_path(path), text))
    }

    /// Gives `text` to every member of `path`; the number it reached.
    pub fn spread(&mut self, path: &str, text: &str) -> usize {
        if self.ended.is_some() {
            return 0;
        }
        let mut reached = 0;
        for member in self.members.iter_mut().filter(|m| m.path == path) {
            member.outbox.push(text.to_owned());
            reached += 1;
        }
        reached
    }

    /// A member's own frame: its room's path, or `None` when it has left or the frame is too large.
    pub fn send(&mut self, from: MemberId, text: &str) -> Option<String> {
        let sender = self.members.iter_mut().find(|m| m.id == from)?;
        if self.ended.is_some() || text.len() > max_frame_bytes() {
            return None;
        }
        let (path, room) = (sender.path.clone(), &self.rooms[sender.room]);
        if room.echo {
            sender.outbox.push(text.to_owned());
        }
        if room.relay {
            for other in self.members.iter_mut().filter(|m| m.path == path && m.id != from) {
                other.outbox.push(text.to_owned());
            }
        }
        Some(path)
    }

    pub fn leave(&mut self, who: MemberId) {
        self.members.retain(|m| m.id != who);
    }

    /// The backend is replaced, cleared or gone: every member is told `reason`.
    pub fn close_all(&mut self, reason: &str) {
        for member in &mut self.members {
            member.ahead.clear();
        }
        self.ended.get_or_insert_with(|| reason.to_owned());
    }

    pub fn take(&mut self, who: MemberId) -> Delivery {
        let member = self.members.iter_mut().find(|m| m.id == who);
        let frames = member.map(|m| std::mem::take(&mut m.outbox)).unwrap_or_default();
        Delivery { frames, closed: self.ended.clone().map(|reason| (1001, reason)) }
    }
}
