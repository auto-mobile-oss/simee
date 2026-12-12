//! The vision simulation picker and its stage label (#3501, the desktop part of #675), over
//! `sim_core::colorvision`. A per-window model: the picker's entries (Off, then the five modes),
//! the severity steps, the label shown over the stage while a simulation is on, the state as a
//! serializable struct, and [`State::apply`], the CPU path for frames the desktop already holds on
//! the CPU (Android frames, thumbnails, the held compare frame). The GPU color-matrix pass for the
//! live stage is a Mac follow-up. Pure: no device and no hypervisor.

// Not wired into a view yet: the picker and the GPU pass are follow-ups of #3501.
#![allow(dead_code)]

use rune::tok::Theme;
use rune::{El, LiveRegion, text};
use serde::{Deserialize, Serialize};
use sim_core::colorvision::{Mode, Simulation};

use crate::type_ramp;

/// The stage label, a named live region so a screen reader hears a simulation start or change.
pub const LABEL_KEY: &str = "vision-sim-label";
/// The picker's entries are `vision-sim-entry-<name>`; Off is `vision-sim-entry-off`.
pub const ENTRY_KEY_PREFIX: &str = "vision-sim-entry-";
/// The severity steps offered for the modes, as fractions.
pub const SEVERITY_STEPS: [f32; 4] = [0.25, 0.5, 0.75, 1.0];

/// One picker entry: Off, or a mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Off,
    Mode(Mode),
}

/// Off, then the five modes, in the picker's order.
pub const ENTRIES: [Entry; 6] = [
    Entry::Off,
    Entry::Mode(Mode::Protanopia),
    Entry::Mode(Mode::Deuteranopia),
    Entry::Mode(Mode::Tritanopia),
    Entry::Mode(Mode::Achromatopsia),
    Entry::Mode(Mode::Blur),
];

impl Entry {
    /// The entry's name in the picker: "Off", "Protanopia", ..., "Blur".
    pub fn label(self) -> String {
        match self {
            Entry::Off => "Off".to_owned(),
            Entry::Mode(m) => capitalize(m.name()),
        }
    }

    /// The key of the entry's row in the picker.
    pub fn key(self) -> String {
        match self {
            Entry::Off => format!("{ENTRY_KEY_PREFIX}off"),
            Entry::Mode(m) => format!("{ENTRY_KEY_PREFIX}{}", m.name()),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A window's vision simulation, as kept in its saved state. `mode` is the API's name for a mode
/// (`Mode::name`), none for Off, so a file written by one build reads in another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub mode: Option<String>,
    pub severity: f32,
}

impl Default for State {
    fn default() -> Self {
        State { mode: None, severity: sim_core::colorvision::DEFAULT_SEVERITY }
    }
}

impl State {
    /// The picker's choice: Off, or `mode` at `severity` (clamped to 0..=1).
    pub fn set(&mut self, entry: Entry, severity: f32) {
        self.mode = match entry {
            Entry::Off => None,
            Entry::Mode(m) => Some(m.name().to_owned()),
        };
        self.severity = if severity.is_nan() { 1.0 } else { severity.clamp(0.0, 1.0) };
    }

    /// The simulation to run: none when Off, a mode this build doesn't know, or severity 0.
    pub fn simulation(&self) -> Option<Simulation> {
        let mode = Mode::parse(self.mode.as_deref()?).ok()?;
        Simulation::new(mode, Some(f64::from(self.severity))).ok().filter(|s| !s.is_identity())
    }

    /// The entry the picker marks.
    pub fn entry(&self) -> Entry {
        self.mode.as_deref().and_then(|n| Mode::parse(n).ok()).map_or(Entry::Off, Entry::Mode)
    }

    /// The label over the stage, like "Deuteranopia 100%"; none while nothing is simulated.
    pub fn label(&self) -> Option<String> {
        let sim = self.simulation()?;
        Some(format!("{} {}%", capitalize(sim.mode.name()), (sim.severity * 100.0).round() as u32))
    }

    /// `rgba` as the simulated viewer sees it, in place; a no-op when Off or at identity.
    pub fn apply(&self, rgba: &mut [u8], width: u32, height: u32) {
        if let Some(sim) = self.simulation() {
            sim.apply(width, height, rgba);
        }
    }

    /// The stage label as a named polite live region, none while nothing is simulated.
    pub fn label_view(&self, theme: Theme) -> Option<El> {
        let line = self.label()?;
        Some(
            text(line.clone())
                .key(LABEL_KEY.to_owned())
                .role("status")
                .label(format!("Simulating {line}"))
                .live_region(LiveRegion::Polite)
                .font(type_ramp::label())
                .color(theme.text_secondary)
                .wrap(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 3] = [255, 56, 60];
    const GREEN: [u8; 3] = [52, 199, 89];

    fn lab(rgb: [u8; 3]) -> [f64; 3] {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let (r, g, b) = (lin(rgb[0]), lin(rgb[1]), lin(rgb[2]));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
        let f = |t: f64| if t > 216.0 / 24389.0 { t.cbrt() } else { (24389.0 / 27.0 * t + 16.0) / 116.0 };
        let (fx, fy, fz) = (f(x), f(y), f(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    fn cie76(a: [u8; 3], b: [u8; 3]) -> f64 {
        let (a, b) = (lab(a), lab(b));
        a.iter().zip(&b).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt()
    }

    fn buf() -> Vec<u8> {
        vec![255, 56, 60, 255, 52, 199, 89, 255, 10, 20, 30, 128, 200, 100, 0, 255]
    }

    fn state(entry: Entry, severity: f32) -> State {
        let mut s = State::default();
        s.set(entry, severity);
        s
    }

    #[test]
    fn six_entries_in_order() {
        let labels: Vec<_> = ENTRIES.iter().map(|e| e.label()).collect();
        assert_eq!(labels, ["Off", "Protanopia", "Deuteranopia", "Tritanopia", "Achromatopsia", "Blur"]);
        assert_eq!(ENTRIES[2].key(), "vision-sim-entry-deuteranopia");
        assert_eq!(ENTRIES[0].key(), "vision-sim-entry-off");
        assert!(SEVERITY_STEPS.windows(2).all(|w| w[0] < w[1]) && SEVERITY_STEPS[3] == 1.0);
    }

    #[test]
    fn off_and_severity_zero_leave_the_buffer_alone() {
        for s in
            [State::default(), state(Entry::Off, 1.0), state(Entry::Mode(Mode::Deuteranopia), 0.0), state(Entry::Mode(Mode::Blur), 0.0)]
        {
            let mut b = buf();
            s.apply(&mut b, 2, 2);
            assert_eq!(b, buf());
            assert_eq!(s.label(), None);
        }
    }

    #[test]
    fn deuteranopia_brings_red_and_green_together() {
        let s = state(Entry::Mode(Mode::Deuteranopia), 1.0);
        let mut b = buf();
        s.apply(&mut b, 2, 2);
        let sim = Simulation::new(Mode::Deuteranopia, Some(1.0)).unwrap();
        assert_eq!(&b[0..3], &sim.color(RED));
        assert_eq!(&b[4..7], &sim.color(GREEN));
        assert_eq!(b[3], 255);
        assert_eq!(b[11], 128, "alpha is left alone");
        let before = cie76(RED, GREEN);
        let after = cie76(sim.color(RED), sim.color(GREEN));
        assert!(after < before / 2.0, "{after} vs {before}");
        assert!(after < 25.0, "{after}");
    }

    #[test]
    fn the_label_reads_mode_and_percent() {
        assert_eq!(state(Entry::Mode(Mode::Deuteranopia), 1.0).label().as_deref(), Some("Deuteranopia 100%"));
        assert_eq!(state(Entry::Mode(Mode::Blur), 0.5).label().as_deref(), Some("Blur 50%"));
    }

    #[test]
    fn state_round_trips_and_tolerates_gaps() {
        let s = state(Entry::Mode(Mode::Tritanopia), 0.75);
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<State>(&json).unwrap(), s);
        assert_eq!(serde_json::from_str::<State>("{}").unwrap(), State::default());
        let unknown: State = serde_json::from_str(r#"{"mode":"nope","severity":1.0}"#).unwrap();
        assert_eq!(unknown.simulation(), None);
        assert_eq!(unknown.entry(), Entry::Off);
        assert_eq!(s.entry(), Entry::Mode(Mode::Tritanopia));
    }

    #[test]
    fn severity_is_clamped() {
        assert_eq!(state(Entry::Mode(Mode::Blur), 7.0).severity, 1.0);
        assert_eq!(state(Entry::Mode(Mode::Blur), f32::NAN).severity, 1.0);
    }
}
