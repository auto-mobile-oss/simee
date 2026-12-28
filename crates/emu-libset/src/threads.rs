//! What a thread of Android code has to do before it is gone (`bionic/libc/bionic/pthread_exit.cpp`): the destructors
//! of C++ `thread_local`s, then `pthread_cleanup_push`'s handlers, then those of `pthread_key_create`, and only then
//! the thread block that the thread pointer points at.
//!
//! On another system the block is the loader's own, and freeing it from a key destructor of that system is too early:
//! an Android destructor that runs after it finds a new, empty block. So a loader keeps Android's keys here, has one
//! key of the system's for all of them, and lets that one's destructor follow [`Thread::end`].

use crate::Bug;

/// `PTHREAD_KEYS_MAX` in `bionic/libc/include/limits.h`. Bionic has a few more for itself.
const KEYS: usize = 128;
/// `PTHREAD_DESTRUCTOR_ITERATIONS`, `_POSIX_THREAD_DESTRUCTOR_ITERATIONS` there.
const ROUNDS: u32 = 4;

/// The address of a function that takes one pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Destructor(pub u64);

/// What `pthread_key_create` gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub u32);

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    /// Odd while the key exists. A value counts only for the key it was set under, not for a later one in its slot.
    seq: u64,
    destructor: Option<Destructor>,
}

/// The keys of the process (`bionic/libc/bionic/pthread_key.cpp`).
#[derive(Debug)]
pub struct Keys {
    slots: Vec<Slot>,
}

impl Default for Keys {
    fn default() -> Self {
        Keys { slots: vec![Slot::default(); KEYS] }
    }
}

impl Keys {
    /// The first free slot, or `None` (`EAGAIN`) when there is none.
    pub fn create(&mut self, destructor: Option<Destructor>) -> Option<Key> {
        let at = self.slots.iter().position(|s| s.seq & 1 == 0)?;
        let seq = self.slots[at].seq + 1;
        self.slots[at] = Slot { seq, destructor };
        u32::try_from(at).ok().map(Key)
    }

    /// Whether there was such a key. Destructors aren't called for the values it had.
    pub fn delete(&mut self, key: Key) -> bool {
        match self.slots.get_mut(key.0 as usize).filter(|s| s.seq & 1 == 1) {
            Some(s) => {
                s.seq += 1;
                true
            }
            None => false,
        }
    }

    fn seq(&self, key: Key) -> Option<u64> {
        self.slots.get(key.0 as usize).map(|s| s.seq).filter(|s| s & 1 == 1)
    }
}

/// The thread block that Android's thread pointer points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// The thread has one, and what is in it stays.
    There,
    /// Make one, and have [`Thread::end`] followed when the thread ends.
    Make,
}

/// The next thing for a thread that ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadEnd {
    /// Call it with this argument, and then ask again. The block is still there, and it may set keys.
    Call(Destructor, u64),
    /// Free the block, and then ask again.
    FreeBlock,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Locals,
    Cleanups,
    /// The round, the next slot, and whether the round called anything.
    Keys(u32, usize, bool),
    Block,
    Gone,
}

/// What one thread has set. Only it asks, so it needs no lock but [`Keys`]'.
#[derive(Debug)]
pub struct Thread {
    block: bool,
    stage: Stage,
    /// Each slot's `seq` when it was set, and the value.
    values: Vec<(u64, u64)>,
    locals: Vec<(Destructor, u64)>,
    cleanups: Vec<(Destructor, u64)>,
    bug: Option<Bug>,
}

impl Default for Thread {
    fn default() -> Self {
        Thread { block: false, stage: Stage::Locals, values: vec![(0, 0); KEYS], locals: Vec::new(), cleanups: Vec::new(), bug: None }
    }
}

impl Thread {
    /// The same with a mistake in it.
    #[cfg(any(test, feature = "tear"))]
    pub fn with(bug: Option<Bug>) -> Self {
        Thread { bug, ..Self::default() }
    }

    /// Before Android code runs in this thread. A destructor of the system's own can call some after the block was
    /// freed; then the thread has a new block, and ends once more.
    pub fn touch(&mut self) -> Block {
        if self.block {
            return Block::There;
        }
        self.block = true;
        if self.stage == Stage::Gone {
            self.stage = Stage::Locals;
        }
        Block::Make
    }

    /// `pthread_setspecific`. `false` (`EINVAL`) when there is no such key.
    pub fn set(&mut self, keys: &Keys, key: Key, value: u64) -> bool {
        let Some(seq) = keys.seq(key) else { return false };
        self.values[key.0 as usize] = (seq, value);
        true
    }

    /// `pthread_getspecific`: 0 for a key that is gone, and for one that took its place.
    pub fn get(&self, keys: &Keys, key: Key) -> u64 {
        match (keys.seq(key), self.values.get(key.0 as usize)) {
            (Some(seq), Some(v)) if v.0 == seq => v.1,
            _ => 0,
        }
    }

    /// `__cxa_thread_atexit_impl`. One that a cleanup handler or a key's destructor registers is never called, as on Android: their turn
    /// is over.
    pub fn at_exit(&mut self, destructor: Destructor, argument: u64) {
        self.locals.push((destructor, argument));
    }

    /// `pthread_cleanup_push`.
    pub fn cleanup_push(&mut self, handler: Destructor, argument: u64) {
        self.cleanups.push((handler, argument));
    }

    /// `pthread_cleanup_pop`: the handler, for the caller to call or not.
    pub fn cleanup_pop(&mut self) -> Option<(Destructor, u64)> {
        self.cleanups.pop()
    }

    /// What to do next. The caller holds no lock while it does it.
    pub fn end(&mut self, keys: &Keys) -> ThreadEnd {
        loop {
            match self.stage {
                Stage::Locals => match self.locals.pop() {
                    Some((f, a)) => return ThreadEnd::Call(f, a),
                    None => self.stage = Stage::Cleanups,
                },
                Stage::Cleanups => match self.cleanups.pop() {
                    Some((f, a)) => return ThreadEnd::Call(f, a),
                    None => {
                        self.stage = Stage::Keys(0, 0, false);
                        if self.bug == Some(Bug::BlockIsAKey) && std::mem::take(&mut self.block) {
                            return ThreadEnd::FreeBlock;
                        }
                    }
                },
                Stage::Keys(round, KEYS, called) => {
                    let more = called && round + 1 < ROUNDS && self.bug != Some(Bug::OneRound);
                    self.stage = if more { Stage::Keys(round + 1, 0, false) } else { Stage::Block };
                }
                Stage::Keys(round, at, called) => {
                    self.stage = Stage::Keys(round, at + 1, called);
                    let (slot, (seq, value)) = (keys.slots[at], self.values[at]);
                    // A value without a destructor stays: "just in case another destructor function is responsible
                    // for manually releasing" it.
                    if let Some(f) = slot.destructor.filter(|_| slot.seq & 1 == 1 && slot.seq == seq && value != 0) {
                        if self.bug != Some(Bug::ValueStays) {
                            self.values[at].1 = 0;
                        }
                        self.stage = Stage::Keys(round, at + 1, true);
                        return ThreadEnd::Call(f, value);
                    }
                }
                Stage::Block => {
                    self.stage = Stage::Gone;
                    self.values.fill((0, 0));
                    self.locals.clear();
                    self.cleanups.clear();
                    if std::mem::take(&mut self.block) {
                        return ThreadEnd::FreeBlock;
                    }
                }
                Stage::Gone => return ThreadEnd::Gone,
            }
        }
    }
}
