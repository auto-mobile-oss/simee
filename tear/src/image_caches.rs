//! `image-caches`: the two in-memory image caches, `sim_core::thumbnail::Cache` (a byte-budgeted
//! LRU) and `sim_core::shot::ShotCache` (the last encoded screenshot of each key, kept only while
//! the surface still shows what it was encoded from).
//!
//! The thumbnail cache is checked against a reference LRU kept in the host: every `Put` must evict
//! exactly the keys the reference does, in order. Its `get` and `get_mut` don't count as use (only
//! `put` and `touch` do), and `Get` pins that. A `put` never evicts the entry just put, so the
//! budget holds unless one entry alone is bigger than it.
//!
//! The shot cache runs over a fake `Source` the actions drive: `Draw` (the pixels change and the
//! seed moves), `Tick` (the seed moves, the pixels don't: iOS 26.5 on a still screen), `Swap` (the
//! device switches surface between `stamp()` and the next read), `Turn` (a rotation: `turns` goes
//! up) and `Shot { key }` (`ShotCache::get`, encoding a miss as the pixels followed by the turns
//! and the key). The answer's bytes must be what the pixels the cache last looked at encode to, so
//! a shot of an older picture, turn or surface is caught whatever the seed said.
//!
//! `--plant-bug` (`touch-ignored`): the host's `Touch` doesn't call `Cache::touch`, as a `touch`
//! that never moved the entry to the front: the reference's LRU order and the cache's part.
//!
//! Invariants: `budget`: `used()` is within the budget, or one entry alone is over it;
//! `accounting`: `used()` is the sum of the kept entries' bytes and the kept keys are the
//! reference's; `lru`: a `put` evicts the least recently put or touched entries first, and no
//! others; `fresh-only`: a shot is never of a picture, turn or surface other than the one read;
//! `cached-means-unchanged`: an answer marked `cached` encodes the same pixels as a fresh one.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::frame::Frame;
use sim_core::shot::{Shot, ShotCache, Source, Stamp, hash_rows};
use sim_core::thumbnail::Cache;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "touch-ignored";
const BUDGET: usize = 100;
const KEYS: u8 = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Put { key: u8, bytes: usize },
    Touch { key: u8 },
    Remove { key: u8 },
    Get { key: u8 },
    Draw { shade: u8 },
    Tick,
    Swap { shade: u8 },
    Turn,
    Shot { key: u8 },
}

/// A display whose surface the actions change.
struct Fake {
    stamp: Stamp,
    shade: u8,
    /// A surface the device switches to before the next read: its ID and shade.
    swap: Option<(u32, u8)>,
    /// The shade of the last surface the cache looked at in this lookup.
    seen: u8,
}

fn frame(shade: u8) -> Frame {
    Frame { width: 2, height: 1, rgba: vec![shade, 2, 3, 255, 4, shade, 6, 255] }
}

fn hash_of(shade: u8) -> u64 {
    let f = frame(shade);
    hash_rows(&f.rgba, 8, 1, 8).expect("fits")
}

impl Fake {
    fn read(&mut self) -> Stamp {
        if let Some((surface, shade)) = self.swap.take() {
            self.stamp.surface = surface;
            self.shade = shade;
        }
        self.seen = self.shade;
        self.stamp
    }
}

impl Source for Fake {
    fn stamp(&mut self) -> Result<Stamp, String> {
        self.seen = self.shade;
        Ok(self.stamp)
    }

    fn hash(&mut self) -> Result<(Stamp, u64), String> {
        let stamp = self.read();
        Ok((stamp, hash_of(self.shade)))
    }

    fn capture(&mut self) -> Result<(Frame, Stamp, u64), String> {
        let stamp = self.read();
        Ok((frame(self.shade), stamp, hash_of(self.shade)))
    }
}

/// What a key's shot is encoded to: the pixels, the turns and the key.
fn encode(shade: u8, turns: u64, key: u8) -> Vec<u8> {
    let mut v = frame(shade).rgba;
    v.extend([turns as u8, key]);
    v
}

pub struct Bench {
    cache: Cache<u8>,
    /// The reference LRU: key, bytes, last use.
    model: Vec<(u8, usize, u64)>,
    tick: u64,
    shots: ShotCache<u8>,
    fake: Fake,
    turns: u64,
    planted: bool,
}

fn name(key: u8) -> String {
    format!("k{key}")
}

fn breach(inv: &str, msg: String) -> Failure {
    Failure::assert(inv, msg)
}

impl Bench {
    /// The reference's `put`: the keys it evicts, in order.
    fn model_put(&mut self, key: u8, bytes: usize) -> Vec<String> {
        self.tick += 1;
        match self.model.iter_mut().find(|e| e.0 == key) {
            Some(e) => (e.1, e.2) = (bytes, self.tick),
            None => self.model.push((key, bytes, self.tick)),
        }
        let mut evicted = Vec::new();
        while self.model.iter().map(|e| e.1).sum::<usize>() > BUDGET {
            let Some(i) = self.model.iter().enumerate().filter(|(_, e)| e.0 != key).min_by_key(|(_, e)| e.2).map(|(i, _)| i) else {
                break;
            };
            evicted.push(name(self.model.remove(i).0));
        }
        evicted
    }

    fn check_cache(&self) -> Result<(), Failure> {
        let sum: usize = self.model.iter().map(|e| e.1).sum();
        if self.cache.used() != sum || self.cache.len() != self.model.len() {
            return Err(breach(
                "accounting",
                format!("cache holds {} entries, {} bytes; the reference {}, {sum}", self.cache.len(), self.cache.used(), self.model.len()),
            ));
        }
        if let Some(e) = self.model.iter().find(|e| self.cache.get(&name(e.0)).is_none()) {
            return Err(breach("accounting", format!("{} is kept in the reference, not in the cache", name(e.0))));
        }
        if self.cache.used() > BUDGET && self.cache.len() > 1 {
            return Err(breach("budget", format!("{} bytes used of {BUDGET} with {} entries", self.cache.used(), self.cache.len())));
        }
        Ok(())
    }
}

pub struct CachesHost;

impl Host for CachesHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            cache: Cache::new(BUDGET),
            model: Vec::new(),
            tick: 0,
            shots: ShotCache::default(),
            fake: Fake { stamp: Stamp { surface: 7, seed: 1, width: 2, height: 1 }, shade: 0, swap: None, seen: 0 },
            turns: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Put { key, bytes } => {
                let got = b.cache.put(&name(key), key, bytes);
                let want = b.model_put(key, bytes);
                if got != want {
                    return Err(breach(
                        "lru",
                        format!("put {} ({bytes} B) evicted {got:?}; the least recently used first is {want:?}", name(key)),
                    ));
                }
                b.check_cache()?;
                Ok(json!({ "evicted": got }))
            }
            Act::Touch { key } => {
                if !b.planted {
                    b.cache.touch(&name(key));
                }
                b.tick += 1;
                if let Some(e) = b.model.iter_mut().find(|e| e.0 == key) {
                    e.2 = b.tick;
                }
                b.check_cache()?;
                Ok(json!({}))
            }
            Act::Remove { key } => {
                let got = b.cache.remove(&name(key));
                let want = b.model.iter().position(|e| e.0 == key).map(|i| b.model.remove(i).0);
                if got != want {
                    return Err(breach("accounting", format!("remove {} returned {got:?}, the reference {want:?}", name(key))));
                }
                b.check_cache()?;
                Ok(json!({}))
            }
            Act::Get { key } => {
                // Reading is not use: the reference's order stays as it is.
                let got = b.cache.get(&name(key)).copied();
                let want = b.model.iter().find(|e| e.0 == key).map(|e| e.0);
                if got != want {
                    return Err(breach("accounting", format!("get {} returned {got:?}, the reference {want:?}", name(key))));
                }
                Ok(json!({}))
            }
            Act::Draw { shade } => {
                b.fake.shade = shade;
                b.fake.stamp.seed += 1;
                Ok(json!({}))
            }
            Act::Tick => {
                b.fake.stamp.seed += 1;
                Ok(json!({}))
            }
            Act::Swap { shade } => {
                b.fake.swap = Some((b.fake.stamp.surface + 1, shade));
                b.fake.stamp.seed += 1;
                Ok(json!({}))
            }
            Act::Turn => {
                b.turns += 1;
                Ok(json!({}))
            }
            Act::Shot { key } => {
                let turns = b.turns;
                let shot: Shot =
                    b.shots.get(key, turns, &mut b.fake, |f| Ok(encode(f.rgba[0], turns, key))).map_err(|e| Failure::assert("shot", e))?;
                // The pixels the cache last read: a hit on the stamp alone read none, and answers
                // for the surface as the stamp saw it.
                let want = encode(b.fake.seen, turns, key);
                if *shot.bytes != want {
                    return Err(breach(
                        "fresh-only",
                        format!(
                            "a shot of key {key} at turn {turns} is {:?}, the pixels it read encode to {want:?} (cached: {})",
                            shot.bytes, shot.cached
                        ),
                    ));
                }
                if b.shots.len() > usize::from(KEYS) {
                    return Err(breach("accounting", format!("{} shots kept for {KEYS} keys", b.shots.len())));
                }
                Ok(json!({ "cached": shot.cached }))
            }
        }
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "used": b.cache.used(), "len": b.cache.len(), "shots": b.shots.len() }))
    }
}

pub struct ImageCachesTest;

impl Test for ImageCachesTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "image-caches".into(),
            description: Some("sim_core::thumbnail::Cache's budget and LRU, and sim_core::shot::ShotCache's staleness".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["caches".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("caches", CachesHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for key in 0..KEYS {
            for bytes in [10, 30, 45, 120] {
                c.push(Choice::exact(Act::Put { key, bytes }));
            }
            c.push(Choice::exact(Act::Touch { key }).weight(3));
            c.push(Choice::exact(Act::Remove { key }));
            c.push(Choice::exact(Act::Get { key }));
        }
        for shade in [0, 1, 2] {
            c.push(Choice::exact(Act::Draw { shade }));
            c.push(Choice::exact(Act::Swap { shade }));
        }
        c.push(Choice::exact(Act::Tick));
        c.push(Choice::exact(Act::Turn));
        for key in 0..2 {
            c.push(Choice::exact(Act::Shot { key }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("caches", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
