//! BPF maps and programs kept in memory: what Android's loader, `netd` and the system server see of
//! the kernel's `bpf()`. Programs are accepted and never run: `traffic` does what two of them would.

use std::collections::BTreeMap;
use std::ops::Bound;

use crate::errno::{Errno, Result};

const ARRAY: u32 = 2;
const PERCPU_HASH: u32 = 5;
const PERCPU_ARRAY: u32 = 6;
const LRU_PERCPU_HASH: u32 = 10;
const RINGBUF: u32 = 27;

pub const ANY: u64 = 0;
pub const NOEXIST: u64 = 1;
pub const EXIST: u64 = 2;

/// The most objects and bytes of map contents a container may make the supervisor hold. Android 15
/// makes about 200 objects and a few hundred kilobytes.
const MAX_OBJECTS: usize = 4096;
const MAX_BYTES: usize = 64 << 20;
const MAX_KEY: u32 = 512;
const MAX_VALUE: u32 = 1 << 20;

type Entries = BTreeMap<Vec<u8>, Vec<u8>>;

/// What a map was made with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MapSpec {
    pub kind: u32,
    pub key: u32,
    pub value: u32,
    pub max: u32,
    pub flags: u32,
}

#[derive(Debug)]
pub enum Object {
    Map {
        spec: MapSpec,
        name: [u8; 16],
        entries: Entries,
    },
    Program {
        kind: u32,
        name: [u8; 16],
    },
    /// Type information, which only has to load.
    Types,
}

impl Object {
    pub fn map(spec: MapSpec, name: [u8; 16]) -> Object {
        Object::Map { spec, name, entries: BTreeMap::new() }
    }
}

#[derive(Debug)]
pub struct Table {
    objects: Vec<Object>,
    /// The program at each attach type.
    attached: BTreeMap<u32, u32>,
    bytes: usize,
    cpus: usize,
}

impl MapSpec {
    fn is_array(&self) -> bool {
        matches!(self.kind, ARRAY | PERCPU_ARRAY)
    }

    /// How large the file behind the map's descriptor is: a ring buffer's readers map its two pages
    /// (of up to 64 KB) and its data twice over.
    pub fn file_len(&self) -> u64 {
        if self.kind == RINGBUF { 2 * 65536 + 2 * u64::from(self.max) } else { 0 }
    }
}

impl Table {
    /// `cpus`: how many the host has configured, which is how many values a per-CPU entry holds.
    pub fn new(cpus: usize) -> Table {
        Table { objects: Vec::new(), attached: BTreeMap::new(), bytes: 0, cpus: cpus.max(1) }
    }

    /// Adds an object and returns its id, from 1.
    pub fn add(&mut self, object: Object) -> Result<u32> {
        if self.objects.len() >= MAX_OBJECTS {
            return Err(Errno::NOMEM);
        }
        if let Object::Map { spec, .. } = &object {
            let keyless = spec.kind == RINGBUF;
            if spec.max == 0
                || spec.key > MAX_KEY
                || spec.value > MAX_VALUE
                || (!keyless && spec.key == 0)
                || (spec.is_array() && spec.key != 4)
            {
                return Err(Errno::INVAL);
            }
            if keyless && spec.max as usize > MAX_BYTES {
                return Err(Errno::NOMEM);
            }
        }
        self.objects.push(object);
        Ok(self.objects.len() as u32)
    }

    pub fn get(&self, id: u32) -> Result<&Object> {
        (id as usize).checked_sub(1).and_then(|i| self.objects.get(i)).ok_or(Errno::BADF)
    }

    /// The first map made with this name and these sizes. The kernel keeps 15 bytes of a name.
    pub fn named(&self, name: &str, key: u32, value: u32) -> Option<u32> {
        let want = name.as_bytes();
        let want = &want[..want.len().min(15)];
        let at = self.objects.iter().position(|o| {
            matches!(o, Object::Map { spec, name, .. }
                if spec.key == key && spec.value == value && name.split(|b| *b == 0).next() == Some(want))
        })?;
        Some(at as u32 + 1)
    }

    /// Every entry of a map that was written.
    pub fn entries(&self, id: u32) -> impl Iterator<Item = (&[u8], &[u8])> {
        let entries = match self.get(id) {
            Ok(Object::Map { entries, .. }) => Some(entries),
            _ => None,
        };
        entries.into_iter().flatten().map(|(k, v)| (&k[..], &v[..]))
    }

    /// How long the map's keys are, and its values as a caller passes them.
    pub fn lengths(&self, id: u32) -> Result<(usize, usize)> {
        match self.get(id)? {
            Object::Map { spec, .. } => {
                let per_cpu = matches!(spec.kind, PERCPU_HASH | PERCPU_ARRAY | LRU_PERCPU_HASH);
                let value = spec.value as usize;
                Ok((spec.key as usize, if per_cpu { value.next_multiple_of(8) * self.cpus } else { value }))
            }
            _ => Err(Errno::BADF),
        }
    }

    fn map(&mut self, id: u32) -> Result<(MapSpec, &mut Entries)> {
        match (id as usize).checked_sub(1).and_then(|i| self.objects.get_mut(i)) {
            Some(Object::Map { spec, entries, .. }) => Ok((*spec, entries)),
            _ => Err(Errno::BADF),
        }
    }

    pub fn lookup(&mut self, id: u32, key: &[u8]) -> Result<Vec<u8>> {
        let (_, len) = self.lengths(id)?;
        let (spec, entries) = self.map(id)?;
        match entries.get(key) {
            Some(v) => Ok(v.clone()),
            None if spec.is_array() && index(key) < spec.max => Ok(vec![0; len]),
            None => Err(Errno::NOENT),
        }
    }

    pub fn update(&mut self, id: u32, key: &[u8], value: &[u8], flags: u64) -> Result<()> {
        let full = self.bytes + key.len() + value.len() > MAX_BYTES;
        let (spec, entries) = self.map(id)?;
        let there = entries.contains_key(key);
        let exists = there || spec.is_array();
        if spec.is_array() && index(key) >= spec.max {
            return Err(Errno::TOO_BIG);
        }
        match flags {
            NOEXIST if exists => return Err(Errno::EXIST),
            EXIST if !exists => return Err(Errno::NOENT),
            ANY | NOEXIST | EXIST => {}
            _ => return Err(Errno::INVAL),
        }
        if !there {
            if full {
                return Err(Errno::NOMEM);
            }
            if entries.len() >= spec.max as usize {
                return Err(Errno::TOO_BIG);
            }
        }
        entries.insert(key.to_vec(), value.to_vec());
        if !there {
            self.bytes += key.len() + value.len();
        }
        Ok(())
    }

    pub fn delete(&mut self, id: u32, key: &[u8]) -> Result<()> {
        let (spec, entries) = self.map(id)?;
        if spec.is_array() {
            return Err(Errno::INVAL);
        }
        let value = entries.remove(key).ok_or(Errno::NOENT)?;
        self.bytes -= key.len() + value.len();
        Ok(())
    }

    /// The key after `key`; the first one without a key, or after one that isn't there.
    pub fn next_key(&mut self, id: u32, key: Option<&[u8]>) -> Result<Vec<u8>> {
        let (spec, entries) = self.map(id)?;
        if spec.is_array() {
            let next = key.map(index).filter(|i| *i < spec.max).map_or(0, |i| i + 1);
            return if next < spec.max { Ok(next.to_ne_bytes().to_vec()) } else { Err(Errno::NOENT) };
        }
        let after = match key.filter(|k| entries.contains_key(*k)) {
            Some(k) => entries.range::<[u8], _>((Bound::Excluded(k), Bound::Unbounded)).next(),
            None => entries.iter().next(),
        };
        after.map(|(k, _)| k.clone()).ok_or(Errno::NOENT)
    }

    pub fn attach(&mut self, at: u32, program: u32) -> Result<()> {
        match self.get(program)? {
            Object::Program { .. } => self.attached.insert(at, program),
            _ => return Err(Errno::BADF),
        };
        Ok(())
    }

    pub fn detach(&mut self, at: u32) {
        self.attached.remove(&at);
    }

    pub fn attached(&self, at: u32) -> Option<u32> {
        self.attached.get(&at).copied()
    }
}

fn index(key: &[u8]) -> u32 {
    key.first_chunk().map_or(u32::MAX, |k| u32::from_ne_bytes(*k))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: u32 = 1;

    fn map(t: &mut Table, kind: u32, key: u32, value: u32, max: u32) -> u32 {
        t.add(Object::map(MapSpec { kind, key, value, max, flags: 0 }, [0; 16])).expect("a map")
    }

    #[test]
    fn a_hash_map_keeps_what_it_is_given_up_to_its_size() {
        let mut t = Table::new(4);
        let m = map(&mut t, HASH, 2, 1, 2);
        assert_eq!(t.lookup(m, b"aa"), Err(Errno::NOENT));
        assert_eq!(t.update(m, b"aa", b"1", EXIST), Err(Errno::NOENT));
        t.update(m, b"aa", b"1", ANY).expect("new");
        assert_eq!(t.update(m, b"aa", b"2", NOEXIST), Err(Errno::EXIST));
        t.update(m, b"aa", b"3", EXIST).expect("changed");
        t.update(m, b"bb", b"4", NOEXIST).expect("second");
        assert_eq!(t.update(m, b"cc", b"5", ANY), Err(Errno::TOO_BIG));
        assert_eq!(t.lookup(m, b"aa"), Ok(b"3".to_vec()));
        t.delete(m, b"aa").expect("deleted");
        assert_eq!(t.delete(m, b"aa"), Err(Errno::NOENT));
        assert_eq!(t.bytes, 3);
    }

    #[test]
    fn walking_a_map_sees_every_key_once_even_when_each_is_deleted_on_the_way() {
        let mut t = Table::new(1);
        let m = map(&mut t, HASH, 1, 1, 9);
        for k in [b"c", b"a", b"b"] {
            t.update(m, k, b"x", ANY).expect("added");
        }
        let (mut at, mut seen) = (None::<Vec<u8>>, Vec::<u8>::new());
        while let Ok(k) = t.next_key(m, at.as_deref()) {
            seen.extend(&k);
            at = Some(k);
        }
        assert_eq!(seen, b"abc");
        // Android clears a map by asking for the first key and deleting it.
        while let Ok(k) = t.next_key(m, None) {
            t.delete(m, &k).expect("deleted");
        }
        assert_eq!(t.next_key(m, Some(b"a")), Err(Errno::NOENT));
        assert_eq!(t.bytes, 0);
    }

    #[test]
    fn an_array_has_all_its_entries_from_the_start_and_no_others() {
        let mut t = Table::new(3);
        let m = map(&mut t, PERCPU_ARRAY, 4, 5, 2);
        assert_eq!(t.lengths(m), Ok((4, 24)), "a value of 8 bytes for each CPU");
        let key = |n: u32| n.to_ne_bytes();
        assert_eq!(t.lookup(m, &key(1)), Ok(vec![0; 24]));
        assert_eq!(t.lookup(m, &key(2)), Err(Errno::NOENT));
        assert_eq!(t.update(m, &key(2), &[1; 24], ANY), Err(Errno::TOO_BIG));
        assert_eq!(t.update(m, &key(0), &[1; 24], NOEXIST), Err(Errno::EXIST));
        t.update(m, &key(0), &[1; 24], EXIST).expect("written");
        assert_eq!(t.lookup(m, &key(0)), Ok(vec![1; 24]));
        assert_eq!(t.delete(m, &key(0)), Err(Errno::INVAL));
        assert_eq!(t.next_key(m, None), Ok(key(0).to_vec()));
        assert_eq!(t.next_key(m, Some(&key(0))), Ok(key(1).to_vec()));
        assert_eq!(t.next_key(m, Some(&key(1))), Err(Errno::NOENT));
    }

    #[test]
    fn a_container_cant_make_it_hold_more_than_its_share() {
        let mut t = Table::new(1);
        let big = map(&mut t, HASH, 4, MAX_VALUE, u32::MAX);
        let value = vec![0; MAX_VALUE as usize];
        let stored = (0..1000u32).take_while(|n| t.update(big, &n.to_ne_bytes(), &value, ANY).is_ok()).count();
        assert_eq!(stored, MAX_BYTES / MAX_VALUE as usize - 1);
        assert_eq!(t.update(big, b"last", &value, ANY), Err(Errno::NOMEM));
        for bad in [(HASH, 0, 1, 1), (HASH, 4, 4, 0), (ARRAY, 8, 4, 1), (HASH, MAX_KEY + 1, 1, 1), (HASH, 4, MAX_VALUE + 1, 1)] {
            let (kind, key, value, max) = bad;
            let o = Object::map(MapSpec { kind, key, value, max, flags: 0 }, [0; 16]);
            assert_eq!(t.add(o), Err(Errno::INVAL), "{bad:?}");
        }
        while t.add(Object::Types).is_ok() {}
        assert_eq!(t.objects.len(), MAX_OBJECTS);
    }

    #[test]
    fn programs_attach_and_maps_dont() {
        let mut t = Table::new(1);
        let m = map(&mut t, HASH, 1, 1, 1);
        let p = t.add(Object::Program { kind: 8, name: [0; 16] }).expect("a program");
        assert_eq!(t.attach(0, m), Err(Errno::BADF));
        t.attach(0, p).expect("attached");
        assert_eq!((t.attached(0), t.attached(1)), (Some(p), None));
        t.detach(0);
        assert_eq!(t.attached(0), None);
        assert_eq!(t.lookup(p, b"k"), Err(Errno::BADF));
        assert!(t.get(0).is_err() && t.get(3).is_err());
    }
}
