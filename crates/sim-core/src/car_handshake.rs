//! Whether a Desktop Head Unit's handshake with the phone works (#3353), read from what #2337
//! observed: `dhu.log`'s tail and the phone's `ss -ltn` and `ss -tn` output. Pure: the reads and
//! the recovery are `sim-api`'s.

/// The head unit server's port on the phone.
const SERVER_PORT: u16 = 5277;

/// How far a DHU got with the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handshake {
    /// The phone reported its protocol version: the projection works.
    Connected,
    /// The server took the connection and never answered: the DHU printed `connected.` (or
    /// finished TLS) with no protocol version, and the phone holds an un-accepted connection in
    /// the server's backlog. Restarting the head unit server clears it.
    Stalled,
    /// The connection dropped after it was made (`Critical error 3 detail: 52`,
    /// `CONNECTING->DISCONNECTING`, "Failed to read from transport").
    Dropped,
    /// No verdict yet: the handshake may still be running.
    Pending,
}

impl Handshake {
    pub fn as_str(self) -> &'static str {
        match self {
            Handshake::Connected => "connected",
            Handshake::Stalled => "stalled",
            Handshake::Dropped => "dropped",
            Handshake::Pending => "pending",
        }
    }
}

/// What `dhu.log` says happened last.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Linked,
    Connected,
    Dropped,
}

fn event(line: &str) -> Option<Event> {
    if line.contains("Phone reported protocol version") {
        Some(Event::Connected)
    } else if line.contains("detail: 52") || line.contains("CONNECTING->DISCONNECTING") || line.contains("Failed to read from transport") {
        Some(Event::Dropped)
    } else if line.contains("SSL negotiation finished successfully")
        || line.trim().ends_with("connected.") && !line.contains("disconnected.")
    {
        Some(Event::Linked)
    } else {
        None
    }
}

/// Whether `ss` output shows a connection on the server's port waiting un-accepted: a `LISTEN` row
/// whose Recv-Q (the backlog) is not 0, or an `ESTABLISHED` row on the port with unread data.
/// Rows read `State Recv-Q Send-Q Local Peer` or `Netid State Recv-Q Send-Q Local Peer`, or
/// (as #2337 saw them) with the state last; the two numbers before the local address are Recv-Q
/// and Send-Q in each form.
pub fn backlog(ss: &str) -> bool {
    let suffix = format!(":{SERVER_PORT}");
    ss.lines().any(|line| {
        let t: Vec<&str> = line.split_whitespace().collect();
        let Some(local) = t.iter().position(|w| w.ends_with(&suffix)) else { return false };
        let relevant = t.iter().any(|w| matches!(*w, "LISTEN" | "ESTABLISHED" | "ESTAB"));
        let recv = local.checked_sub(2).and_then(|i| t[i].parse::<u32>().ok());
        relevant && t[local - 1].parse::<u32>().is_ok() && recv.is_some_and(|n| n > 0)
    })
}

/// Classifies a DHU's handshake from `dhu_log` (the log's tail) and `ss_ltn` (the phone's
/// `ss -ltn` and `ss -tn`, concatenated). The log's last decisive line wins, so a drop followed by
/// a reconnect that reports its version reads as `Connected`.
pub fn classify(dhu_log: &str, ss_ltn: &str) -> Handshake {
    let mut linked = false;
    let mut last = None;
    for e in dhu_log.lines().filter_map(event) {
        match e {
            Event::Linked => linked = true,
            Event::Connected | Event::Dropped => {
                last = Some(e);
                linked = false;
            }
        }
    }
    match last {
        Some(Event::Connected) if !linked => Handshake::Connected,
        Some(Event::Dropped) if !linked => Handshake::Dropped,
        _ if linked && backlog(ss_ltn) => Handshake::Stalled,
        _ => Handshake::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STALLED_SS: &str = "State  Recv-Q Send-Q Local Address:Port Peer Address:Port\n\
        LISTEN      1      0            *:5277            *:*\n\
        tcp6       1      0 ::ffff:10.0.2.15:5277   ::ffff:10.0.2.2:53189   ESTABLISHED\n";
    const HEALTHY_SS: &str = "LISTEN      0      0            *:5277            *:*\n\
        tcp6       0      0 ::ffff:10.0.2.15:5277   ::ffff:10.0.2.2:53190   ESTABLISHED\n";

    #[test]
    fn connected_with_no_version_and_a_backlog_is_stalled() {
        assert_eq!(classify("starting\nconnected.\n", STALLED_SS), Handshake::Stalled);
        assert_eq!(classify("connected.\nssl state=SSL negotiation finished successfully\n", STALLED_SS), Handshake::Stalled);
    }

    #[test]
    fn connected_with_an_empty_backlog_is_still_pending() {
        assert_eq!(classify("connected.\n", HEALTHY_SS), Handshake::Pending);
        assert_eq!(classify("connected.\nSSL negotiation finished successfully\n", ""), Handshake::Pending);
    }

    #[test]
    fn the_protocol_version_line_is_connected() {
        let log = "connected.\nSSL negotiation finished successfully\nPhone reported protocol version 1.7\n";
        assert_eq!(classify(log, HEALTHY_SS), Handshake::Connected);
        // A stale backlog doesn't undo a reported version.
        assert_eq!(classify(log, STALLED_SS), Handshake::Connected);
    }

    #[test]
    fn a_drop_after_tls_is_dropped() {
        let log = "SSL negotiation finished successfully\nCAR.SERVICE: Critical error 3 detail: 52 msg: io error\n";
        assert_eq!(classify(log, HEALTHY_SS), Handshake::Dropped);
        assert_eq!(classify("Car connection state changed: CONNECTING->DISCONNECTING\n", ""), Handshake::Dropped);
        assert_eq!(classify("Failed to read from transport - disconnect. Exiting...\n", ""), Handshake::Dropped);
    }

    #[test]
    fn the_last_decisive_line_wins() {
        let drop_then_connect = "detail: 52\nconnected.\nPhone reported protocol version 1.7\n";
        assert_eq!(classify(drop_then_connect, ""), Handshake::Connected);
        let connect_then_drop = "Phone reported protocol version 1.7\nCONNECTING->DISCONNECTING\n";
        assert_eq!(classify(connect_then_drop, ""), Handshake::Dropped);
        // A drop, then a new connection that never answers.
        assert_eq!(classify("detail: 52\nconnected.\n", STALLED_SS), Handshake::Stalled);
    }

    #[test]
    fn nothing_yet_is_pending() {
        assert_eq!(classify("", ""), Handshake::Pending);
        assert_eq!(classify("disconnected.\n", STALLED_SS), Handshake::Pending);
        assert_eq!(classify("", STALLED_SS), Handshake::Pending);
    }

    #[test]
    fn backlog_reads_the_server_port_only() {
        assert!(backlog(STALLED_SS));
        assert!(!backlog(HEALTHY_SS));
        assert!(!backlog("LISTEN 1 0 *:5555 *:*\n"));
        assert!(!backlog("LISTEN 1 0 *:15277 *:*\n"));
        assert!(backlog("tcp LISTEN 3 0 [::]:5277 [::]:*\n"));
        assert!(backlog("ESTAB 1 0 10.0.2.15:5277 10.0.2.2:53189\n"));
    }
}
