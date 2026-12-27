//! Whether a host can take work (#4280): `ready`'s answer from facts the caller read. Pure. The
//! reasons name pools and goldens and no path, so the HTTP front can give them to anyone.
//!
//! A host is ready while every platform its pools hold devices of is usable (with no pool, any
//! platform), every golden the host config names is present, each pool has `warm_min` members
//! booted (in use or not, so a client taking one doesn't turn the host unready) and a new session
//! would find a device: room under the ceiling, or a running one nobody holds, which `session_open`
//! reuses.

use serde_json::{Value, json};

use crate::broker::pool::Platform;

/// One platform on this host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Side {
    /// Why its devices can't run here; `None` when they can.
    pub unusable: Option<String>,
    /// Devices of it running, a pool's or not.
    pub running: usize,
    /// Of those, the ones no session or other owner holds.
    pub idle: usize,
    /// Its own cap (`farm_ceiling`'s `android` or `ios`).
    pub cap: Option<usize>,
}

/// One pool, as its file and its member book say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    pub name: String,
    pub platform: Platform,
    pub warm_min: usize,
    /// Members booted.
    pub warm: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub android: Side,
    pub ios: Side,
    pub ceiling: Option<usize>,
    pub pools: Vec<Pool>,
    pub missing_goldens: Vec<String>,
    /// What else keeps the host from work, said as it is.
    pub problems: Vec<String>,
}

/// How many more sessions of a platform the host can take, and at most how many devices; `None`
/// without a limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Capacity {
    free: Option<usize>,
    max: Option<usize>,
}

impl Facts {
    fn capacity(&self, side: &Side) -> Capacity {
        if side.unusable.is_some() {
            return Capacity { free: Some(0), max: Some(0) };
        }
        let least = |a: Option<usize>, b: Option<usize>| a.into_iter().chain(b).min();
        let max = least(side.cap, self.ceiling);
        let room = least(
            side.cap.map(|c| c.saturating_sub(side.running)),
            self.ceiling.map(|c| c.saturating_sub(self.android.running + self.ios.running)),
        );
        Capacity { free: room.zip(max).map(|(r, m)| (r + side.idle).min(m)), max }
    }

    /// `{ready, reasons, capacity: {ios: {free, max}, android: {free, max}}}`.
    pub fn judge(&self) -> Value {
        let mut reasons = self.problems.clone();
        let sides = [("android", Platform::Android, &self.android), ("ios", Platform::Ios, &self.ios)];
        let pooled = |p: Platform| self.pools.iter().any(|q| q.platform == p);
        let none_usable = sides.iter().all(|(_, _, s)| s.unusable.is_some());
        for (name, platform, side) in &sides {
            if let Some(why) = &side.unusable
                && (pooled(*platform) || (self.pools.is_empty() && none_usable))
            {
                reasons.push(format!("{name}: {why}"));
            }
        }
        reasons.extend(self.missing_goldens.iter().map(|g| format!("golden `{g}` is missing or stale")));
        for p in self.pools.iter().filter(|p| p.warm < p.warm_min) {
            reasons.push(format!("pool `{}`: {} of {} members warm", p.name, p.warm, p.warm_min));
        }
        // With pools, each pooled platform needs room; with none, one platform with room is enough.
        let full: Vec<String> = sides
            .iter()
            .filter(|(_, p, s)| s.unusable.is_none() && (pooled(*p) || self.pools.is_empty()))
            .map(|(name, _, s)| (name, self.capacity(s)))
            .filter(|(_, c)| c.free == Some(0))
            .map(|(name, c)| format!("{name}: full, at its ceiling of {} devices", c.max.unwrap_or(0)))
            .collect();
        let open = sides.iter().any(|(_, _, s)| s.unusable.is_none() && self.capacity(s).free != Some(0));
        if !self.pools.is_empty() || !open {
            reasons.extend(full);
        }
        let capacity = |s| {
            let c = self.capacity(s);
            json!({"free": c.free, "max": c.max})
        };
        json!({
            "ready": reasons.is_empty(),
            "reasons": reasons,
            "capacity": {"ios": capacity(&self.ios), "android": capacity(&self.android)},
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(platform: Platform, warm_min: usize, warm: usize) -> Pool {
        Pool { name: "p".into(), platform, warm_min, warm }
    }

    fn no_ios() -> Facts {
        Facts { ios: Side { unusable: Some("needs a Mac".into()), ..Side::default() }, ..Facts::default() }
    }

    fn reasons(f: &Facts) -> Vec<String> {
        let v = f.judge();
        let r: Vec<String> = v["reasons"].as_array().expect("reasons").iter().map(|r| r.as_str().expect("text").to_owned()).collect();
        assert_eq!(v["ready"], json!(r.is_empty()));
        r
    }

    #[test]
    fn a_host_with_no_limit_and_no_pool_is_ready_on_one_platform() {
        assert_eq!(
            no_ios().judge(),
            json!({"ready": true, "reasons": [], "capacity": {"ios": {"free": 0, "max": 0}, "android": {"free": null, "max": null}}})
        );
    }

    #[test]
    fn a_platform_that_cannot_run_counts_when_a_pool_needs_it_or_no_other_runs() {
        let mut f = no_ios();
        f.pools = vec![pool(Platform::Ios, 0, 0)];
        assert_eq!(reasons(&f), ["ios: needs a Mac"]);
        f.pools.clear();
        f.android.unusable = Some("no SDK".into());
        assert_eq!(reasons(&f), ["android: no SDK", "ios: needs a Mac"]);
    }

    #[test]
    fn a_missing_golden_and_a_cold_pool_are_named() {
        let f = Facts { pools: vec![pool(Platform::Android, 2, 1)], missing_goldens: vec!["base".into()], ..no_ios() };
        assert_eq!(reasons(&f), ["golden `base` is missing or stale", "pool `p`: 1 of 2 members warm"]);
    }

    #[test]
    fn a_full_ceiling_is_unready_unless_a_running_device_is_free() {
        let mut f = Facts { ceiling: Some(2), ..no_ios() };
        f.android.running = 2;
        assert_eq!(reasons(&f), ["android: full, at its ceiling of 2 devices"]);
        // The ceiling is full of warm members: that is the state a pool aims for.
        f.pools = vec![pool(Platform::Android, 2, 2)];
        f.android.idle = 2;
        assert!(reasons(&f).is_empty());
        assert_eq!(f.judge()["capacity"]["android"], json!({"free": 2, "max": 2}));
        // Both are taken.
        f.android.idle = 0;
        assert_eq!(reasons(&f), ["android: full, at its ceiling of 2 devices"]);
    }

    #[test]
    fn the_tighter_of_the_cap_and_the_ceiling_counts() {
        let mut f = Facts { ceiling: Some(5), ..Facts::default() };
        f.android = Side { cap: Some(3), running: 1, ..Side::default() };
        f.ios.running = 3;
        let v = f.judge();
        assert_eq!(v["capacity"], json!({"ios": {"free": 1, "max": 5}, "android": {"free": 1, "max": 3}}));
        // Android is at its own cap; with no pool iOS's room is enough.
        f.android.running = 3;
        f.ios.running = 1;
        assert!(reasons(&f).is_empty());
        f.pools = vec![pool(Platform::Android, 0, 0)];
        assert_eq!(reasons(&f), ["android: full, at its ceiling of 3 devices"]);
    }
}
