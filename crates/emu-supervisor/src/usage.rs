//! Data usage: what each app sent and received, added to the maps Android reads it from
//! (`bpf_traffic_account` in AOSP's `bpf/progs/netd.c`).

use std::collections::BTreeMap;

use crate::rules::word;
use crate::table::{ANY, Table};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Way {
    In,
    Out,
}

/// The kernel's count for one app on one interface since the counting began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub way: Way,
    pub uid: u32,
    pub interface: u32,
    pub packets: u64,
    pub bytes: u64,
}

/// What was already added to Android's maps.
#[derive(Debug, Default)]
pub struct Usage {
    added: BTreeMap<(Way, u32, u32), (u64, u64)>,
}

/// The configuration entry that says which of the two usage maps is in use.
const SELECTED: u32 = 1;

/// The ids of Android's maps, once its loader has made them.
struct Maps {
    config: u32,
    stats: [u32; 2],
    apps: u32,
    interfaces: u32,
    foreground: u32,
}

impl Maps {
    fn of(t: &Table) -> Option<Maps> {
        Some(Maps {
            config: t.named("configuration_map", 4, 4)?,
            stats: [t.named("stats_map_A", 16, 32)?, t.named("stats_map_B", 16, 32)?],
            apps: t.named("app_uid_stats_map", 4, 32)?,
            interfaces: t.named("iface_stats_map", 4, 32)?,
            foreground: t.named("uid_counterset_map", 4, 1)?,
        })
    }
}

/// Whether `map` holds usage, so that it has to be brought up to date before it is read.
pub fn is_usage(table: &Table, map: u32) -> bool {
    Maps::of(table).is_some_and(|m| m.stats.contains(&map) || m.apps == map || m.interfaces == map)
}

/// Whether writing `key` of `map` switches to the other usage map: what was counted so far belongs to the one in use.
pub fn switches(table: &Table, map: u32, key: &[u8]) -> bool {
    Maps::of(table).is_some_and(|m| m.config == map && word(key, 0) == SELECTED)
}

impl Usage {
    /// Adds what is new in `counts`.
    pub fn add(&mut self, table: &mut Table, counts: &[Count]) {
        let Some(maps) = Maps::of(table) else { return };
        let selected = table.lookup(maps.config, &SELECTED.to_ne_bytes()).map_or(0, |v| word(&v, 0));
        let stats = maps.stats[usize::from(selected != 0)];
        for c in counts {
            let before = self.added.insert((c.way, c.uid, c.interface), (c.packets, c.bytes)).unwrap_or_default();
            let new = (c.packets.saturating_sub(before.0), c.bytes.saturating_sub(before.1));
            if new == (0, 0) {
                continue;
            }
            let (uid, interface) = (c.uid.to_ne_bytes(), c.interface.to_ne_bytes());
            let foreground = table.lookup(maps.foreground, &uid).ok().and_then(|v| v.first().copied()).unwrap_or(0);
            // `StatsKey`: uid, tag, counter set, interface. Tags aren't known here.
            let key = [uid, [0; 4], u32::from(foreground).to_ne_bytes(), interface].concat();
            grow(table, stats, &key, c.way, new);
            grow(table, maps.apps, &uid, c.way, new);
            grow(table, maps.interfaces, &interface, c.way, new);
        }
    }
}

/// Adds to a `StatsValue`: packets and bytes received, then sent. A full map takes no new entry, as in the kernel.
fn grow(table: &mut Table, map: u32, key: &[u8], way: Way, (packets, bytes): (u64, u64)) {
    let mut value = table.lookup(map, key).unwrap_or_else(|_| vec![0; 32]);
    let at = if way == Way::In { 0 } else { 16 };
    for (field, more) in value[at..at + 16].as_chunks_mut::<8>().0.iter_mut().zip([packets, bytes]) {
        *field = u64::from_ne_bytes(*field).wrapping_add(more).to_ne_bytes();
    }
    let _ = table.update(map, key, &value, ANY);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{MapSpec, Object};

    fn android() -> Table {
        let mut t = Table::new(1);
        for (name, kind, key, value) in [
            ("configuration_map", 2, 4, 4),
            ("stats_map_A", 1, 16, 32),
            ("stats_map_B", 1, 16, 32),
            ("app_uid_stats_map", 1, 4, 32),
            ("iface_stats_map", 1, 4, 32),
            ("uid_counterset_map", 1, 4, 1),
        ] {
            let name = std::array::from_fn(|i| name.as_bytes().get(i).copied().filter(|_| i < 15).unwrap_or(0));
            t.add(Object::map(MapSpec { kind, key, value, max: 10, flags: 0 }, name)).expect("a map");
        }
        t
    }

    fn id(t: &Table, name: &str, key: u32) -> u32 {
        t.named(name, key, 32).expect("there")
    }

    fn numbers(t: &mut Table, map: u32, key: &[u8]) -> Vec<u64> {
        let v = t.lookup(map, key).expect("an entry");
        v.as_chunks().0.iter().map(|c| u64::from_ne_bytes(*c)).collect()
    }

    fn key(uid: u32, set: u32, interface: u32) -> Vec<u8> {
        [uid, 0, set, interface].iter().flat_map(|n| n.to_ne_bytes()).collect()
    }

    fn count(way: Way, uid: u32, packets: u64, bytes: u64) -> Count {
        Count { way, uid, interface: 2, packets, bytes }
    }

    #[test]
    fn only_what_is_new_is_added() {
        let (mut t, mut u) = (android(), Usage::default());
        u.add(&mut t, &[count(Way::In, 10_100, 2, 3000), count(Way::Out, 10_100, 1, 60), count(Way::Out, 10_101, 1, 40)]);
        u.add(&mut t, &[count(Way::In, 10_100, 3, 4000), count(Way::Out, 10_100, 1, 60)]);
        let (a, apps, interfaces) = (id(&t, "stats_map_A", 16), id(&t, "app_uid_stats_map", 4), id(&t, "iface_stats_map", 4));
        assert_eq!(numbers(&mut t, a, &key(10_100, 0, 2)), [3, 4000, 1, 60]);
        assert_eq!(numbers(&mut t, apps, &10_100u32.to_ne_bytes()), [3, 4000, 1, 60]);
        assert_eq!(numbers(&mut t, interfaces, &2u32.to_ne_bytes()), [3, 4000, 2, 100]);
    }

    #[test]
    fn traffic_goes_to_the_map_in_use_and_to_the_apps_counter_set() {
        let (mut t, mut u) = (android(), Usage::default());
        let (config, sets) = (t.named("configuration_map", 4, 4).expect("there"), t.named("uid_counterset_map", 4, 1).expect("there"));
        u.add(&mut t, &[count(Way::In, 10_100, 1, 100)]);
        assert!(switches(&t, config, &1u32.to_ne_bytes()) && !switches(&t, config, &0u32.to_ne_bytes()));
        t.update(config, &1u32.to_ne_bytes(), &1u32.to_ne_bytes(), ANY).expect("switched");
        t.update(sets, &10_100u32.to_ne_bytes(), &[1], ANY).expect("in the foreground");
        u.add(&mut t, &[count(Way::In, 10_100, 2, 150)]);
        let (a, b) = (id(&t, "stats_map_A", 16), id(&t, "stats_map_B", 16));
        assert_eq!(numbers(&mut t, a, &key(10_100, 0, 2)), [1, 100, 0, 0]);
        assert_eq!(numbers(&mut t, b, &key(10_100, 1, 2)), [1, 50, 0, 0]);
        assert!(is_usage(&t, a) && is_usage(&t, b) && !is_usage(&t, config));
    }

    #[test]
    fn nothing_is_lost_before_android_made_its_maps() {
        let (mut t, mut u) = (Table::new(1), Usage::default());
        u.add(&mut t, &[count(Way::In, 0, 1, 100)]);
        let mut t = android();
        u.add(&mut t, &[count(Way::In, 0, 2, 200)]);
        let apps = id(&t, "app_uid_stats_map", 4);
        assert_eq!(numbers(&mut t, apps, &0u32.to_ne_bytes()), [2, 200, 0, 0]);
    }
}
