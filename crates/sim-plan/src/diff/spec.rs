//! The matrix spec of a differential run: one app, one plan, cells (a broker requirement plus the
//! variables held per cell), held settings, repeats, engines and masks.
//!
//! Written as YAML (like plans and gym tasks), parsed with locations so every error names its line:
//!
//! ```text
//! plan: checkout.yaml               # or: recording: <id>
//! baseline: api36-phone             # default: the first cell marked `baseline: true`, else the first
//! repeat: 2                         # runs per cell; 2 or more measures the A/A noise floor
//! engines: [tree, pixels]           # default: tree and pixels
//! max_flaky_cells: 1                # more flaky cells than this ends the run `inconclusive`
//!
//! app:
//!   android: app-debug.apk
//!   ios: App.app
//!
//! hold:
//!   locale: en-US
//!   time_zone: UTC
//!   appearance: light
//!   animations: off
//!   clock: freeze
//!   status_bar: fixed
//!   network_mock: mocks.json
//!
//! cells:
//!   - id: api36-phone
//!     platform: android
//!     form_factor: phone
//!     image: android-36/google_apis
//!   - id: api37-target
//!     platform: android
//!     image: android-37/google_apis
//!     compat_enable: "target_sdk:37"
//!
//! masks:
//!   - text: '\d{1,2}:\d{2}'          # or: node: <identifier>, or: region: [x, y, w, h]
//!     cell: api37-tablet              # optional: every cell when absent
//! ```
//!
//! Cross-platform cells are diffed against a baseline of their own platform: the top-level
//! `baseline` when it is on that platform, else the platform's cell marked `baseline: true`, else
//! its first cell ([`Spec::baseline_for`]).

use std::collections::BTreeSet;
use std::fmt;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_saphyr::{Location, Spanned};

use sim_core::form_factor::{FormFactor, Kind};
use sim_core::platform::Platform;

/// The most repeats a cell may ask for.
pub const MAX_REPEAT: u32 = 20;

/// The most flaky cells a run may tolerate.
const MAX_FLAKY_CELLS: i64 = 1000;

/// A spec error: what is wrong, and where (1-based; 0 when the text has no position).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "line {}, column {}: {}", self.line, self.column, self.message)
        }
    }
}

impl std::error::Error for SpecError {}

/// A diff engine a run may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Tree,
    Pixels,
    Traffic,
    Dialogs,
    Logs,
    Timing,
}

impl Engine {
    pub const ALL: [Engine; 6] = [Engine::Tree, Engine::Pixels, Engine::Traffic, Engine::Dialogs, Engine::Logs, Engine::Timing];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Pixels => "pixels",
            Self::Traffic => "traffic",
            Self::Dialogs => "dialogs",
            Self::Logs => "logs",
            Self::Timing => "timing",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == s)
    }
}

/// What a cell asks the broker for (#2465): the image or runtime is the platform's own name for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Requirement {
    pub platform: Platform,
    pub form_factor: FormFactor,
    /// Android: `android-37/google_apis`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// iOS: `iOS-27-0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

/// One cell of the matrix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cell {
    pub id: String,
    pub requirement: Requirement,
    /// Android only: compat changes forced on for the app, `target_sdk:37` or a change name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compat_enable: Option<String>,
    /// Marks the baseline of this cell's platform when the top-level baseline is on another one
    /// (or, with no top-level `baseline`, the run's primary baseline).
    pub baseline: bool,
}

/// What a run holds fixed in every cell.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Hold {
    pub locale: Option<String>,
    pub time_zone: Option<String>,
    pub appearance: Option<String>,
    pub animations: Option<String>,
    pub clock: Option<String>,
    pub status_bar: Option<String>,
    pub network_mock: Option<String>,
}

/// Where the plan comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanSource {
    Plan(String),
    Recording(String),
}

/// What a mask hides from the diff.
#[derive(Clone, Debug)]
pub enum MaskTarget {
    /// Text matching the pattern, in trees and in the pixels of the nodes carrying it.
    Text(Regex),
    /// The node with this identifier or resource id.
    Node(String),
    /// A rectangle in the cell's pixels: x, y, width, height.
    Region([u32; 4]),
}

impl PartialEq for MaskTarget {
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            (Self::Text(a), Self::Text(b)) => a.as_str() == b.as_str(),
            (Self::Node(a), Self::Node(b)) => a == b,
            (Self::Region(a), Self::Region(b)) => a == b,
            _ => false,
        }
    }
}

/// A mask, for one cell or all of them.
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    pub target: MaskTarget,
    pub cell: Option<String>,
}

/// A validated matrix spec.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub android_app: Option<String>,
    pub ios_app: Option<String>,
    pub plan: PlanSource,
    pub baseline: String,
    pub cells: Vec<Cell>,
    pub hold: Hold,
    pub repeat: u32,
    pub engines: Vec<Engine>,
    pub masks: Vec<Mask>,
    pub max_flaky_cells: Option<u32>,
}

impl Spec {
    /// The cell `cell` is diffed against: none for a baseline itself.
    pub fn baseline_for(&self, cell: &str) -> Option<&Cell> {
        let this = self.cells.iter().find(|c| c.id == cell)?;
        let top = self.cells.iter().find(|c| c.id == self.baseline)?;
        let platform = this.requirement.platform;
        let base = if top.requirement.platform == platform {
            top
        } else {
            let on = |c: &&Cell| c.requirement.platform == platform;
            self.cells.iter().filter(on).find(|c| c.baseline).or_else(|| self.cells.iter().find(on))?
        };
        (base.id != this.id).then_some(base)
    }

    /// Whether the run can measure its own noise: an A/A diff needs two runs of a cell.
    pub fn measures_noise(&self) -> bool {
        self.repeat >= 2
    }

    /// The masks that apply to a cell.
    pub fn masks_for<'a>(&'a self, cell: &'a str) -> impl Iterator<Item = &'a Mask> + 'a {
        self.masks.iter().filter(move |m| m.cell.as_deref().is_none_or(|c| c == cell))
    }
}

/// Parses and validates a spec.
pub fn parse(text: &str) -> Result<Spec, SpecError> {
    let raw: Raw = serde_saphyr::from_str(text).map_err(|e| {
        let (line, column) = e.location().map_or((0, 0), |l| (l.line() as usize, l.column() as usize));
        SpecError { line, column, message: format!("not a valid spec: {}", strip_position(&e.to_string())) }
    })?;
    validate(raw)
}

/// An error's text without the parser's own "at line N column M" tail (the position is a field).
fn strip_position(s: &str) -> String {
    let first = s.lines().next().unwrap_or(s);
    match first.find(" at line ") {
        Some(i) => first[..i].to_string(),
        None => first.to_string(),
    }
}

type S<T> = Spanned<T>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    app: Option<S<RawApp>>,
    plan: Option<S<String>>,
    recording: Option<S<String>>,
    baseline: Option<S<String>>,
    cells: Option<S<Vec<S<RawCell>>>>,
    hold: Option<S<RawHold>>,
    repeat: Option<S<i64>>,
    engines: Option<S<Vec<S<String>>>>,
    masks: Option<Vec<S<RawMask>>>,
    max_flaky_cells: Option<S<i64>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawApp {
    android: Option<S<String>>,
    ios: Option<S<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCell {
    id: Option<S<String>>,
    platform: Option<S<String>>,
    form_factor: Option<S<String>>,
    image: Option<S<String>>,
    runtime: Option<S<String>>,
    compat_enable: Option<S<String>>,
    baseline: Option<S<bool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHold {
    locale: Option<S<String>>,
    time_zone: Option<S<String>>,
    appearance: Option<S<String>>,
    animations: Option<S<String>>,
    clock: Option<S<String>>,
    status_bar: Option<S<String>>,
    network_mock: Option<S<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMask {
    text: Option<S<String>>,
    node: Option<S<String>>,
    region: Option<S<Vec<i64>>>,
    cell: Option<S<String>>,
}

type R<T> = Result<T, SpecError>;

fn err(at: Option<&Location>, message: impl Into<String>) -> SpecError {
    let (line, column) = at.map_or((0, 0), |l| (l.line() as usize, l.column() as usize));
    SpecError { line, column, message: message.into() }
}

fn at<T>(v: &S<T>, message: impl Into<String>) -> SpecError {
    err(Some(&v.referenced), message)
}

fn str(v: &Option<S<String>>, key: &str) -> R<Option<String>> {
    match v {
        None => Ok(None),
        Some(s) if s.value.trim().is_empty() => Err(at(s, format!("`{key}` is empty"))),
        Some(s) => Ok(Some(s.value.clone())),
    }
}

fn choice(v: &Option<S<String>>, key: &str, allowed: &[&str]) -> R<Option<String>> {
    let Some(s) = str(v, key)? else { return Ok(None) };
    if allowed.contains(&s.as_str()) {
        Ok(Some(s))
    } else {
        Err(at(v.as_ref().expect("a value was read"), format!("`{key}` is one of {}, not `{s}`", allowed.join(", "))))
    }
}

fn validate(root: Raw) -> R<Spec> {
    let Some(app) = &root.app else {
        return Err(err(None, "the spec needs an `app:` mapping with `android` or `ios`"));
    };
    let (android_app, ios_app) = (str(&app.value.android, "android")?, str(&app.value.ios, "ios")?);
    if android_app.is_none() && ios_app.is_none() {
        return Err(at(app, "`app:` needs `android` or `ios`"));
    }

    let plan = match (str(&root.plan, "plan")?, str(&root.recording, "recording")?) {
        (Some(p), None) => PlanSource::Plan(p),
        (None, Some(r)) => PlanSource::Recording(r),
        (Some(_), Some(_)) => {
            return Err(at(root.recording.as_ref().expect("given"), "give `plan` or `recording`, not both"));
        }
        (None, None) => return Err(err(None, "the spec needs `plan` or `recording`")),
    };

    let cells = parse_cells(&root, android_app.is_some(), ios_app.is_some())?;

    let baseline = match str(&root.baseline, "baseline")? {
        Some(b) if cells.iter().any(|c| c.id == b) => b,
        Some(b) => {
            let ids: Vec<_> = cells.iter().map(|c| c.id.as_str()).collect();
            let m = format!("`baseline` names no cell: `{b}` (cells: {})", ids.join(", "));
            return Err(at(root.baseline.as_ref().expect("given"), m));
        }
        None => cells.iter().find(|c| c.baseline).unwrap_or(&cells[0]).id.clone(),
    };
    // A cell marked `baseline: true` on the primary baseline's platform would be ignored: say so.
    let primary = cells.iter().find(|c| c.id == baseline).expect("checked above");
    if let Some(c) = cells.iter().find(|c| c.baseline && c.id != baseline && c.requirement.platform == primary.requirement.platform) {
        let m = format!(
            "cell `{}` is marked `baseline: true`, but the baseline of {} is `{baseline}`: unmark one",
            c.id,
            primary.requirement.platform.label()
        );
        return Err(err(None, m));
    }

    let hold = parse_hold(&root)?;

    let repeat = match &root.repeat {
        None => 1,
        Some(n) if (1..=i64::from(MAX_REPEAT)).contains(&n.value) => n.value as u32,
        Some(n) => return Err(at(n, format!("`repeat` is a whole number from 1 to {MAX_REPEAT}"))),
    };

    let max_flaky_cells = match &root.max_flaky_cells {
        None => None,
        Some(n) if (0..=MAX_FLAKY_CELLS).contains(&n.value) => Some(n.value as u32),
        Some(n) => return Err(at(n, format!("`max_flaky_cells` is a whole number from 0 to {MAX_FLAKY_CELLS}"))),
    };

    let engines = parse_engines(&root)?;
    let masks = parse_masks(&root, &cells)?;

    Ok(Spec { android_app, ios_app, plan, baseline, cells, hold, repeat, engines, masks, max_flaky_cells })
}

fn parse_cells(root: &Raw, has_android: bool, has_ios: bool) -> R<Vec<Cell>> {
    let Some(list) = &root.cells else { return Err(err(None, "the spec needs at least one entry under `cells:`")) };
    if list.value.is_empty() {
        return Err(at(list, "the spec needs at least one entry under `cells:`"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in &list.value {
        let t = &entry.value;
        let Some(idv) = &t.id else { return Err(at(entry, "a cell needs `id`")) };
        let id = str(&t.id, "id")?.expect("present");
        if !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')) {
            return Err(at(idv, format!("cell id `{id}` is lowercase letters, digits, `-`, `_` and `.`")));
        }
        if !seen.insert(id.clone()) {
            return Err(at(idv, format!("cell id `{id}` is used twice")));
        }
        let Some(pv) = &t.platform else { return Err(at(entry, format!("cell `{id}` needs `platform`"))) };
        let platform = Platform::parse(&pv.value).ok_or_else(|| at(pv, format!("`platform` is android or ios, not `{}`", pv.value)))?;
        let form_factor = match (&t.form_factor, str(&t.form_factor, "form_factor")?) {
            (Some(v), Some(f)) => {
                let ff = FormFactor::parse(&f).ok_or_else(|| {
                    let all: Vec<_> = FormFactor::ALL.iter().map(|f| f.as_str()).collect();
                    at(v, format!("`form_factor` is one of {}, not `{f}`", all.join(", ")))
                })?;
                Kind::new(platform, ff).map_err(|e| at(v, e.to_string()))?;
                ff
            }
            _ => FormFactor::Phone,
        };

        let (image, runtime) = (str(&t.image, "image")?, str(&t.runtime, "runtime")?);
        match platform {
            Platform::Android => {
                if let Some(r) = &t.runtime {
                    return Err(at(r, format!("cell `{id}` is Android: it names an `image`, not a `runtime`")));
                }
                if image.is_none() {
                    return Err(at(entry, format!("Android cell `{id}` needs `image`")));
                }
                if !has_android {
                    return Err(at(pv, format!("cell `{id}` is Android but `app:` has no `android`")));
                }
            }
            Platform::Ios => {
                if let Some(i) = &t.image {
                    return Err(at(i, format!("cell `{id}` is iOS: it names a `runtime`, not an `image`")));
                }
                if runtime.is_none() {
                    return Err(at(entry, format!("iOS cell `{id}` needs `runtime`")));
                }
                if !has_ios {
                    return Err(at(pv, format!("cell `{id}` is iOS but `app:` has no `ios`")));
                }
            }
        }

        let compat_enable = str(&t.compat_enable, "compat_enable")?;
        if let (Some(c), Platform::Ios) = (&t.compat_enable, platform) {
            return Err(at(c, "compat changes are Android's: iOS has no per-app equivalent"));
        }
        let baseline = t.baseline.as_ref().is_some_and(|b| b.value);
        out.push(Cell { id, requirement: Requirement { platform, form_factor, image, runtime }, compat_enable, baseline });
    }
    // At most one marked baseline per platform.
    for p in Platform::ALL {
        let marked = out.iter().filter(|c| c.baseline && c.requirement.platform == p).count();
        if marked > 1 {
            return Err(err(None, format!("{marked} cells are marked `baseline: true` for {}: pick one", p.label())));
        }
    }
    Ok(out)
}

fn parse_hold(root: &Raw) -> R<Hold> {
    let Some(h) = &root.hold else { return Ok(Hold::default()) };
    let h = &h.value;
    Ok(Hold {
        locale: str(&h.locale, "locale")?,
        time_zone: str(&h.time_zone, "time_zone")?,
        appearance: choice(&h.appearance, "appearance", &["light", "dark"])?,
        animations: choice(&h.animations, "animations", &["on", "off"])?,
        clock: choice(&h.clock, "clock", &["freeze", "run"])?,
        status_bar: choice(&h.status_bar, "status_bar", &["fixed", "none"])?,
        network_mock: str(&h.network_mock, "network_mock")?,
    })
}

fn parse_engines(root: &Raw) -> R<Vec<Engine>> {
    let Some(list) = &root.engines else { return Ok(vec![Engine::Tree, Engine::Pixels]) };
    let mut out = Vec::new();
    for v in &list.value {
        let name = v.value.as_str();
        let e = Engine::parse(name).ok_or_else(|| {
            let all: Vec<_> = Engine::ALL.iter().map(|e| e.as_str()).collect();
            at(v, format!("unknown engine `{name}` (known: {})", all.join(", ")))
        })?;
        if out.contains(&e) {
            return Err(at(v, format!("engine `{name}` is listed twice")));
        }
        out.push(e);
    }
    if out.is_empty() {
        return Err(at(list, "`engines` is empty: name at least one"));
    }
    Ok(out)
}

fn parse_masks(root: &Raw, cells: &[Cell]) -> R<Vec<Mask>> {
    let mut out = Vec::new();
    for entry in root.masks.iter().flatten() {
        let t = &entry.value;
        let given: Vec<_> = [("text", t.text.is_some()), ("node", t.node.is_some()), ("region", t.region.is_some())]
            .into_iter()
            .filter(|(_, g)| *g)
            .map(|(k, _)| k)
            .collect();
        let target = match given.as_slice() {
            [] => return Err(at(entry, "a mask needs `text`, `node` or `region`")),
            [_, _, ..] => return Err(at(entry, format!("a mask is one of `text`, `node`, `region`, not {}", given.join(" and ")))),
            ["text"] => {
                let p = str(&t.text, "text")?.unwrap_or_default();
                let re = Regex::new(&p).map_err(|e| {
                    let first = e.to_string().lines().last().unwrap_or("").trim().to_string();
                    at(t.text.as_ref().expect("given"), format!("`text` is not a valid pattern: {first}"))
                })?;
                MaskTarget::Text(re)
            }
            ["node"] => MaskTarget::Node(str(&t.node, "node")?.unwrap_or_default()),
            _ => {
                let item = t.region.as_ref().expect("given");
                let bad = || at(item, "`region` is [x, y, width, height], whole numbers, width and height above 0");
                let n: Vec<u32> = item.value.iter().filter_map(|&n| u32::try_from(n).ok()).collect();
                if n.len() != 4 || item.value.len() != 4 || n[2] == 0 || n[3] == 0 {
                    return Err(bad());
                }
                MaskTarget::Region([n[0], n[1], n[2], n[3]])
            }
        };
        let cell = str(&t.cell, "cell")?;
        if let Some(c) = cell.as_ref().filter(|c| !cells.iter().any(|x| &x.id == *c)) {
            return Err(at(t.cell.as_ref().expect("given"), format!("mask `cell` names no cell: `{c}`")));
        }
        out.push(Mask { target, cell });
    }
    Ok(out)
}
