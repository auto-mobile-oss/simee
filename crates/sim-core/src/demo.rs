//! The demo clip format (#3605, docs/demos.md): one `demos/<area>/<feature>.yaml` per 5-15 s,
//! self-contained, reproducible video of one feature.
//!
//! [`Clip::parse`] reads and validates a clip with line and column on a YAML error;
//! [`Clip::check`] holds the rules that need the file's place (its area and feature) and
//! `docs/benchmarks.md` (every number in a caption names one of its rows); [`catalog`] does both
//! for a set of files. Reading the files is `demo_list` in `sim-api`; rendering a clip needs the
//! recorder and is not here.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;

/// The shortest and longest a clip runs, in seconds.
pub const MIN_DURATION_S: f64 = 5.0;
pub const MAX_DURATION_S: f64 = 15.0;

/// What a clip needs of the host that renders it. A clip that needs none is synthetic: it renders
/// from the scene and the desktop alone, with no device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    Macos,
    IosSimulator,
    AndroidEmulator,
    Synthetic,
}

impl Need {
    pub fn as_str(self) -> &'static str {
        match self {
            Need::Macos => "macos",
            Need::IosSimulator => "ios-simulator",
            Need::AndroidEmulator => "android-emulator",
            Need::Synthetic => "synthetic",
        }
    }
}

/// Which side of the product a step drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    Window,
    Device,
    Scene,
}

/// A device a clip boots. Its fixture app is `<area>:fixtures`, never a user's AVD or simulator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSpec {
    /// A name the steps refer to.
    pub id: String,
    pub platform: Platform,
    #[serde(default)]
    pub form_factor: Option<String>,
    /// The OS version, `18.2` or `36`.
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    /// `<area>:fixtures` or `<area>:fixtures/<app>`.
    #[serde(default)]
    pub fixture: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    #[serde(default)]
    pub devices: Vec<DeviceSpec>,
    /// The desktop layout: a preset's name, or null for the default.
    #[serde(default)]
    pub layout: Option<String>,
    /// The 3D environment's name.
    #[serde(default)]
    pub environment: Option<String>,
    /// The starting state: free-form parameters the renderer hands to the setup.
    #[serde(default)]
    pub state: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// When it starts, in seconds from the clip's start.
    pub at_s: f64,
    pub target: Target,
    /// The step's verb: a window action, a device method, a `scene_play` step kind.
    pub action: String,
    /// The `device` entry it drives (a device step).
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub with: Value,
}

/// A moment a stitcher can match on: "money shot at 6.2 s, target: Network pane".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moment {
    pub at_s: f64,
    pub name: String,
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Camera {
    /// The default rig or preset's name.
    #[serde(default)]
    pub rig: Option<String>,
    #[serde(default)]
    pub moments: Vec<Moment>,
}

/// Clean in and out frames for the stitcher's transitions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutPoints {
    pub in_s: f64,
    pub out_s: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    /// `<area>/<feature>`, the file's place under `demos/`.
    pub feature: String,
    pub title: String,
    pub caption: String,
    /// The `docs/benchmarks.md` table row the caption's numbers come from, by its first cell's
    /// text (a link's text for `[Frame pacing](#frame-pacing)`). Required when the caption has a number.
    #[serde(default)]
    pub benchmark: Option<String>,
    pub duration_s: f64,
    #[serde(default)]
    pub setup: Setup,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub camera: Camera,
    #[serde(default)]
    pub cut_points: Option<CutPoints>,
    /// Empty means synthetic.
    #[serde(default)]
    pub needs: Vec<Need>,
}

/// A clip that doesn't parse or break a rule, with where in its file when that's known (0 when not).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DemoError {
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl fmt::Display for DemoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 { write!(f, "line {}, column {}: {}", self.line, self.column, self.message) } else { f.write_str(&self.message) }
    }
}

impl std::error::Error for DemoError {}

fn err(message: impl Into<String>) -> DemoError {
    DemoError { line: 0, column: 0, message: message.into() }
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The area and feature of `demos/<area>/<feature>.yaml` (a path under or including `demos/`).
pub fn place(path: &str) -> Option<(String, String)> {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let file = parts.pop()?.strip_suffix(".yaml")?.to_owned();
    let area = parts.pop()?.to_owned();
    (valid_name(&area) && valid_name(&file)).then_some((area, file))
}

/// Every figure in `text`, as written (`9.5`, `2.09`, `610`). Digits that follow a letter are part
/// of a name (`h264`, `x86_64`), not a figure.
pub fn numbers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev = ' ';
    let mut name = false;
    let mut flush = |cur: &mut String, name: bool| {
        let n = cur.trim_end_matches(['.', ',']).replace(',', "");
        if !n.is_empty() && !name {
            out.push(n);
        }
        cur.clear();
    };
    for c in text.chars() {
        if c.is_ascii_digit() || (!cur.is_empty() && (c == '.' || c == ',')) {
            if cur.is_empty() {
                name = prev.is_alphabetic() || prev == '_';
            }
            cur.push(c);
        } else {
            flush(&mut cur, name);
        }
        prev = c;
    }
    flush(&mut cur, name);
    out
}

/// A table cell's text with a Markdown link reduced to its text.
fn cell_text(cell: &str) -> String {
    let cell = cell.trim();
    match (cell.strip_prefix('['), cell.find("](")) {
        (Some(_), Some(end)) if cell.ends_with(')') => cell[1..end].to_owned(),
        _ => cell.to_owned(),
    }
}

/// A table row's cells: split at each `|` an escaping `\` doesn't hold.
fn cells(row: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut prev = ' ';
    for c in row.chars() {
        if c == '|' && prev != '\\' {
            out.push(String::new());
        } else if let Some(cell) = out.last_mut() {
            if c == '|' {
                cell.pop();
            }
            cell.push(c);
        }
        prev = c;
    }
    out
}

/// The numbers in the row of `docs/benchmarks.md`'s tables whose first cell is `label`: those of
/// the cells between the label and the last one (the reproduce command), dates left out. `Err`
/// says the row is missing or named twice.
pub fn row_numbers(benchmarks_md: &str, label: &str) -> Result<BTreeSet<String>, String> {
    let rows: Vec<Vec<String>> = benchmarks_md
        .lines()
        .filter(|l| l.trim_start().starts_with('|'))
        .map(|l| cells(l.trim().trim_matches('|')))
        .filter(|cells| cells.len() > 2 && cell_text(&cells[0]).eq_ignore_ascii_case(label.trim()))
        .collect();
    match rows.as_slice() {
        [] => Err(format!("benchmark `{label}` is the first cell of no row of docs/benchmarks.md")),
        [cells] => Ok(cells[1..cells.len() - 1].iter().flat_map(|c| numbers(&without_dates(c))).collect()),
        _ => Err(format!("benchmark `{label}` names {} rows of docs/benchmarks.md", rows.len())),
    }
}

/// `text` with each `YYYY-MM-DD` blanked: a date isn't a measurement.
fn without_dates(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = text.to_owned();
    for i in 0..b.len().saturating_sub(9) {
        let w = &b[i..i + 10];
        if w.iter().enumerate().all(|(k, c)| if k == 4 || k == 7 { *c == b'-' } else { c.is_ascii_digit() }) {
            out.replace_range(i..i + 10, "          ");
        }
    }
    out
}

impl Clip {
    /// Parses and validates a clip file's text.
    pub fn parse(yaml: &str) -> Result<Clip, DemoError> {
        let clip: Clip = serde_saphyr::from_str(yaml).map_err(|e| {
            let (line, column) = e.location().map_or((0, 0), |l| (l.line() as u32, l.column() as u32));
            DemoError { line, column, message: e.to_string() }
        })?;
        clip.validate()?;
        Ok(clip)
    }

    /// The rules that need only the clip.
    pub fn validate(&self) -> Result<(), DemoError> {
        let in_clip = |t: f64| t.is_finite() && (0.0..=self.duration_s).contains(&t);
        if !self.duration_s.is_finite() || !(MIN_DURATION_S..=MAX_DURATION_S).contains(&self.duration_s) {
            return Err(err(format!("duration_s is between {MIN_DURATION_S} and {MAX_DURATION_S}, not {}", self.duration_s)));
        }
        let Some((area, feature)) = self.feature.split_once('/') else {
            return Err(err("feature is `<area>/<feature>`"));
        };
        if !valid_name(area) || !valid_name(feature) {
            return Err(err("feature's area and name are lowercase letters, digits, `_` and `-`"));
        }
        if self.title.trim().is_empty() || self.caption.trim().is_empty() {
            return Err(err("a clip has a title and a caption"));
        }
        if self.steps.is_empty() {
            return Err(err("a clip has at least one step"));
        }
        let mut ids = BTreeSet::new();
        for d in &self.setup.devices {
            if !valid_name(&d.id) || !ids.insert(d.id.as_str()) {
                return Err(err(format!("device id `{}` is a unique lowercase name", d.id)));
            }
            if let Some(f) = &d.form_factor
                && let Some(ff) = crate::form_factor::FormFactor::parse(f)
            {
                crate::form_factor::Kind::new(d.platform, ff).map_err(|e| err(format!("device `{}`: {e}", d.id)))?;
            } else if d.form_factor.is_some() {
                return Err(err(format!("device `{}`: unknown form factor `{}`", d.id, d.form_factor.as_deref().unwrap_or(""))));
            }
            // Fixtures come from the area's own `fixtures`, never from a user's AVDs or simulators.
            let fixture = d.fixture.as_deref().ok_or_else(|| err(format!("device `{}` names its fixture: `{area}:fixtures`", d.id)))?;
            let ok = fixture
                .strip_prefix(area)
                .and_then(|r| r.strip_prefix(":fixtures"))
                .is_some_and(|rest| rest.is_empty() || rest.strip_prefix('/').is_some_and(valid_name));
            if !ok {
                return Err(err(format!("device `{}`: fixture `{fixture}` is `{area}:fixtures` or `{area}:fixtures/<app>`", d.id)));
            }
        }
        for (i, s) in self.steps.iter().enumerate() {
            if !in_clip(s.at_s) {
                return Err(err(format!("step {} starts at {} s, outside the clip's 0 to {} s", i + 1, s.at_s, self.duration_s)));
            }
            if s.action.trim().is_empty() {
                return Err(err(format!("step {} has no action", i + 1)));
            }
            match (&s.device, s.target) {
                (Some(d), Target::Device) if !ids.contains(d.as_str()) => {
                    return Err(err(format!("step {} drives device `{d}`, which `setup.devices` doesn't list", i + 1)));
                }
                (None, Target::Device) if self.setup.devices.len() != 1 => {
                    return Err(err(format!(
                        "step {} is a device step: name its `device` (the setup has {})",
                        i + 1,
                        self.setup.devices.len()
                    )));
                }
                (Some(_), Target::Window | Target::Scene) => {
                    return Err(err(format!("step {} is not a device step, so it names no `device`", i + 1)));
                }
                _ => {}
            }
        }
        for (a, b) in self.steps.iter().zip(self.steps.iter().skip(1)) {
            if b.at_s < a.at_s {
                return Err(err(format!("steps run in order: a step at {} s follows one at {} s", b.at_s, a.at_s)));
            }
        }
        for m in &self.camera.moments {
            if !in_clip(m.at_s) || m.name.trim().is_empty() {
                return Err(err(format!(
                    "camera moment `{}` at {} s is outside the clip's 0 to {} s or has no name",
                    m.name, m.at_s, self.duration_s
                )));
            }
        }
        if let Some(c) = self.cut_points
            && !(in_clip(c.in_s) && in_clip(c.out_s) && c.in_s < c.out_s)
        {
            return Err(err(format!(
                "cut_points in_s {} and out_s {} are inside 0 to {} s, in before out",
                c.in_s, c.out_s, self.duration_s
            )));
        }
        self.check_needs()
    }

    /// `needs` names what the devices and steps use, no more and no less; empty is synthetic.
    fn check_needs(&self) -> Result<(), DemoError> {
        let mut want = BTreeSet::new();
        for d in &self.setup.devices {
            match d.platform {
                Platform::Ios => want.extend([Need::Macos, Need::IosSimulator]),
                Platform::Android => {
                    want.insert(Need::AndroidEmulator);
                }
            }
        }
        let has: BTreeSet<Need> = self.needs.iter().copied().collect();
        if has.len() != self.needs.len() {
            return Err(err("needs lists each value once"));
        }
        if has.contains(&Need::Synthetic) && has.len() > 1 {
            return Err(err("`synthetic` stands alone: a clip that needs something else isn't synthetic"));
        }
        if want.is_empty() {
            return if has.is_empty() || has == BTreeSet::from([Need::Synthetic]) || has == BTreeSet::from([Need::Macos]) {
                Ok(())
            } else {
                Err(err("needs names a device kind, but `setup.devices` lists none"))
            };
        }
        if has != want {
            let names = |s: &BTreeSet<Need>| s.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ");
            return Err(err(format!("needs is [{}] but the devices in setup need [{}]", names(&has), names(&want))));
        }
        Ok(())
    }

    /// Each step's `action` names something real: a device step a method of the API (`is_method`),
    /// a scene step a change a `scene_play` step makes (`is_scene_step`). A window step's verb is
    /// the desktop's own and has no table here, so it is not checked.
    pub fn check_actions(&self, is_method: impl Fn(&str) -> bool, is_scene_step: impl Fn(&str) -> bool) -> Result<(), DemoError> {
        for (i, s) in self.steps.iter().enumerate() {
            let (known, what) = match s.target {
                Target::Device => (is_method(&s.action), "an API method"),
                Target::Scene => (is_scene_step(&s.action), "a scene step"),
                Target::Window => continue,
            };
            if !known {
                return Err(err(format!("step {}: action `{}` is not {what}", i + 1, s.action)));
            }
        }
        Ok(())
    }

    /// Whether the clip renders with no device.
    pub fn synthetic(&self) -> bool {
        self.setup.devices.is_empty()
    }

    /// The rules that need the file's place and `docs/benchmarks.md`: `feature` is the path's area
    /// and file name, and every number in the caption is a number in the benchmarks row the clip names.
    pub fn check(&self, path: &str, benchmarks_md: &str) -> Result<(), DemoError> {
        let (area, name) = place(path).ok_or_else(|| err(format!("`{path}` is not demos/<area>/<feature>.yaml")))?;
        if self.feature != format!("{area}/{name}") {
            return Err(err(format!("feature is `{}` but the file is demos/{area}/{name}.yaml", self.feature)));
        }
        let in_caption = numbers(&self.caption);
        let row = match &self.benchmark {
            Some(label) => Some(row_numbers(benchmarks_md, label).map_err(err)?),
            None if in_caption.is_empty() => None,
            None => return Err(err("the caption has a number: name its row of docs/benchmarks.md as `benchmark`")),
        };
        for n in in_caption {
            if !row.as_ref().is_some_and(|r| r.contains(&n)) {
                let label = self.benchmark.as_deref().unwrap_or_default();
                return Err(err(format!(
                    "the caption's number `{n}` is not in the `{label}` row of docs/benchmarks.md: measure it there first, or leave it out"
                )));
            }
        }
        Ok(())
    }
}

/// One file of the catalog: its clip, or why it isn't one.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub clip: Result<Clip, DemoError>,
}

/// Parses and checks each `(path, yaml)`, sorted by path.
pub fn catalog(files: &[(String, String)], benchmarks_md: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = files
        .iter()
        .map(|(path, yaml)| {
            let clip = Clip::parse(yaml).and_then(|c| c.check(path, benchmarks_md).map(|()| c));
            Entry { path: path.clone(), clip }
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests;
