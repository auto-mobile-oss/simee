//! The tickets of the HTTP transport's routes that take no bearer token, because what opens them is a
//! page: `/stream.avcc` ([`crate::viewer`]) and a recording's files ([`crate::recording_files`]).
//!
//! A ticket is random and names one thing. A call that passed the client's policy made it, and it carries
//! that client's guarded backend, so whatever it opens is checked against the same policy. One that nobody
//! has used for [`TICKET_IDLE`] is forgotten, none lasts past [`TICKET_MAX`], and at most [`MAX_TICKETS`]
//! are kept (the oldest go first). Where the server authenticates, a ticket opens only once bound to the
//! credential it was made under, and only while that credential still checks out.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::backend::Backend;

/// How long a ticket lasts unused.
pub const TICKET_IDLE: Duration = Duration::from_secs(600);
/// The longest a ticket lasts, used or not: nothing is held open past it either.
pub const TICKET_MAX: Duration = Duration::from_secs(3600);
/// Tickets kept at once.
pub const MAX_TICKETS: usize = 64;

struct Ticket<W> {
    what: W,
    backend: Arc<dyn Backend>,
    used: Instant,
    born: Instant,
    /// The `Authorization` header of the request that got the ticket, once the transport said it.
    credential: Option<String>,
}

/// A live ticket's claim: what it opens, and until when.
pub struct Claimed<W> {
    pub what: W,
    pub backend: Arc<dyn Backend>,
    /// The credential the ticket was made under, to check again while something it opened runs.
    pub credential: Option<String>,
    /// When the ticket's absolute lifetime ends.
    pub expires: Instant,
}

/// One route's tickets, each for a `W`.
pub struct Tickets<W> {
    /// What comes right before the ticket in the URLs that carry it.
    marker: &'static str,
    kept: Mutex<HashMap<String, Ticket<W>>>,
    authenticated: bool,
    /// Whether a ticket not bound yet stays when it is refused.
    keeps_unbound: bool,
}

impl<W: Clone> Tickets<W> {
    /// No ticket yet; `marker` comes right before one in its URL.
    pub fn new(marker: &'static str) -> Tickets<W> {
        Tickets { marker, kept: Mutex::default(), authenticated: false, keeps_unbound: false }
    }

    /// The same for a server that authenticates its clients.
    pub fn authenticated(mut self) -> Tickets<W> {
        self.authenticated = true;
        self
    }

    /// The same, but a ticket that comes back before it is bound is only refused, not forgotten.
    pub fn keeping_unbound(mut self) -> Tickets<W> {
        self.keeps_unbound = true;
        self
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Ticket<W>>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A ticket for `what`, opened through `backend` (the calling client's guarded backend).
    pub fn issue(&self, what: W, backend: Arc<dyn Backend>, now: Instant) -> io::Result<String> {
        let ticket = sim_core::entropy::hex(32)?;
        let mut kept = self.lock();
        kept.retain(|_, t| live(t, now));
        while kept.len() >= MAX_TICKETS {
            let Some(oldest) = kept.iter().min_by_key(|(_, t)| t.used).map(|(k, _)| k.clone()) else { break };
            kept.remove(&oldest);
        }
        kept.insert(ticket.clone(), Ticket { what, backend, used: now, born: now, credential: None });
        Ok(ticket)
    }

    /// Binds the tickets whose URLs `text` (a response to the client) carries to `credential`, the
    /// `Authorization` header that request passed. A ticket already bound keeps its first.
    pub fn bind(&self, text: &str, credential: &str) {
        let mut kept = self.lock();
        for (at, _) in text.match_indices(self.marker) {
            let after = &text[at + self.marker.len()..];
            let id = &after[..after.bytes().take_while(u8::is_ascii_hexdigit).count()];
            if let Some(t) = kept.get_mut(id)
                && t.credential.is_none()
            {
                t.credential = Some(credential.to_owned());
            }
        }
    }

    /// What `ticket` opens, if it is live and its credential still `valid`; using it keeps it
    /// idle-live, never past [`TICKET_MAX`]. A ticket whose credential fails is forgotten.
    pub fn claim(&self, ticket: &str, now: Instant, valid: &dyn Fn(&str) -> bool) -> Option<Claimed<W>> {
        let mut kept = self.lock();
        let t = kept.get_mut(ticket)?;
        let credential_ok = match &t.credential {
            Some(c) => valid(c),
            None => !self.authenticated,
        };
        if live(t, now) && t.credential.is_none() && !credential_ok && self.keeps_unbound {
            return None;
        }
        if !live(t, now) || !credential_ok {
            kept.remove(ticket);
            return None;
        }
        t.used = now;
        Some(Claimed { what: t.what.clone(), backend: t.backend.clone(), credential: t.credential.clone(), expires: t.born + TICKET_MAX })
    }

    /// Says that something `ticket` opened is still in use, which keeps it as a claim does.
    pub fn touch(&self, ticket: &str, now: Instant) {
        if let Some(t) = self.lock().get_mut(ticket) {
            t.used = t.used.max(now);
        }
    }
}

fn live<W>(t: &Ticket<W>, now: Instant) -> bool {
    now.saturating_duration_since(t.used) < TICKET_IDLE && now.saturating_duration_since(t.born) < TICKET_MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    impl Backend for Nothing {
        fn call(&self, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
            Err("nothing".into())
        }
    }

    #[test]
    fn a_ticket_in_use_stays_past_its_idle_time_but_not_past_its_life() {
        let tickets = Tickets::new("/x/");
        let t0 = Instant::now();
        let (used, idle) = (tickets.issue(1, Arc::new(Nothing), t0).expect("one"), tickets.issue(2, Arc::new(Nothing), t0).expect("two"));
        let mut now = t0;
        while now + TICKET_IDLE / 2 < t0 + TICKET_MAX {
            now += TICKET_IDLE / 2;
            tickets.touch(&used, now);
        }
        assert_eq!(tickets.claim(&used, now, &|_| true).expect("in use").what, 1);
        assert!(tickets.claim(&idle, now, &|_| true).is_none());
        tickets.touch(&used, t0 + TICKET_MAX);
        assert!(tickets.claim(&used, t0 + TICKET_MAX, &|_| true).is_none());
    }

    #[test]
    fn a_ticket_that_comes_back_before_it_is_bound_is_refused_and_may_be_kept() {
        let tickets = Tickets::new("/x/").authenticated().keeping_unbound();
        let t0 = Instant::now();
        let ticket = tickets.issue(1, Arc::new(Nothing), t0).expect("one");
        assert!(tickets.claim(&ticket, t0, &|_| true).is_none(), "unbound");
        tickets.bind(&format!("http://h/x/{ticket}/"), "Bearer one");
        assert!(tickets.claim(&ticket, t0, &|c| c == "Bearer one").is_some());
        assert!(tickets.claim(&ticket, t0, &|_| false).is_none(), "revoked");
        assert!(tickets.claim(&ticket, t0, &|_| true).is_none(), "and forgotten");
    }
}
