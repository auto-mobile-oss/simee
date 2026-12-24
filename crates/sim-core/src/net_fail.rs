//! `network_shape`'s `fail` (#4769): refused connections and names that don't resolve, for a number
//! of calls or a time. The iOS shaper (`netshape.c`) and emu's NAT each apply it below the proxy,
//! so an app sees what a dead server or a missing name gives it.
//!
//! A hit is a call, not an attempt: a client that tries each address of a name, or asks for its A
//! and AAAA records, makes one ([`Failing::take`]).
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// The longest `duration_s`: a day.
pub const MAX_DURATION_S: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// New connections are refused.
    Refused,
    /// Names don't resolve.
    Dns,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Refused => "refused",
            Kind::Dns => "dns",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        [Kind::Refused, Kind::Dns].into_iter().find(|k| k.as_str() == s)
    }
}

/// What fails, and until when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fail {
    pub kind: Kind,
    /// A host name (its subdomains too) or an address; every host without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Calls that fail before the rest go through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<u64>,
}

impl Fail {
    pub fn check(&self) -> Result<(), String> {
        if let Some(h) = &self.host {
            let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
            if h.is_empty() || h.len() > 127 || !h.chars().all(fits) {
                return Err(format!("`fail.host` is a host name or an address, not `{h}`"));
            }
        }
        if self.limit == Some(0) {
            return Err("`fail.limit` is 1 or more calls".into());
        }
        match self.duration_s {
            Some(s) if !(1..=MAX_DURATION_S).contains(&s) => {
                Err(format!("`fail.duration_s` {s} is out of range; it takes 1 to {MAX_DURATION_S}"))
            }
            _ => Ok(()),
        }
    }

    /// Whether `host` (a name or an address) is one that fails.
    pub fn matches(&self, host: &str) -> bool {
        let Some(want) = &self.host else { return true };
        let (host, want) = (host.trim_end_matches('.').to_ascii_lowercase(), want.trim_end_matches('.').to_ascii_lowercase());
        host == want || host.strip_suffix(&want).is_some_and(|h| h.ends_with('.'))
    }

    /// As emu's `network fail` console command takes it: `<kind> <host|*> <limit> <seconds>`, 0
    /// for no limit and no end.
    pub fn words(&self) -> String {
        let host = self.host.as_deref().unwrap_or("*");
        format!("{} {host} {} {}", self.kind.as_str(), self.limit.unwrap_or(0), self.duration_s.unwrap_or(0))
    }

    /// Reads [`words`](Self::words).
    pub fn from_words(words: &[&str]) -> Result<Fail, String> {
        let [kind, host, limit, seconds] = words else { return Err("it takes <kind> <host|*> <limit> <seconds>".into()) };
        let number = |what: &str, s: &str| match s.parse::<u64>() {
            Ok(0) => Ok(None),
            Ok(n) => Ok(Some(n)),
            Err(_) => Err(format!("`{s}` isn't a {what}")),
        };
        let fail = Fail {
            kind: Kind::parse(kind).ok_or_else(|| format!("`{kind}` is neither refused nor dns"))?,
            host: (*host != "*").then(|| (*host).to_owned()),
            limit: number("limit", limit)?,
            duration_s: number("number of seconds", seconds)?,
        };
        fail.check()?;
        Ok(fail)
    }
}

/// A [`Fail`] in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failing {
    pub fail: Fail,
    since: Instant,
    hits: u64,
    /// The call the last hit was, and what of it has failed: addresses, or record types.
    call: Option<(String, Vec<String>)>,
}

impl Failing {
    pub fn new(fail: Fail, now: Instant) -> Failing {
        Failing { fail, since: now, hits: 0, call: None }
    }

    /// Whether an attempt at `host` fails. `part` is which of its addresses or record types this
    /// is: one the last call hasn't tried yet belongs to that call, and one it has starts the next.
    pub fn take(&mut self, kind: Kind, host: &str, part: &str, now: Instant) -> bool {
        if kind != self.fail.kind || !self.fail.matches(host) || self.timed_out(now) {
            return false;
        }
        if let Some((last, parts)) = &mut self.call
            && last.eq_ignore_ascii_case(host)
            && !parts.iter().any(|p| p == part)
        {
            parts.push(part.to_owned());
            return true;
        }
        if self.fail.limit.is_some_and(|l| self.hits >= l) {
            return false;
        }
        self.hits += 1;
        self.call = Some((host.to_owned(), vec![part.to_owned()]));
        true
    }

    fn timed_out(&self, now: Instant) -> bool {
        self.fail.duration_s.is_some_and(|s| now.saturating_duration_since(self.since) >= Duration::from_secs(s))
    }

    /// What `network_state` reports.
    pub fn report(&self, now: Instant) -> Report {
        let ended = self.timed_out(now) || self.fail.limit.is_some_and(|l| self.hits >= l);
        Report { fail: self.fail.clone(), hits: self.hits, ended }
    }
}

/// A [`Fail`], the calls it failed so far, and whether it is over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub fail: Fail,
    pub hits: u64,
    pub ended: bool,
}

impl Report {
    /// emu's `network fail` answer: [`Fail::words`], the hits, and `ended` or `active`.
    pub fn line(&self) -> String {
        format!("{} {} {}", self.fail.words(), self.hits, if self.ended { "ended" } else { "active" })
    }

    pub fn parse(line: &str) -> Option<Report> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [fail @ .., hits, state] = &words[..] else { return None };
        Some(Report { fail: Fail::from_words(fail).ok()?, hits: hits.parse().ok()?, ended: *state == "ended" })
    }
}

/// The answer to a DNS query that no such name exists: the query with its flags turned into an
/// answer's (RFC 1035 §4.1.1). `None` for what isn't a query.
pub fn no_such_name(query: &[u8]) -> Option<Vec<u8>> {
    let mut answer = query.to_vec();
    let flags = answer.get_mut(2..12)?;
    if flags[0] & 0x80 != 0 {
        return None;
    }
    flags[0] |= 0x80;
    flags[1] = 0x83; // recursion available, NXDOMAIN
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fail(kind: Kind, host: Option<&str>, limit: Option<u64>, duration_s: Option<u64>) -> Fail {
        Fail { kind, host: host.map(str::to_owned), limit, duration_s }
    }

    #[test]
    fn a_hit_is_a_call_whatever_addresses_it_tries() {
        let t = Instant::now();
        let mut f = Failing::new(fail(Kind::Refused, Some("example.com"), Some(2), None), t);
        assert!(!f.take(Kind::Refused, "other.test", "1.1.1.1", t), "another host");
        assert!(!f.take(Kind::Dns, "example.com", "A", t), "another kind");
        assert!(f.take(Kind::Refused, "api.example.com", "1.1.1.1", t));
        assert!(f.take(Kind::Refused, "API.example.com", "2.2.2.2", t), "the same call's next address");
        assert_eq!(f.report(t).line(), "refused example.com 2 0 1 active");
        assert!(f.take(Kind::Refused, "api.example.com", "1.1.1.1", t), "the second call");
        assert!(f.report(t).ended);
        assert!(f.take(Kind::Refused, "api.example.com", "2.2.2.2", t), "and its next address, past the limit");
        assert!(!f.take(Kind::Refused, "api.example.com", "1.1.1.1", t), "the third goes through");
        assert_eq!(f.report(t).hits, 2);
    }

    #[test]
    fn a_duration_ends_it() {
        let t = Instant::now();
        let mut f = Failing::new(fail(Kind::Dns, None, None, Some(5)), t);
        assert!(f.take(Kind::Dns, "a.test", "A", t + Duration::from_secs(4)));
        assert!(!f.take(Kind::Dns, "a.test", "A", t + Duration::from_secs(5)));
        assert!(f.report(t + Duration::from_secs(5)).ended);
    }

    #[test]
    fn hosts_match_by_name_subdomain_or_address() {
        let f = fail(Kind::Dns, Some("Example.com"), None, None);
        assert!(f.matches("example.com.") && f.matches("a.b.example.COM"));
        assert!(!f.matches("notexample.com") && !f.matches("example.com.evil.test"));
        assert!(fail(Kind::Refused, Some("10.0.2.2"), None, None).matches("10.0.2.2"));
        assert!(fail(Kind::Refused, None, None, None).matches("anything"));
    }

    #[test]
    fn words_and_reports_read_back_and_bad_ones_say_why() {
        for f in [fail(Kind::Refused, None, None, None), fail(Kind::Dns, Some("a.test"), Some(3), Some(60))] {
            let words = f.words();
            assert_eq!(Fail::from_words(&words.split(' ').collect::<Vec<_>>()), Ok(f.clone()));
            let r = Report { fail: f, hits: 7, ended: true };
            assert_eq!(Report::parse(&r.line()), Some(r));
        }
        let bad = |w: &str| Fail::from_words(&w.split(' ').collect::<Vec<_>>()).expect_err("refused");
        assert!(bad("dns *").contains("it takes"));
        assert!(bad("reset * 0 0").contains("neither"));
        assert!(bad("dns a/b 0 0").contains("fail.host"));
        assert!(bad("dns * x 0").contains("isn't a limit"));
        assert!(bad("dns * 0 86401").contains("out of range"));
        assert!(fail(Kind::Dns, None, Some(0), None).check().is_err());
        assert_eq!(Report::parse("OK"), None);
    }

    #[test]
    fn a_query_becomes_its_own_nxdomain_answer() {
        let query = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x04test\x00\x00\x01\x00\x01";
        let answer = no_such_name(query).expect("an answer");
        assert_eq!(answer[..4], [0x12, 0x34, 0x81, 0x83]);
        assert_eq!(answer[4..], query[4..]);
        assert_eq!(crate::dns::parse(&answer).expect("parses").rcode, 3);
        assert_eq!(no_such_name(&answer), None, "already an answer");
        assert_eq!(no_such_name(&query[..11]), None, "too short");
    }
}
