//! The load rule (#5479): the 1-minute load holds new devices only while the CPUs also have little
//! idle time, and neither number flips a verdict by moving a little around its limit.
//!
//! The load average counts every runnable thread, and threads in uninterruptible waits too, so a
//! host running many short compiles shows a load far above its CPU count while its CPUs still have
//! idle time. The margins and [`Thresholds::min_idle_pct`](crate::verdict::Thresholds) are chosen,
//! not measured.

use serde::Serialize;

/// The window CPU idle time is averaged over: the kernel's own for the 1-minute load.
pub const IDLE_WINDOW_S: u32 = 60;
/// A load that reached a limit counts as over it until it falls under this share of the limit.
pub const LOAD_RELEASE: f64 = 0.8;
/// Idle time that fell under a limit counts as under it until it is this many points above it.
pub const IDLE_RELEASE_PTS: f64 = 10.0;

/// A reading and the value it is judged by, which moves towards "hold" at once and back only past
/// a margin. Comparing `judged` with any limit has hysteresis, whatever the limit is, so the
/// host's verdict and every prediction share it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Steady {
    pub now: f64,
    pub judged: f64,
}

impl Steady {
    /// A first reading: judged by its own value.
    pub fn new(now: f64) -> Steady {
        Steady { now, judged: now }
    }

    /// The next load: it rises at once and falls once `now` is under [`LOAD_RELEASE`] of it.
    pub fn load(before: Option<Steady>, now: f64) -> Steady {
        Steady { now, judged: before.map_or(now, |b| b.judged.min(now / LOAD_RELEASE).max(now)) }
    }

    /// The next idle percent: it falls at once and rises [`IDLE_RELEASE_PTS`] behind `now`.
    pub fn idle(before: Option<Steady>, now: f64) -> Steady {
        Steady { now, judged: before.map_or(now, |b| b.judged.max(now - IDLE_RELEASE_PTS).min(now)) }
    }
}

/// How the load compares with its limit.
#[derive(Clone, Debug, PartialEq)]
pub enum Judged {
    /// Under the limit.
    Under,
    /// At or above it, and the CPUs have the idle time to admit anyway: "45% idle ...".
    Idle(String),
    /// At or above it, and why idle time doesn't help.
    Over(String),
}

/// Judges `load` plus what new devices would add (`boot_cores`, 0 for the host as it is) against
/// `limit`. Over it, the host still admits when its CPUs are at least `min_idle_pct` idle and the
/// new devices' boots fit in that idle time.
pub fn judge(load: Steady, idle: Option<Steady>, limit: f64, min_idle_pct: f64, boot_cores: f64, cpus: usize) -> Judged {
    if load.judged + boot_cores < limit {
        return Judged::Under;
    }
    let boot_pct = boot_cores / cpus.max(1) as f64 * 100.0;
    match idle {
        None => Judged::Over("CPU idle time isn't known yet".to_owned()),
        Some(i) if i.judged >= min_idle_pct && i.judged >= boot_pct => {
            Judged::Idle(format!("the CPUs are {:.0}% idle (at least {min_idle_pct:.0}%)", i.now))
        }
        Some(i) if i.now < min_idle_pct => Judged::Over(format!("the CPUs are {:.0}% idle, under {min_idle_pct:.0}%", i.now)),
        Some(i) if i.judged < min_idle_pct => Judged::Over(format!(
            "the CPUs are {:.0}% idle after less than {min_idle_pct:.0}%: {:.0}% ends the hold",
            i.now,
            min_idle_pct + IDLE_RELEASE_PTS
        )),
        Some(i) => Judged::Over(format!("the CPUs are {:.0}% idle and booting takes {boot_pct:.0}%", i.now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether each load of `loads`, in turn, is at or above `limit`.
    fn over(loads: &[f64], limit: f64) -> Vec<bool> {
        let mut last = None;
        loads
            .iter()
            .map(|&l| {
                let s = Steady::load(last, l);
                last = Some(s);
                s.judged >= limit
            })
            .collect()
    }

    #[test]
    fn a_load_enters_at_the_limit_and_leaves_under_the_margin() {
        assert_eq!(over(&[23.9, 24.0, 23.0, 25.0, 19.3, 19.1, 23.9], 24.0), [false, true, true, true, true, false, false]);
        // The same readings against a lower limit, as a prediction has it: its own entry and exit.
        assert_eq!(over(&[19.0, 20.0, 17.0, 15.9], 20.0), [false, true, true, false]);
        assert_eq!(over(&[0.0, 0.0], 1.0), [false, false]);
    }

    #[test]
    fn idle_time_falls_at_once_and_counts_again_past_the_margin() {
        let mut last = None;
        let enough: Vec<bool> = [21.0, 19.0, 25.0, 29.9, 30.0, 21.0]
            .iter()
            .map(|&i| {
                let s = Steady::idle(last, i);
                last = Some(s);
                s.judged >= 20.0
            })
            .collect();
        assert_eq!(enough, [true, false, false, false, true, true]);
    }

    #[test]
    fn idle_time_admits_only_what_fits_in_it() {
        let (load, idle) = (Steady::new(84.0), Some(Steady::new(40.0)));
        assert_eq!(judge(Steady::new(1.0), None, 24.0, 20.0, 2.5, 16), Judged::Under);
        assert!(matches!(judge(load, idle, 24.0, 20.0, 0.0, 16), Judged::Idle(_)));
        // 40% of 16 CPUs is 6.4 cores: two boots of 2.5 fit, three don't.
        assert!(matches!(judge(load, idle, 24.0, 20.0, 5.0, 16), Judged::Idle(_)));
        assert_eq!(judge(load, idle, 24.0, 20.0, 7.5, 16), Judged::Over("the CPUs are 40% idle and booting takes 47%".to_owned()));
        assert_eq!(judge(load, Some(Steady::new(3.0)), 24.0, 20.0, 0.0, 16), Judged::Over("the CPUs are 3% idle, under 20%".to_owned()));
        assert_eq!(judge(load, None, 24.0, 20.0, 0.0, 16), Judged::Over("CPU idle time isn't known yet".to_owned()));
        let back = Steady { now: 25.0, judged: 19.0 };
        assert_eq!(
            judge(load, Some(back), 24.0, 20.0, 0.0, 16),
            Judged::Over("the CPUs are 25% idle after less than 20%: 30% ends the hold".to_owned())
        );
    }
}
