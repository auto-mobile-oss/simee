//! The device pool policy (#3328, docs/design/session-broker.md "Pool" and "Admission and the
//! host verdict"). Pure: a pool's settings, a snapshot of its members, the host verdict, the
//! number of sessions waiting and `now` (seconds on any clock the caller keeps) go in, and a list
//! of [`Action`]s comes out. The caller carries them out (`boot_many`, `park`, `farm_ceiling`)
//! and calls again; nothing here sleeps or reads a clock, so tests run on a simulated one.
//!
//! The rules, in the order [`plan`] applies them:
//!
//! 1. An idle member that discovery no longer reports ([`Liveness::Stale`]) or that has reached
//!    `max_uses` is retired. A member in use is left to finish and is retired once idle.
//! 2. Idle members past `idle_ttl_s` are shut down, oldest first, down to `warm_min` (a waiting
//!    session also holds one back: it will take that member).
//! 3. Under `backoff`, idle iOS members that are not parked are parked (when the pool parks), and
//!    one idle member above `warm_min` is shut down, oldest first, per pass.
//! 4. Parked idle members are unparked for waiting sessions, whatever the verdict: reuse adds no
//!    host load.
//! 5. Only under `admit` and while no session waits: a lost member is replaced and the pool boots
//!    up to `warm_min`, never past `max`. A boot never queues ahead of a session.
//!
//! A draining pool (`pool_drain`) does none of that: every member not in use is shut down, whatever
//! the verdict, and one a session holds goes once the session gives it back.
//!
//! Quarantined members are left alone and never count toward `warm_min`; they do count toward
//! `max`, because they still hold a device.

use serde::{Deserialize, Serialize};

pub use super::verdict::Verdict;

/// Default `idle_ttl_s`.
pub const DEFAULT_IDLE_TTL_S: u64 = 1800;
/// Default `max_uses`.
pub const DEFAULT_MAX_USES: u32 = 20;

/// A pool's settings. `name` is the requirement digest for a default pool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pool {
    pub name: String,
    /// Warm members to keep (booted, or on their way, and not in use).
    pub warm_min: u32,
    /// The most members the pool holds, quarantined ones included. `None` is unbounded.
    pub max: Option<u32>,
    /// Seconds a member may sit idle before it is reaped.
    pub idle_ttl_s: u64,
    /// Sessions a member serves before it is retired; `0` means no limit.
    pub max_uses: u32,
    /// Park idle iOS members under `backoff`.
    pub park: bool,
    /// Let every member go as it falls idle and boot none.
    #[serde(default)]
    pub draining: bool,
}

impl Pool {
    /// A pool with the design's defaults: `warm_min: 0`, `idle_ttl_s: 1800`, `max_uses: 20`,
    /// `park: true`, no `max`.
    pub fn new(name: impl Into<String>) -> Self {
        Pool {
            name: name.into(),
            warm_min: 0,
            max: None,
            idle_ttl_s: DEFAULT_IDLE_TTL_S,
            max_uses: DEFAULT_MAX_USES,
            park: true,
            draining: false,
        }
    }
}

/// Reads a positive whole number of seconds the strict way AutoMobile's pool timeout does: plain
/// base-10 digits with surrounding whitespace trimmed. `0`, a sign, a fraction, an exponent or a
/// numeric prefix (`30abc`) is a typo, so the caller's `fallback` is used instead.
pub fn positive_seconds(raw: &str, fallback: u64) -> u64 {
    let t = raw.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return fallback;
    }
    match t.parse::<u64>() {
        Ok(n) if n > 0 => n,
        _ => fallback,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Creating,
    /// Booting and settling.
    Warming,
    /// Leased to the pool, parked where the platform allows.
    Idle,
    /// Leased to a session.
    Assigned,
    Resetting,
    Quarantined,
    Destroying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Android,
    Ios,
}

/// Whether the host's own device listing still shows a member, from [`liveness`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    #[default]
    Assignable,
    /// The source that would list the device completed and did not list it: it is gone.
    Stale,
    /// No source that could judge completed: keep the member.
    Unknown,
}

/// One discovery sweep of the booted iOS-family devices (AutoMobile's `IosLivenessSnapshot`).
/// `fresh_ids` holds only devices a source observed this sweep: a listing replayed from an older
/// sweep is not proof of presence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub simulator_ok: bool,
    pub physical_ok: bool,
    pub tvos_ok: bool,
    pub visionos_ok: bool,
    pub fresh_ids: Vec<String>,
}

/// The kind of source that would list a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Simulator,
    Physical,
    Tvos,
    Visionos,
    /// Android and watchOS binds confirm presence by their own listing before they get here.
    Other,
}

/// Judges one idle member against a sweep. A fresh sighting by any source keeps it; only the
/// source that would have listed it can call it gone, and a sweep with none completed says
/// nothing (`None` is that case).
pub fn liveness(id: &str, source: Source, sweep: Option<&Sweep>) -> Liveness {
    if source == Source::Other {
        return Liveness::Assignable;
    }
    let Some(s) = sweep else { return Liveness::Unknown };
    if s.fresh_ids.iter().any(|f| f == id) {
        return Liveness::Assignable;
    }
    let ok = match source {
        Source::Visionos => s.visionos_ok,
        Source::Tvos => s.tvos_ok,
        Source::Physical => s.physical_ok,
        _ => s.simulator_ok,
    };
    if ok { Liveness::Stale } else { Liveness::Unknown }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub state: MemberState,
    pub platform: Platform,
    /// Sessions served so far.
    pub uses: u32,
    /// When the member entered `idle` (seconds); orders reaping and shedding, oldest first.
    pub idle_since_s: u64,
    pub parked: bool,
    /// The device is gone (crashed, deleted outside the pool): its record remains.
    pub lost: bool,
    #[serde(default)]
    pub liveness: Liveness,
}

impl Member {
    pub fn new(id: impl Into<String>, state: MemberState, platform: Platform) -> Self {
        Member { id: id.into(), state, platform, uses: 0, idle_since_s: 0, parked: false, lost: false, liveness: Liveness::Assignable }
    }

    fn idle(&self) -> bool {
        self.state == MemberState::Idle && !self.lost
    }

    /// Counts toward `warm_min`: ready, or on its way to ready.
    fn warm(&self) -> bool {
        !self.lost && matches!(self.state, MemberState::Creating | MemberState::Warming | MemberState::Idle | MemberState::Resetting)
    }

    /// Holds a device that exists (or is being made), so counts toward `max`.
    fn holds_device(&self) -> bool {
        !self.lost && self.state != MemberState::Destroying
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetireReason {
    MaxUses,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    /// Idle past `idle_ttl_s`.
    Idle,
    /// Shed under `backoff`.
    Backoff,
    /// The pool is draining.
    Drain,
}

/// What the caller should do next. `Boot` goes through `boot_many` with `admission: "refuse"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Boot `count` new members.
    Boot {
        count: u32,
    },
    Park {
        id: String,
    },
    Unpark {
        id: String,
    },
    /// Stop an idle member and drop it from the pool.
    Shutdown {
        id: String,
        reason: ShutdownReason,
    },
    /// Destroy an idle member that served its turn or no longer exists on the host.
    Retire {
        id: String,
        reason: RetireReason,
    },
    /// A lost member: drop its record and boot a new one in its place.
    Replace {
        id: String,
    },
}

fn oldest_first(members: &mut [&Member]) {
    members.sort_by(|a, b| a.idle_since_s.cmp(&b.idle_since_s).then_with(|| a.id.cmp(&b.id)));
}

/// The next actions for one pool. See the module documentation for the rules.
pub fn plan(pool: &Pool, members: &[Member], verdict: Verdict, waiting_sessions: u32, now: u64) -> Vec<Action> {
    if pool.draining {
        let free = |m: &&Member| !matches!(m.state, MemberState::Assigned | MemberState::Quarantined | MemberState::Destroying);
        return members
            .iter()
            .filter(free)
            .map(|m| match m.lost {
                true => Action::Retire { id: m.id.clone(), reason: RetireReason::Stale },
                false => Action::Shutdown { id: m.id.clone(), reason: ShutdownReason::Drain },
            })
            .collect();
    }
    let mut actions = Vec::new();
    let waiting = waiting_sessions as usize;
    let warm_min = pool.warm_min as usize;
    // Members no rule below touches again.
    let mut gone: Vec<&str> = Vec::new();

    // 1. Retirement.
    let mut idle: Vec<&Member> = members.iter().filter(|m| m.idle()).collect();
    oldest_first(&mut idle);
    for m in &idle {
        let reason = if m.liveness == Liveness::Stale {
            Some(RetireReason::Stale)
        } else if pool.max_uses > 0 && m.uses >= pool.max_uses {
            Some(RetireReason::MaxUses)
        } else {
            None
        };
        if let Some(reason) = reason {
            actions.push(Action::Retire { id: m.id.clone(), reason });
            gone.push(&m.id);
        }
    }
    idle.retain(|m| !gone.contains(&m.id.as_str()));
    let mut warm =
        members.iter().filter(|m| m.warm()).count() - members.iter().filter(|m| m.warm() && gone.contains(&m.id.as_str())).count();
    let mut held = members.iter().filter(|m| m.holds_device()).count() - gone.len();
    // Idle members a waiting session will take are not surplus.
    let keep = warm_min.max(waiting);

    // 2. Idle reaping, oldest first, down to the keep line.
    for m in &idle {
        if warm <= keep {
            break;
        }
        if now.saturating_sub(m.idle_since_s) >= pool.idle_ttl_s {
            actions.push(Action::Shutdown { id: m.id.clone(), reason: ShutdownReason::Idle });
            gone.push(&m.id);
            warm -= 1;
            held -= 1;
        }
    }
    idle.retain(|m| !gone.contains(&m.id.as_str()));

    // 3. Backoff: park what stays, shed one.
    if verdict == Verdict::Backoff {
        // A waiting session takes the oldest members, so the one shed is the next in line.
        if warm > keep
            && let Some(m) = idle.get(waiting)
        {
            actions.push(Action::Shutdown { id: m.id.clone(), reason: ShutdownReason::Backoff });
            gone.push(&m.id);
            warm -= 1;
            held -= 1;
            idle.remove(waiting);
        }
        if pool.park {
            // The oldest `waiting` members are about to be taken by sessions.
            let parkable = idle.iter().filter(|m| m.platform == Platform::Ios && !m.parked).skip(waiting);
            for m in parkable {
                actions.push(Action::Park { id: m.id.clone() });
            }
        }
    }

    // 4. Unpark for waiting sessions.
    for m in idle.iter().filter(|m| m.parked).take(waiting) {
        actions.push(Action::Unpark { id: m.id.clone() });
    }

    // 5. Replacement and warm-up.
    if verdict == Verdict::Admit && waiting == 0 {
        let cap = pool.max.map_or(usize::MAX, |m| m as usize);
        let mut boots = 0usize;
        let mut lost: Vec<&Member> = members
            .iter()
            .filter(|m| m.lost && !matches!(m.state, MemberState::Assigned | MemberState::Quarantined | MemberState::Destroying))
            .collect();
        lost.sort_by(|a, b| a.id.cmp(&b.id));
        for m in lost {
            if held + boots >= cap {
                break;
            }
            actions.push(Action::Replace { id: m.id.clone() });
            boots += 1;
        }
        let want = warm_min.saturating_sub(warm + boots);
        let room = cap.saturating_sub(held + boots);
        let count = want.min(room);
        if count > 0 {
            actions.push(Action::Boot { count: count as u32 });
        }
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use MemberState::*;

    fn pool(warm_min: u32, max: Option<u32>) -> Pool {
        Pool { warm_min, max, ..Pool::new("p") }
    }

    fn idle(id: &str, since: u64) -> Member {
        Member { idle_since_s: since, ..Member::new(id, Idle, Platform::Android) }
    }

    fn ios(id: &str, since: u64, parked: bool) -> Member {
        Member { idle_since_s: since, parked, ..Member::new(id, Idle, Platform::Ios) }
    }

    fn st(id: &str, state: MemberState) -> Member {
        Member::new(id, state, Platform::Android)
    }

    #[test]
    fn defaults_match_the_design() {
        let p = Pool::new("d");
        assert_eq!((p.warm_min, p.max, p.idle_ttl_s, p.max_uses, p.park), (0, None, 1800, 20, true));
        assert!(plan(&p, &[], Verdict::Admit, 0, 0).is_empty());
    }

    #[test]
    fn warms_up_to_warm_min_counting_booting_and_idle() {
        let p = pool(3, None);
        let m = [idle("a", 0), st("b", Warming)];
        assert_eq!(plan(&p, &m, Verdict::Admit, 0, 10), vec![Action::Boot { count: 1 }]);
        assert_eq!(plan(&p, &[], Verdict::Admit, 0, 10), vec![Action::Boot { count: 3 }]);
        let full = [idle("a", 0), st("b", Creating), st("c", Resetting)];
        assert!(plan(&p, &full, Verdict::Admit, 0, 10).is_empty());
    }

    #[test]
    fn warm_up_is_capped_at_max_and_assigned_members_count_toward_it() {
        let p = pool(4, Some(3));
        let m = [st("a", Assigned), idle("b", 0)];
        assert_eq!(plan(&p, &m, Verdict::Admit, 0, 0), vec![Action::Boot { count: 1 }]);
        assert!(plan(&p, &[st("a", Assigned), st("b", Assigned), st("c", Assigned)], Verdict::Admit, 0, 0).is_empty());
    }

    #[test]
    fn assigned_members_are_not_warm() {
        let p = pool(1, None);
        assert_eq!(plan(&p, &[st("a", Assigned)], Verdict::Admit, 0, 0), vec![Action::Boot { count: 1 }]);
    }

    #[test]
    fn no_warm_up_under_hold_or_backoff_or_while_a_session_waits() {
        let p = pool(2, None);
        assert!(plan(&p, &[], Verdict::Hold, 0, 0).is_empty());
        assert!(plan(&p, &[], Verdict::Backoff, 0, 0).is_empty());
        assert!(plan(&p, &[], Verdict::Admit, 1, 0).is_empty());
    }

    #[test]
    fn quarantined_members_are_left_alone_and_not_warm_but_hold_a_slot() {
        let p = pool(2, Some(3));
        let m = [st("q1", Quarantined), st("q2", Quarantined)];
        // Two quarantined fill two of three slots: one boot, not two.
        assert_eq!(plan(&p, &m, Verdict::Admit, 0, 0), vec![Action::Boot { count: 1 }]);
        // Never reaped, retired or shed however long and however bad the host.
        let mut q = st("q1", Quarantined);
        q.uses = 99;
        q.idle_since_s = 0;
        q.liveness = Liveness::Stale;
        assert!(plan(&pool(0, None), &[q], Verdict::Backoff, 0, 1_000_000).is_empty());
    }

    #[test]
    fn idle_members_are_reaped_after_ttl_oldest_first_down_to_warm_min() {
        let mut p = pool(1, None);
        p.idle_ttl_s = 100;
        let m = [idle("c", 30), idle("a", 10), idle("b", 20)];
        // At t=110 only "a" has idled 100 s.
        assert_eq!(plan(&p, &m, Verdict::Admit, 0, 110), vec![Action::Shutdown { id: "a".into(), reason: ShutdownReason::Idle }]);
        // At t=500 all are past it; one stays for warm_min, the newest.
        assert_eq!(
            plan(&p, &m, Verdict::Admit, 0, 500),
            vec![
                Action::Shutdown { id: "a".into(), reason: ShutdownReason::Idle },
                Action::Shutdown { id: "b".into(), reason: ShutdownReason::Idle },
            ]
        );
        assert!(plan(&pool(0, None), &[idle("a", 10)], Verdict::Admit, 0, 10 + 1799).is_empty());
        assert_eq!(plan(&pool(0, None), &[idle("a", 10)], Verdict::Admit, 0, 10 + 1800).len(), 1);
    }

    #[test]
    fn a_waiting_session_holds_back_reaping() {
        let m = [idle("a", 0), idle("b", 5)];
        let p = pool(0, None);
        assert_eq!(plan(&p, &m, Verdict::Admit, 1, 5000), vec![Action::Shutdown { id: "a".into(), reason: ShutdownReason::Idle }]);
        assert!(plan(&p, &m, Verdict::Admit, 2, 5000).is_empty());
    }

    #[test]
    fn max_uses_retires_an_idle_member_and_the_pool_warms_a_replacement() {
        let p = pool(1, None);
        let mut m = idle("a", 0);
        m.uses = 20;
        assert_eq!(
            plan(&p, &[m.clone()], Verdict::Admit, 0, 1),
            vec![Action::Retire { id: "a".into(), reason: RetireReason::MaxUses }, Action::Boot { count: 1 }]
        );
        // Under hold the retirement still happens; the replacement waits.
        assert_eq!(plan(&p, &[m.clone()], Verdict::Hold, 0, 1).len(), 1);
        // 19 uses is fine; an assigned member is left to finish; 0 means no limit.
        m.uses = 19;
        assert!(plan(&p, &[m.clone()], Verdict::Admit, 0, 1).is_empty());
        let mut a = st("b", Assigned);
        a.uses = 50;
        assert!(plan(&pool(0, None), &[a], Verdict::Admit, 0, 1).is_empty());
        let mut unlimited = pool(0, None);
        unlimited.max_uses = 0;
        m.uses = 5000;
        assert!(plan(&unlimited, &[m], Verdict::Admit, 0, 1).is_empty());
    }

    #[test]
    fn a_lost_member_is_replaced_only_under_admit() {
        let p = pool(0, Some(2));
        let mut lost = idle("a", 0);
        lost.lost = true;
        let m = [lost, idle("b", 0)];
        assert_eq!(plan(&p, &m, Verdict::Admit, 0, 1), vec![Action::Replace { id: "a".into() }]);
        assert!(plan(&p, &m, Verdict::Hold, 0, 1).is_empty());
        // Backoff sheds the live member but never replaces the lost one.
        assert!(!plan(&p, &m, Verdict::Backoff, 0, 1).contains(&Action::Replace { id: "a".into() }));
        assert!(plan(&p, &m, Verdict::Admit, 1, 1).is_empty());
    }

    #[test]
    fn a_replacement_counts_toward_warm_min_and_max() {
        let mut lost = idle("a", 0);
        lost.lost = true;
        // warm_min 2: the replacement is one boot, one more is plain warm-up.
        assert_eq!(
            plan(&pool(2, None), &[lost.clone()], Verdict::Admit, 0, 1),
            vec![Action::Replace { id: "a".into() }, Action::Boot { count: 1 }]
        );
        // max 1 with a live assigned member: no room to replace.
        assert!(plan(&pool(0, Some(1)), &[lost, st("b", Assigned)], Verdict::Admit, 0, 1).is_empty());
        // A lost assigned member belongs to its session's recovery, not the pool.
        let mut la = st("c", Assigned);
        la.lost = true;
        assert!(plan(&pool(0, None), &[la], Verdict::Admit, 0, 1).is_empty());
    }

    #[test]
    fn backoff_parks_idle_ios_then_sheds_one_per_pass_down_to_warm_min() {
        let p = pool(1, None);
        let m = [ios("a", 1, false), ios("b", 2, false), idle("c", 3), ios("d", 4, true)];
        // Pass 1: oldest idle ("a") shed; the other unparked iOS members are parked.
        assert_eq!(
            plan(&p, &m, Verdict::Backoff, 0, 10),
            vec![Action::Shutdown { id: "a".into(), reason: ShutdownReason::Backoff }, Action::Park { id: "b".into() },]
        );
        // Pass 2 and 3 shed "b" then "c"; "d" stays for warm_min.
        let m2 = [ios("b", 2, true), idle("c", 3), ios("d", 4, true)];
        assert_eq!(plan(&p, &m2, Verdict::Backoff, 0, 11), vec![Action::Shutdown { id: "b".into(), reason: ShutdownReason::Backoff }]);
        let m3 = [idle("c", 3), ios("d", 4, true)];
        assert_eq!(plan(&p, &m3, Verdict::Backoff, 0, 12), vec![Action::Shutdown { id: "c".into(), reason: ShutdownReason::Backoff }]);
        // At warm_min nothing more is shed.
        assert!(plan(&p, &[ios("d", 4, true)], Verdict::Backoff, 0, 13).is_empty());
    }

    #[test]
    fn backoff_does_not_park_when_the_pool_does_not_park_or_under_other_verdicts() {
        let mut p = pool(5, None);
        p.park = false;
        assert!(plan(&p, &[ios("a", 1, false)], Verdict::Backoff, 0, 10).is_empty());
        let p = pool(5, None);
        assert!(plan(&p, &[ios("a", 1, false)], Verdict::Hold, 0, 10).is_empty());
    }

    #[test]
    fn waiting_sessions_unpark_members_and_keep_them_from_backoff() {
        let p = pool(0, None);
        let m = [ios("a", 1, true), ios("b", 2, true), ios("c", 3, false)];
        // Two sessions wait under backoff: a and b are unparked and not shed; c is surplus.
        assert_eq!(
            plan(&p, &m, Verdict::Backoff, 2, 10),
            vec![
                Action::Shutdown { id: "c".into(), reason: ShutdownReason::Backoff },
                Action::Unpark { id: "a".into() },
                Action::Unpark { id: "b".into() },
            ]
        );
        assert_eq!(plan(&p, &m, Verdict::Hold, 1, 10), vec![Action::Unpark { id: "a".into() }]);
    }

    #[test]
    fn a_draining_pool_lets_every_free_member_go_and_boots_none() {
        let p = Pool { draining: true, ..pool(3, None) };
        let mut lost = idle("d", 0);
        lost.lost = true;
        let m = [idle("a", 0), st("b", Creating), st("c", Assigned), lost, st("q", Quarantined)];
        let drained = |id: &str| Action::Shutdown { id: id.into(), reason: ShutdownReason::Drain };
        let want = vec![drained("a"), drained("b"), Action::Retire { id: "d".into(), reason: RetireReason::Stale }];
        for verdict in [Verdict::Admit, Verdict::Hold, Verdict::Backoff] {
            assert_eq!(plan(&p, &m, verdict, 0, 1), want);
        }
        // The session gives its device back: the next pass lets it go, and the pool stays empty.
        assert_eq!(plan(&p, &[idle("c", 1)], Verdict::Admit, 0, 1), vec![drained("c")]);
        assert!(plan(&p, &[], Verdict::Admit, 0, 2).is_empty());
    }

    #[test]
    fn stale_idle_members_are_retired_and_unknown_ones_kept() {
        let p = pool(0, None);
        let mut stale = ios("a", 0, false);
        stale.liveness = Liveness::Stale;
        let mut unknown = ios("b", 0, false);
        unknown.liveness = Liveness::Unknown;
        assert_eq!(plan(&p, &[stale, unknown], Verdict::Admit, 0, 1), vec![Action::Retire { id: "a".into(), reason: RetireReason::Stale }]);
    }

    #[test]
    fn liveness_ports_the_idle_reaper_cases() {
        let sweep = |sim, phys, fresh: &[&str]| Sweep {
            simulator_ok: sim,
            physical_ok: phys,
            tvos_ok: false,
            visionos_ok: false,
            fresh_ids: fresh.iter().map(|s| s.to_string()).collect(),
        };
        // A stale idle simulator: its source completed and did not list it.
        assert_eq!(liveness("s", Source::Simulator, Some(&sweep(true, false, &[]))), Liveness::Stale);
        // A fresh sighting by any source keeps it, even through the other's failure.
        assert_eq!(liveness("p", Source::Physical, Some(&sweep(false, true, &["p"]))), Liveness::Assignable);
        assert_eq!(liveness("s", Source::Simulator, Some(&sweep(true, false, &["s"]))), Liveness::Assignable);
        // An idle phone whose source failed is kept even if a stale listing retained it.
        assert_eq!(liveness("p", Source::Physical, Some(&sweep(true, false, &[]))), Liveness::Unknown);
        // tvOS needs its own source to have completed.
        assert_eq!(liveness("t", Source::Tvos, Some(&sweep(true, true, &[]))), Liveness::Unknown);
        let tv = Sweep { tvos_ok: true, ..Sweep::default() };
        assert_eq!(liveness("t", Source::Tvos, Some(&tv)), Liveness::Stale);
        // No sweep, or a device the sweep does not describe.
        assert_eq!(liveness("s", Source::Simulator, None), Liveness::Unknown);
        assert_eq!(liveness("a", Source::Other, None), Liveness::Assignable);
    }

    #[test]
    fn positive_seconds_reads_strictly() {
        for (raw, want) in [
            ("120", 120),
            (" 1 ", 1),
            ("030", 30),
            ("not-a-number", 60),
            ("0", 60),
            ("-5", 60),
            ("1e10", 60),
            ("1.9", 60),
            ("30abc", 60),
            ("", 60),
            ("99999999999999999999999", 60),
        ] {
            assert_eq!(positive_seconds(raw, 60), want, "{raw:?}");
        }
    }

    #[test]
    fn a_simulated_clock_walks_a_pool_through_its_life() {
        // warm_min 1, ttl 100: boot, idle, reap is refused at warm_min, a second member is reaped.
        let mut p = pool(1, Some(2));
        p.idle_ttl_s = 100;
        let mut members: Vec<Member> = Vec::new();
        let mut now = 0;
        assert_eq!(plan(&p, &members, Verdict::Admit, 0, now), vec![Action::Boot { count: 1 }]);
        members.push(idle("a", now));
        now += 500;
        assert!(plan(&p, &members, Verdict::Admit, 0, now).is_empty());
        members.push(idle("b", now));
        now += 100;
        assert_eq!(plan(&p, &members, Verdict::Admit, 0, now), vec![Action::Shutdown { id: "a".into(), reason: ShutdownReason::Idle }]);
    }
}
