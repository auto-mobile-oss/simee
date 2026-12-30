//! `pool-plan`: the broker's pool plan loop, `sim_core::broker::pool::plan` (#3328), run the way
//! the pool runner runs it: take a snapshot of the members, plan, carry every action out on a fake
//! fleet, plan again. The fleet's devices boot instantly into `Warming` and `Settle` makes them
//! idle; sessions are assigned oldest-idle-first and finish; members crash, vanish from discovery
//! or are quarantined; the host verdict, the number of waiting sessions, `max` and `warm_min`
//! change between plans (so `max` can drop below what the pool already holds).
//!
//! Each plan's actions are checked against the module's rules, from the snapshot it was given:
//! - `boots-only-when-admitted` (rule 5): a `Boot` or `Replace` only under `admit` with no session
//!   waiting.
//! - `never-over-max` (rule 5): no `Boot` or `Replace` takes the devices held (quarantined ones
//!   included, lost and destroying ones not) past `max`, once the plan's own retirements and
//!   shutdowns are out. The held count may already be over `max`; the plan then boots nothing.
//! - `warm-up-exact` (rule 5): `Boot` fills exactly to `warm_min` counting quarantined members as
//!   not warm, or stops at `max`; a pool short of `warm_min` under `admit` with nobody waiting
//!   and room under `max` is not left short.
//! - `unpark-under-any-verdict` (rule 4): each waiting session gets an idle parked member
//!   unparked, oldest first, whatever the verdict.
//! - `only-idle-touched` (rules 1-3): retire, shutdown, park and unpark name only idle members
//!   (a quarantined, assigned or lost member is left alone), and `replace` only a lost member
//!   that no session holds.
//!
//! `consecutive` boot failures belong to the runner (`Book::boot_failed`) and aren't modeled.
//!
//! `--plant-bug` hands `plan` a snapshot without the quarantined members, as a runner that
//! forgot they still hold a device would.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::broker::pool::{Action, Liveness, Member, MemberState, Platform, Pool, ShutdownReason, Verdict, plan};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "quarantine-not-held";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum V {
    Admit,
    Hold,
    Backoff,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Verdict(V),
    Waiting(u32),
    Max(Option<u32>),
    WarmMin(u32),
    Tick {
        s: u64,
    },
    /// The `i`th member (mod the count) finishes booting.
    Settle {
        i: usize,
    },
    /// A session takes the oldest idle member.
    Assign,
    /// The `i`th member's session ends and it is idle again.
    Release {
        i: usize,
    },
    Quarantine {
        i: usize,
    },
    Crash {
        i: usize,
    },
    /// Discovery no longer lists the `i`th member.
    Vanish {
        i: usize,
    },
    Plan,
}

pub struct Bench {
    pool: Pool,
    members: Vec<Member>,
    verdict: Verdict,
    waiting: u32,
    now: u64,
    next: u32,
    planted: bool,
}

pub struct PoolHost;

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn holds_device(m: &Member) -> bool {
    !m.lost && m.state != MemberState::Destroying
}

fn warm(m: &Member) -> bool {
    !m.lost && matches!(m.state, MemberState::Creating | MemberState::Warming | MemberState::Idle | MemberState::Resetting)
}

fn idle(m: &Member) -> bool {
    m.state == MemberState::Idle && !m.lost
}

impl Bench {
    fn fresh(&mut self, state: MemberState, platform: Platform) {
        self.next += 1;
        let mut m = Member::new(format!("m{}", self.next), state, platform);
        m.idle_since_s = self.now;
        self.members.push(m);
    }

    fn pick(&mut self, i: usize) -> Option<&mut Member> {
        let n = self.members.len();
        (n > 0).then(|| &mut self.members[i % n])
    }

    fn plan_and_apply(&mut self) -> Result<Value, Failure> {
        let seen: Vec<Member> = if self.planted {
            self.members.iter().filter(|m| m.state != MemberState::Quarantined).cloned().collect()
        } else {
            self.members.clone()
        };
        let actions = plan(&self.pool, &seen, self.verdict, self.waiting, self.now);
        self.check(&actions)?;
        for a in &actions {
            match a {
                Action::Boot { count } => {
                    (0..*count).for_each(|i| self.fresh(MemberState::Warming, if i % 2 == 0 { Platform::Android } else { Platform::Ios }))
                }
                Action::Park { id } => self.members.iter_mut().filter(|m| &m.id == id).for_each(|m| m.parked = true),
                Action::Unpark { id } => self.members.iter_mut().filter(|m| &m.id == id).for_each(|m| m.parked = false),
                Action::Shutdown { id, .. } | Action::Retire { id, .. } => self.members.retain(|m| &m.id != id),
                Action::Replace { id } => {
                    self.members.retain(|m| &m.id != id);
                    self.fresh(MemberState::Warming, Platform::Android);
                }
            }
        }
        Ok(json!({ "actions": actions.len() }))
    }

    fn check(&self, actions: &[Action]) -> Result<(), Failure> {
        let ctx = || {
            format!(
                "verdict {:?}, waiting {}, max {:?}, warm_min {}, members {:?}",
                self.verdict, self.waiting, self.pool.max, self.pool.warm_min, self.members
            )
        };
        let find = |id: &str| self.members.iter().find(|m| m.id == id);
        let mut gone: Vec<&str> = Vec::new();
        let mut boots = 0usize;
        let mut unparks: Vec<&str> = Vec::new();
        for a in actions {
            match a {
                Action::Retire { id, .. } | Action::Shutdown { id, .. } | Action::Park { id } | Action::Unpark { id } => {
                    if !find(id).is_some_and(idle) {
                        return Err(breach("only-idle-touched", format!("{a:?} names a member that is not idle; {}", ctx())));
                    }
                    if matches!(a, Action::Retire { .. } | Action::Shutdown { .. }) {
                        gone.push(id);
                    }
                    if let Action::Unpark { id } = a {
                        unparks.push(id);
                    }
                }
                Action::Replace { id } => {
                    let ok = find(id).is_some_and(|m| {
                        m.lost && !matches!(m.state, MemberState::Assigned | MemberState::Quarantined | MemberState::Destroying)
                    });
                    if !ok {
                        return Err(breach("only-idle-touched", format!("{a:?} names a member that is not a free lost one; {}", ctx())));
                    }
                    boots += 1;
                }
                Action::Boot { count } => {
                    boots += *count as usize;
                }
            }
        }
        if boots > 0 && (self.verdict != Verdict::Admit || self.waiting > 0) {
            return Err(breach("boots-only-when-admitted", format!("{actions:?}; {}", ctx())));
        }
        let held = self.members.iter().filter(|m| holds_device(m) && !gone.contains(&m.id.as_str())).count();
        if let Some(max) = self.pool.max
            && boots > 0
            && held + boots > max as usize
        {
            return Err(breach("never-over-max", format!("{held} held plus {boots} booted is past max {max}: {actions:?}; {}", ctx())));
        }
        let warm_now = self.members.iter().filter(|m| warm(m) && !gone.contains(&m.id.as_str())).count() + boots;
        let room = self.pool.max.is_none_or(|m| held + boots < m as usize);
        let wants = self.verdict == Verdict::Admit && self.waiting == 0 && warm_now < self.pool.warm_min as usize;
        let booted = actions.iter().any(|a| matches!(a, Action::Boot { .. }));
        let target = self.pool.warm_min as usize;
        if (booted && (warm_now > target || (warm_now < target && room))) || (wants && room && !booted) {
            return Err(breach("warm-up-exact", format!("{warm_now} warm after the plan, warm_min {target}: {actions:?}; {}", ctx())));
        }
        let mut parked: Vec<&Member> = self.members.iter().filter(|m| idle(m) && m.parked && !gone.contains(&m.id.as_str())).collect();
        parked.sort_by(|a, b| a.idle_since_s.cmp(&b.idle_since_s).then_with(|| a.id.cmp(&b.id)));
        let want: Vec<&str> = parked.iter().take(self.waiting as usize).map(|m| m.id.as_str()).collect();
        if unparks != want {
            return Err(breach("unpark-under-any-verdict", format!("unparked {unparks:?}, the oldest parked are {want:?}; {}", ctx())));
        }
        if self.verdict != Verdict::Backoff
            && actions.iter().any(|a| matches!(a, Action::Shutdown { reason: ShutdownReason::Backoff, .. } | Action::Park { .. }))
        {
            return Err(breach("only-idle-touched", format!("a backoff action under {:?}: {actions:?}; {}", self.verdict, ctx())));
        }
        Ok(())
    }
}

impl Host for PoolHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let pool = Pool { warm_min: 2, max: Some(3), idle_ttl_s: 100, max_uses: 3, ..Pool::new("tear") };
        Ok(Bench {
            pool,
            members: Vec::new(),
            verdict: Verdict::Admit,
            waiting: 0,
            now: 0,
            next: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Verdict(v) => {
                b.verdict = match v {
                    V::Admit => Verdict::Admit,
                    V::Hold => Verdict::Hold,
                    V::Backoff => Verdict::Backoff,
                }
            }
            Act::Waiting(n) => b.waiting = n,
            Act::Max(m) => b.pool.max = m,
            Act::WarmMin(n) => b.pool.warm_min = n,
            Act::Tick { s } => b.now += s,
            Act::Settle { i } => {
                let now = b.now;
                if let Some(m) = b.pick(i).filter(|m| matches!(m.state, MemberState::Warming | MemberState::Creating)) {
                    m.state = MemberState::Idle;
                    m.idle_since_s = now;
                }
            }
            Act::Assign => {
                let oldest = b.members.iter_mut().filter(|m| idle(m)).min_by_key(|m| (m.idle_since_s, m.id.clone()));
                if let Some(m) = oldest {
                    m.state = MemberState::Assigned;
                    m.parked = false;
                    m.uses += 1;
                    b.waiting = b.waiting.saturating_sub(1);
                }
            }
            Act::Release { i } => {
                let now = b.now;
                if let Some(m) = b.pick(i).filter(|m| m.state == MemberState::Assigned && !m.lost) {
                    m.state = MemberState::Idle;
                    m.idle_since_s = now;
                }
            }
            Act::Quarantine { i } => {
                if let Some(m) = b.pick(i).filter(|m| m.state != MemberState::Destroying) {
                    m.state = MemberState::Quarantined;
                    m.parked = false;
                }
            }
            Act::Crash { i } => {
                if let Some(m) = b.pick(i) {
                    m.lost = true;
                }
            }
            Act::Vanish { i } => {
                if let Some(m) = b.pick(i) {
                    m.liveness = Liveness::Stale;
                }
            }
            Act::Plan => return b.plan_and_apply(),
        }
        Ok(json!({ "ok": true }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "now": b.now, "members": b.members.len(), "held": b.members.iter().filter(|m| holds_device(m)).count() }))
    }
}

pub struct PoolPlanTest;

impl Test for PoolPlanTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "pool-plan".into(),
            description: Some("sim_core::broker::pool::plan: the plan loop against a fake fleet".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["pool-plan".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pool-plan", PoolHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for v in [V::Admit, V::Hold, V::Backoff] {
            c.push(Choice::exact(Act::Verdict(v)));
        }
        for n in 0..3 {
            c.push(Choice::exact(Act::Waiting(n)));
        }
        for m in [None, Some(1), Some(2), Some(3)] {
            c.push(Choice::exact(Act::Max(m)));
        }
        for n in 0..4 {
            c.push(Choice::exact(Act::WarmMin(n)));
        }
        for s in [10, 100, 1_000] {
            c.push(Choice::exact(Act::Tick { s }));
        }
        for i in 0..4 {
            c.push(Choice::exact(Act::Settle { i }).weight(2));
            c.push(Choice::exact(Act::Release { i }));
            c.push(Choice::exact(Act::Quarantine { i }));
            c.push(Choice::exact(Act::Crash { i }));
            c.push(Choice::exact(Act::Vanish { i }));
        }
        c.push(Choice::exact(Act::Assign).weight(2));
        c.push(Choice::exact(Act::Plan).weight(12));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("pool-plan", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
