//! An Automotive device's car service state read from `dumpsys car_service`: the driving state,
//! the UX restrictions of one display and an app's distraction-optimized activities (#3713).
//!
//! Ported from AutoMobile's `carServiceDumpParsers.ts`, which reads API 34 CarService dumps. Text
//! that doesn't match is `None`, never a guess and never a panic.
//!
//! The commands are `dumpsys car_service --services CarDrivingStateService` (driving state) and
//! `... CarUxRestrictionsManagerService` (UX restrictions); a DO activity list comes from the
//! package's own query.

use std::collections::BTreeSet;

/// The car service's driving state: `Current Driving State: 0|1|2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrivingState {
    Parked,
    Idling,
    Moving,
}

impl DrivingState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parked => "parked",
            Self::Idling => "idling",
            Self::Moving => "moving",
        }
    }
}

/// One display's UX restrictions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UxRestrictions {
    /// Apps must be distraction optimized (`DO: true`).
    pub do_required: bool,
    /// The active restriction bit mask (`UxR:`).
    pub mask: u32,
}

/// The driving state in a `CarDrivingStateService` dump; `None` for an unknown state or no line.
#[must_use]
pub fn driving_state(text: &str) -> Option<DrivingState> {
    let value = text.lines().find_map(|line| line.trim().strip_prefix("Current Driving State:"))?;
    match value.trim() {
        "0" => Some(DrivingState::Parked),
        "1" => Some(DrivingState::Idling),
        "2" => Some(DrivingState::Moving),
        _ => None,
    }
}

/// The restrictions of `display` in a `CarUxRestrictionsManagerService` dump, from its
/// `Display id: <n> UXR: DO: <bool> UxR: <mask> time: <t>` line. Other displays' lines are skipped.
#[must_use]
pub fn ux_restrictions(text: &str, display: u32) -> Option<UxRestrictions> {
    text.lines().filter_map(|line| ux_line(line.trim())).find(|(id, _)| *id == display).map(|(_, restrictions)| restrictions)
}

fn ux_line(line: &str) -> Option<(u32, UxRestrictions)> {
    let mut words = line.split_whitespace();
    expect(&mut words, &["Display", "id:"])?;
    let id = words.next()?.parse().ok()?;
    expect(&mut words, &["UXR:", "DO:"])?;
    let do_required = match words.next()? {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    expect(&mut words, &["UxR:"])?;
    let mask = words.next()?.parse().ok()?;
    expect(&mut words, &["time:"])?;
    Some((id, UxRestrictions { do_required, mask }))
}

/// Consumes `labels` in order; `None` at the first word that differs.
fn expect<'a>(words: &mut impl Iterator<Item = &'a str>, labels: &[&str]) -> Option<()> {
    labels.iter().all(|label| words.next() == Some(label)).then_some(())
}

/// The distraction-optimized activities of `package`: `Some(empty)` for `No DO Activities for
/// <package>`, `None` when the first line isn't that package's header or a line isn't a class name.
#[must_use]
pub fn do_activities(text: &str, package: &str) -> Option<BTreeSet<String>> {
    let mut lines = text.trim().lines().map(str::trim);
    let header = lines.next()?;
    if header.strip_prefix("No DO Activities for ") == Some(package) {
        return Some(BTreeSet::new());
    }
    if header.strip_prefix("DO Activities for ") != Some(package) {
        return None;
    }
    let mut activities = BTreeSet::new();
    for line in lines.filter(|line| !line.is_empty()) {
        if !is_class_name(line) {
            return None;
        }
        activities.insert(line.to_string());
    }
    Some(activities)
}

/// A dotted Java name with at least two parts: `com.example.Outer$Inner`.
fn is_class_name(name: &str) -> bool {
    let mut parts = 0;
    for part in name.split('.') {
        let ok = !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
        if !ok {
            return false;
        }
        parts += 1;
    }
    parts >= 2
}

#[cfg(test)]
mod tests;
