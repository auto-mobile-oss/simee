//! Android's per-app firewall as data: what `netd`'s BPF program would do with the rules the system
//! server keeps in `configuration_map` and `uid_owner_map` (`bpf/progs/netd.c` in AOSP's Connectivity
//! module, `bpf_owner_match`).

use std::collections::BTreeSet;

use crate::table::Table;

/// Dozing, battery saver, restricted mode, low power standby and background: they let only the apps they list through.
const ALLOW_LISTS: u32 = 1 << 2 | 1 << 4 | 1 << 5 | 1 << 6 | BACKGROUND;
/// App standby and the three lists for a device's maker: they stop the apps they list.
const DENY_LISTS: u32 = 1 << 3 | 1 << 9 | 1 << 10 | 1 << 11;
/// Says nothing about traffic within the device.
const BACKGROUND: u32 = 1 << 12;

/// The uids that belong to apps. The container's user namespace has no others: 65534 is nobody, and a second Android user's start at 110000.
pub const APPS: std::ops::RangeInclusive<u32> = 10_000..=65_533;

/// Which apps may not use the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// Every app but the ones listed, instead of the ones listed.
    pub all_but: bool,
    pub uids: BTreeSet<u32>,
}

/// What applies to the loopback interface and to the others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policies {
    pub loopback: Policy,
    pub others: Policy,
}

fn blocked(enabled: u32, rules: u32) -> bool {
    enabled & (DENY_LISTS & rules | ALLOW_LISTS & !rules) != 0
}

fn policy(enabled: u32, owners: &[(u32, u32)]) -> Policy {
    let all_but = blocked(enabled, 0);
    let uids = owners.iter().filter(|(uid, rules)| APPS.contains(uid) && blocked(enabled, *rules) != all_but);
    Policy { all_but, uids: uids.map(|(uid, _)| *uid).collect() }
}

impl Policies {
    /// `enabled`: the lists in force. `owners`: each uid with the lists it is on.
    pub fn of(enabled: u32, owners: &[(u32, u32)]) -> Policies {
        Policies { loopback: policy(enabled & !BACKGROUND, owners), others: policy(enabled, owners) }
    }

    /// From Android's maps; nothing is blocked before they exist.
    pub fn read(table: &mut Table) -> Policies {
        let (Some(config), Some(owners)) = (table.named("configuration_map", 4, 4), table.named("uid_owner_map", 4, 8)) else {
            return Policies::default();
        };
        let enabled = table.lookup(config, &0u32.to_ne_bytes()).map_or(0, |v| word(&v, 0));
        // `UidOwnerValue`: an interface, then the lists.
        let owners: Vec<_> = table.entries(owners).map(|(k, v)| (word(k, 0), word(v, 4))).collect();
        Policies::of(enabled, &owners)
    }
}

/// The 32-bit number at `at`; 0 past the end.
pub fn word(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..).and_then(|b| b.first_chunk()).map_or(0, |b| u32::from_ne_bytes(*b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{ANY, MapSpec, Object};

    const DOZABLE: u32 = 1 << 2;
    const STANDBY: u32 = 1 << 3;

    fn only(uids: &[u32]) -> Policy {
        Policy { all_but: false, uids: uids.iter().copied().collect() }
    }

    fn all_but(uids: &[u32]) -> Policy {
        Policy { all_but: true, uids: uids.iter().copied().collect() }
    }

    #[test]
    fn a_list_counts_only_while_it_is_in_force() {
        let owners = [(10_100, STANDBY), (10_101, DOZABLE)];
        assert_eq!(Policies::of(0, &owners), Policies::default());
        assert_eq!(Policies::of(STANDBY, &owners).others, only(&[10_100]));
        assert_eq!(Policies::of(DOZABLE, &owners).others, all_but(&[10_101]));
    }

    #[test]
    fn an_app_has_to_pass_every_list() {
        let owners = [(10_100, STANDBY | DOZABLE), (10_101, DOZABLE), (10_102, STANDBY)];
        assert_eq!(Policies::of(STANDBY | DOZABLE, &owners).others, all_but(&[10_101]));
    }

    #[test]
    fn background_rules_leave_loopback_alone() {
        let p = Policies::of(BACKGROUND | STANDBY, &[(10_100, BACKGROUND), (10_101, STANDBY)]);
        assert_eq!(p.others, all_but(&[10_100]));
        assert_eq!(p.loopback, only(&[10_101]));
    }

    #[test]
    fn system_uids_are_never_blocked() {
        assert_eq!(Policies::of(STANDBY, &[(1000, STANDBY), (65_534, STANDBY)]), Policies::default());
    }

    #[test]
    fn the_rules_come_from_androids_maps() {
        let mut t = Table::new(1);
        assert_eq!(Policies::read(&mut t), Policies::default());
        let name = |n: &str| std::array::from_fn(|i| n.as_bytes().get(i).copied().filter(|_| i < 15).unwrap_or(0));
        let mut map = |kind, value, n| t.add(Object::map(MapSpec { kind, key: 4, value, max: 9, flags: 0 }, name(n))).expect("a map");
        let (config, owners) = (map(2, 4, "configuration_map"), map(1, 8, "uid_owner_map"));
        t.update(config, &0u32.to_ne_bytes(), &STANDBY.to_ne_bytes(), ANY).expect("enabled");
        let rule = [0u32.to_ne_bytes(), STANDBY.to_ne_bytes()].concat();
        t.update(owners, &10_100u32.to_ne_bytes(), &rule, ANY).expect("a rule");
        assert_eq!(Policies::read(&mut t).others, only(&[10_100]));
    }
}
