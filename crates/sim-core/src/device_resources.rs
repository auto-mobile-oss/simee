//! Widgets and Live Activities as launchd job sets (#3482, part of #2519): which jobs each
//! `device_resources` field names, the enable and disable planned through the [`Ledger`] (so the
//! owner's earlier overrides come back on undo), and the state read back from `launchctl list`
//! and `launchctl print-disabled`. Pure: the iOS calls stay with the method.

use serde::Serialize;

use crate::foreground::launchd_jobs;
use crate::launchd::{self, Ledger};

/// WidgetKit's daemon.
pub const CHRONOD: &str = "com.apple.chronod";
/// ActivityKit's daemon.
pub const LIVEACTIVITIESD: &str = "com.apple.liveactivitiesd";
/// A running widget renderer's job label starts with this: evidence that widgets are live.
pub const WIDGET_RENDERER_PREFIX: &str = "UIKitApplication:com.apple.chrono.WidgetRenderer-";

/// A resource `device_resources` switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    Widgets,
    LiveActivities,
}

impl Resource {
    pub const ALL: [Resource; 2] = [Resource::Widgets, Resource::LiveActivities];

    pub fn name(self) -> &'static str {
        match self {
            Resource::Widgets => "widgets",
            Resource::LiveActivities => "live_activities",
        }
    }

    /// The jobs launchd's overrides switch for this resource.
    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Resource::Widgets => &[CHRONOD],
            Resource::LiveActivities => &[LIVEACTIVITIESD],
        }
    }

    /// The name this resource is recorded under in the [`Ledger`].
    pub fn profile(self) -> &'static str {
        match self {
            Resource::Widgets => "resource:widgets",
            Resource::LiveActivities => "resource:live_activities",
        }
    }
}

/// The `device_resources` arguments: `Some(true)` turns a resource on, `Some(false)` off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub widgets: Option<bool>,
    pub live_activities: Option<bool>,
}

impl Request {
    /// The resources asked for, with their wanted state; an error when neither field is set.
    pub fn wanted(&self) -> Result<Vec<(Resource, bool)>, String> {
        let wanted: Vec<_> = [(Resource::Widgets, self.widgets), (Resource::LiveActivities, self.live_activities)]
            .into_iter()
            .filter_map(|(r, v)| Some((r, v?)))
            .collect();
        if wanted.is_empty() {
            return Err("device_resources needs widgets or live_activities (true or false)".to_owned());
        }
        Ok(wanted)
    }
}

/// What a plan changes in the overrides file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The overrides file's entries after the change.
    pub entries: Vec<(String, bool)>,
    /// The ledger after the change.
    pub ledger: Ledger,
    /// Whether the file or the ledger changed.
    pub changed: bool,
    /// Labels that stay disabled on a request to enable: another profile holds them, the owner
    /// disabled them before, or their prior override was never read.
    pub kept: Vec<String>,
}

/// Plans `wanted` over the overrides `entries` (`launchctl print-disabled`, [`None`] when it
/// couldn't be read) and `ledger`. `profiles` are the other launchd profiles (name, labels) that
/// may hold a label, as [`Ledger::undo`] takes them.
pub fn plan(wanted: &[(Resource, bool)], entries: Option<&[(String, bool)]>, ledger: &Ledger, profiles: &[(&str, &[&str])]) -> Plan {
    let mut out = Plan { entries: entries.unwrap_or_default().to_vec(), ledger: ledger.clone(), ..Plan::default() };
    for &(resource, on) in wanted {
        let labels = resource.labels();
        if on {
            let applied = out.ledger.applied.iter().any(|a| a == resource.profile());
            if applied {
                let undo = out.ledger.undo(resource.profile(), labels, profiles);
                out.entries = launchd::restore(&out.entries, &undo.restore);
                out.kept.extend(undo.kept);
                out.changed = true;
            } else if entries.is_some() && launchd::all_disabled(&out.entries, labels) {
                // Disabled by the owner or something else, not by us: enabling is explicit.
                out.entries = launchd::with(&out.entries, labels, false);
                out.changed = true;
            }
        } else {
            let changed = match entries {
                Some(before) => out.ledger.apply(resource.profile(), labels, before),
                None => out.ledger.apply_unread(resource.profile(), labels),
            };
            let entries = launchd::with(&out.entries, labels, true);
            out.changed |= changed || entries != out.entries;
            out.entries = entries;
        }
    }
    out
}

/// A resource's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    On,
    Off,
    Unknown,
}

/// One resource read back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub resource: Resource,
    pub state: State,
    /// A job of the resource runs (for widgets, a renderer counts too).
    pub running: bool,
    /// Disabled in the overrides but a job still has a pid: the next boot stops it.
    pub reboot_pending: bool,
}

/// Reads each resource from `launchctl list` and `launchctl print-disabled` (`None`: that read
/// failed). A job disabled in the overrides is off; otherwise a job listed is on; with neither
/// saying so the state is unknown.
pub fn read(list: Option<&str>, print_disabled: Option<&str>) -> Vec<Status> {
    let jobs = list.map(launchd_jobs);
    let overrides = print_disabled.map(launchd::parse_print_disabled);
    Resource::ALL
        .iter()
        .map(|&resource| {
            let labels = resource.labels();
            let pid_of = |label: &str| jobs.as_ref()?.iter().find(|(l, _)| l == label)?.1;
            let listed = |label: &str| jobs.as_ref().is_some_and(|j| j.iter().any(|(l, _)| l == label));
            let running = labels.iter().any(|l| pid_of(l).is_some())
                || (resource == Resource::Widgets
                    && jobs.as_ref().is_some_and(|j| j.iter().any(|(l, p)| p.is_some() && l.starts_with(WIDGET_RENDERER_PREFIX))));
            let off = overrides.as_ref().is_some_and(|o| launchd::all_disabled(o, labels));
            let state = if off {
                State::Off
            } else if labels.iter().any(|l| listed(l)) {
                State::On
            } else {
                State::Unknown
            };
            Status { resource, state, running, reboot_pending: off && running }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> String {
        let path = format!("{}/testdata/foreground/launchctl-list-ios27.2.txt", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn entry(label: &str, disabled: bool) -> (String, bool) {
        (label.to_owned(), disabled)
    }

    #[test]
    fn device_resources_fixture_reads_both_running() {
        let status = read(Some(&fixture()), None);
        assert_eq!(status.len(), 2);
        for s in &status {
            assert_eq!((s.state, s.running, s.reboot_pending), (State::On, true, false), "{:?}", s.resource);
        }
    }

    #[test]
    fn device_resources_disabled_with_pid_is_a_pending_reboot() {
        let disabled = "disabled services = {\n\t\"com.apple.chronod\" => disabled\n}\n";
        let status = read(Some(&fixture()), Some(disabled));
        assert_eq!((status[0].state, status[0].reboot_pending), (State::Off, true));
        assert_eq!((status[1].state, status[1].reboot_pending), (State::On, false));
    }

    #[test]
    fn device_resources_unread_is_unknown() {
        assert!(read(None, None).iter().all(|s| s.state == State::Unknown && !s.running));
        // Not listed and not disabled: a device that hasn't loaded them says nothing.
        assert!(read(Some("PID\tStatus\tLabel\n"), None).iter().all(|s| s.state == State::Unknown));
        let off = read(Some("PID\tStatus\tLabel\n"), Some("\"com.apple.liveactivitiesd\" => true"));
        assert_eq!((off[1].state, off[1].reboot_pending), (State::Off, false));
    }

    #[test]
    fn device_resources_renderer_alone_is_running_widgets() {
        let list = "PID\tStatus\tLabel\n-\t0\tcom.apple.chronod\n7\t0\tUIKitApplication:com.apple.chrono.WidgetRenderer-Default[4f44][rb-legacy]\n";
        let status = read(Some(list), None);
        assert_eq!((status[0].state, status[0].running), (State::On, true));
        assert!(!status[1].running);
    }

    #[test]
    fn device_resources_off_plans_chronod_and_undo_restores_the_owners_value() {
        // The owner had enabled chronod explicitly and disabled something else.
        let before = vec![entry(CHRONOD, false), entry("com.apple.weatherd", true)];
        let off = plan(&[(Resource::Widgets, false)], Some(&before), &Ledger::default(), &[]);
        assert!(off.changed);
        assert_eq!(off.entries, vec![entry(CHRONOD, true), entry("com.apple.weatherd", true)]);
        assert_eq!(off.ledger.applied, ["resource:widgets"]);

        let on = plan(&[(Resource::Widgets, true)], Some(&off.entries), &off.ledger, &[]);
        assert_eq!(on.entries, before);
        assert!(on.ledger.applied.is_empty() && on.ledger.prior.is_empty());
    }

    #[test]
    fn device_resources_undo_removes_an_override_that_was_never_there() {
        let off = plan(&[(Resource::LiveActivities, false)], Some(&[]), &Ledger::default(), &[]);
        let on = plan(&[(Resource::LiveActivities, true)], Some(&off.entries), &off.ledger, &[]);
        assert!(on.entries.is_empty());
    }

    #[test]
    fn device_resources_owner_disabled_stays_disabled_and_other_profiles_hold() {
        let before = vec![entry(CHRONOD, true)];
        let off = plan(&[(Resource::Widgets, false)], Some(&before), &Ledger::default(), &[]);
        let on = plan(&[(Resource::Widgets, true)], Some(&off.entries), &off.ledger, &[]);
        assert_eq!(on.entries, before);
        assert_eq!(on.kept, [CHRONOD]);

        let mut ledger = Ledger::default();
        ledger.apply("slim", &[CHRONOD], &[]);
        let off = plan(&[(Resource::Widgets, false)], Some(&[entry(CHRONOD, true)]), &ledger, &[]);
        let slim: &[&str] = &[CHRONOD];
        let on = plan(&[(Resource::Widgets, true)], Some(&off.entries), &off.ledger, &[("slim", slim)]);
        assert_eq!(on.kept, [CHRONOD]);
        assert_eq!(on.entries, vec![entry(CHRONOD, true)]);
    }

    #[test]
    fn device_resources_on_without_our_record_enables_a_disabled_job_only() {
        let on = plan(&[(Resource::Widgets, true)], Some(&[entry(CHRONOD, true)]), &Ledger::default(), &[]);
        assert_eq!(on.entries, vec![entry(CHRONOD, false)]);
        let idle = plan(&[(Resource::Widgets, true)], Some(&[]), &Ledger::default(), &[]);
        assert!(!idle.changed && idle.entries.is_empty());
    }

    #[test]
    fn device_resources_unread_overrides_leave_the_prior_unknown() {
        let off = plan(&[(Resource::Widgets, false)], None, &Ledger::default(), &[]);
        assert_eq!(off.ledger.prior, [(CHRONOD.to_owned(), launchd::Prior::Unknown)]);
        let on = plan(&[(Resource::Widgets, true)], None, &off.ledger, &[]);
        assert_eq!(on.kept, [CHRONOD]);
    }

    #[test]
    fn device_resources_a_request_with_neither_field_is_refused() {
        assert!(Request::default().wanted().expect_err("refused").contains("widgets or live_activities"));
        let both = Request { widgets: Some(false), live_activities: Some(true) };
        assert_eq!(both.wanted().expect("wanted"), [(Resource::Widgets, false), (Resource::LiveActivities, true)]);
    }
}
