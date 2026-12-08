//! The matrix spec of a differential run: one app, one plan, cells (a broker requirement plus the
//! variables held per cell), held settings, repeats, engines and masks.
//!
//! Written as TOML, parsed with spans so every error names its line:
//!
//! ```text
//! plan = "checkout.yaml"            # or: recording = "<id>"
//! baseline = "api36-phone"          # default: the first cell
//! repeat = 2                        # runs per cell; 2 or more measures the A/A noise floor
//! engines = ["tree", "pixels"]      # default: tree and pixels
//! max_flaky_cells = 1               # more flaky cells than this ends the run `inconclusive`
//!
//! [app]
//! android = "app-debug.apk"
//! ios = "App.app"
//!
//! [hold]
//! locale = "en-US"
//! time_zone = "UTC"
//! appearance = "light"
//! animations = "off"
//! clock = "freeze"
//! status_bar = "fixed"
//! network_mock = "mocks.json"
//!
//! [[cells]]
//! id = "api36-phone"
//! platform = "android"
//! form_factor = "phone"
//! image = "android-36/google_apis"
//!
//! [[cells]]
//! id = "api37-target"
//! platform = "android"
//! image = "android-37/google_apis"
//! compat_enable = "target_sdk:37"
//!
//! [[masks]]
//! text = '\d{1,2}:\d{2}'            # or: node = "<identifier>", or: region = [x, y, w, h]
//! cell = "api37-tablet"             # optional: every cell when absent
//! ```
//!
//! Cross-platform cells are diffed against a baseline of their own platform: the top-level
//! `baseline` when it is on that platform, else the platform's cell marked `baseline = true`, else
//! its first cell ([`Spec::baseline_for`]).

use std::collections::BTreeSet;
use std::fmt;

use regex::Regex;
use serde::Serialize;
use toml_edit::{Document, Item, Table};

use crate::form_factor::{FormFactor, Kind};
use crate::platform::Platform;

/// The most repeats a cell may ask for.
pub const MAX_REPEAT: u32 = 20;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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
    /// Marks the baseline of this cell's platform when the top-level baseline is on another one.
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
    let doc = Document::parse(text.to_string()).map_err(|e| {
        let (line, column) = e.span().map(|s| position(text, s.start)).unwrap_or((0, 0));
        SpecError { line, column, message: format!("not valid TOML: {}", e.message()) }
    })?;
    Parser { text }.spec(doc.as_table())
}

fn position(text: &str, offset: usize) -> (usize, usize) {
    let head = &text[..offset.min(text.len())];
    let line = head.matches('\n').count() + 1;
    let column = head.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, column)
}

struct Parser<'a> {
    text: &'a str,
}

type R<T> = Result<T, SpecError>;

impl Parser<'_> {
    fn err(&self, span: Option<std::ops::Range<usize>>, message: impl Into<String>) -> SpecError {
        let (line, column) = span.map(|s| position(self.text, s.start)).unwrap_or((0, 0));
        SpecError { line, column, message: message.into() }
    }

    fn at(&self, item: &Item, message: impl Into<String>) -> SpecError {
        self.err(item.span(), message)
    }

    /// Refuses a key the table doesn't define, naming the ones it does.
    fn known(&self, t: &Table, what: &str, keys: &[&str]) -> R<()> {
        for (k, item) in t.iter() {
            if !keys.contains(&k) {
                let span = t.key(k).and_then(|key| key.span()).or_else(|| item.span());
                return Err(self.err(span, format!("unknown {what} key `{k}` (known: {})", keys.join(", "))));
            }
        }
        Ok(())
    }

    fn str(&self, t: &Table, key: &str) -> R<Option<String>> {
        match t.get(key) {
            None => Ok(None),
            Some(item) => match item.as_str() {
                Some(s) if s.trim().is_empty() => Err(self.at(item, format!("`{key}` is empty"))),
                Some(s) => Ok(Some(s.to_string())),
                None => Err(self.at(item, format!("`{key}` is a string"))),
            },
        }
    }

    fn need_str(&self, t: &Table, key: &str, what: &str, whole: Option<&Item>) -> R<String> {
        self.str(t, key)?.ok_or_else(|| {
            let span = whole.and_then(|i| i.span()).or_else(|| t.span());
            self.err(span, format!("{what} needs `{key}`"))
        })
    }

    fn choice(&self, t: &Table, key: &str, allowed: &[&str]) -> R<Option<String>> {
        let Some(v) = self.str(t, key)? else { return Ok(None) };
        if allowed.contains(&v.as_str()) {
            Ok(Some(v))
        } else {
            Err(self.at(&t[key], format!("`{key}` is one of {}, not `{v}`", allowed.join(", "))))
        }
    }

    fn spec(&self, root: &Table) -> R<Spec> {
        self.known(
            root,
            "spec",
            &["app", "plan", "recording", "baseline", "cells", "hold", "repeat", "engines", "masks", "max_flaky_cells"],
        )?;

        let Some(app) = root.get("app") else {
            return Err(self.err(None, "the spec needs an `[app]` table with `android` or `ios`"));
        };
        let t = app.as_table().ok_or_else(|| self.at(app, "`app` is a table"))?;
        self.known(t, "app", &["android", "ios"])?;
        let (android_app, ios_app) = (self.str(t, "android")?, self.str(t, "ios")?);
        if android_app.is_none() && ios_app.is_none() {
            return Err(self.at(app, "`[app]` needs `android` or `ios`"));
        }

        let plan = match (self.str(root, "plan")?, self.str(root, "recording")?) {
            (Some(p), None) => PlanSource::Plan(p),
            (None, Some(r)) => PlanSource::Recording(r),
            (Some(_), Some(_)) => {
                return Err(self.at(&root["recording"], "give `plan` or `recording`, not both"));
            }
            (None, None) => return Err(self.err(None, "the spec needs `plan` or `recording`")),
        };

        let cells = self.cells(root, android_app.is_some(), ios_app.is_some())?;

        let baseline = match self.str(root, "baseline")? {
            None => cells[0].id.clone(),
            Some(b) if cells.iter().any(|c| c.id == b) => b,
            Some(b) => {
                let ids: Vec<_> = cells.iter().map(|c| c.id.as_str()).collect();
                return Err(self.at(&root["baseline"], format!("`baseline` names no cell: `{b}` (cells: {})", ids.join(", "))));
            }
        };

        let hold = self.hold(root)?;

        let repeat = match root.get("repeat") {
            None => 1,
            Some(item) => match item.as_integer() {
                Some(n) if (1..=i64::from(MAX_REPEAT)).contains(&n) => n as u32,
                _ => return Err(self.at(item, format!("`repeat` is a whole number from 1 to {MAX_REPEAT}"))),
            },
        };

        let max_flaky_cells = match root.get("max_flaky_cells") {
            None => None,
            Some(item) => match item.as_integer() {
                Some(n) if (0..=1000).contains(&n) => Some(n as u32),
                _ => return Err(self.at(item, "`max_flaky_cells` is a whole number, 0 or more")),
            },
        };

        let engines = self.engines(root)?;
        let masks = self.masks(root, &cells)?;

        Ok(Spec { android_app, ios_app, plan, baseline, cells, hold, repeat, engines, masks, max_flaky_cells })
    }

    fn cells(&self, root: &Table, has_android: bool, has_ios: bool) -> R<Vec<Cell>> {
        let Some(item) = root.get("cells") else { return Err(self.err(None, "the spec needs at least one `[[cells]]`")) };
        let arr = item.as_array_of_tables().ok_or_else(|| self.at(item, "`cells` is an array of tables, `[[cells]]`"))?;
        if arr.is_empty() {
            return Err(self.at(item, "the spec needs at least one `[[cells]]`"));
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for t in arr.iter() {
            self.known(t, "cell", &["id", "platform", "form_factor", "image", "runtime", "compat_enable", "baseline"])?;
            let id = self.need_str(t, "id", "a cell", None)?;
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')) {
                return Err(self.at(&t["id"], format!("cell id `{id}` is lowercase letters, digits, `-`, `_` and `.`")));
            }
            if !seen.insert(id.clone()) {
                return Err(self.at(&t["id"], format!("cell id `{id}` is used twice")));
            }
            let platform_name = self.need_str(t, "platform", &format!("cell `{id}`"), None)?;
            let platform = Platform::parse(&platform_name)
                .ok_or_else(|| self.at(&t["platform"], format!("`platform` is android or ios, not `{platform_name}`")))?;
            let form_factor = match self.str(t, "form_factor")? {
                None => FormFactor::Phone,
                Some(f) => FormFactor::parse(&f).ok_or_else(|| {
                    let all: Vec<_> = FormFactor::ALL.iter().map(|f| f.as_str()).collect();
                    self.at(&t["form_factor"], format!("`form_factor` is one of {}, not `{f}`", all.join(", ")))
                })?,
            };
            Kind::new(platform, form_factor).map_err(|e| self.at(&t["form_factor"], e.to_string()))?;

            let (image, runtime) = (self.str(t, "image")?, self.str(t, "runtime")?);
            match platform {
                Platform::Android => {
                    if let Some(r) = t.get("runtime") {
                        return Err(self.at(r, format!("cell `{id}` is Android: it names an `image`, not a `runtime`")));
                    }
                    if image.is_none() {
                        return Err(self.err(t.span(), format!("Android cell `{id}` needs `image`")));
                    }
                    if !has_android {
                        return Err(self.at(&t["platform"], format!("cell `{id}` is Android but `[app]` has no `android`")));
                    }
                }
                Platform::Ios => {
                    if let Some(i) = t.get("image") {
                        return Err(self.at(i, format!("cell `{id}` is iOS: it names a `runtime`, not an `image`")));
                    }
                    if runtime.is_none() {
                        return Err(self.err(t.span(), format!("iOS cell `{id}` needs `runtime`")));
                    }
                    if !has_ios {
                        return Err(self.at(&t["platform"], format!("cell `{id}` is iOS but `[app]` has no `ios`")));
                    }
                }
            }

            let compat_enable = self.str(t, "compat_enable")?;
            if compat_enable.is_some() && platform == Platform::Ios {
                return Err(self.at(&t["compat_enable"], "compat changes are Android's: iOS has no per-app equivalent"));
            }
            let baseline = match t.get("baseline") {
                None => false,
                Some(i) => i.as_bool().ok_or_else(|| self.at(i, "`baseline` is true or false"))?,
            };
            out.push(Cell { id, requirement: Requirement { platform, form_factor, image, runtime }, compat_enable, baseline });
        }
        // At most one marked baseline per platform.
        for p in Platform::ALL {
            let marked: Vec<_> = out.iter().filter(|c| c.baseline && c.requirement.platform == p).collect();
            if marked.len() > 1 {
                return Err(self.err(None, format!("{} cells are marked `baseline = true` for {}: pick one", marked.len(), p.label())));
            }
        }
        Ok(out)
    }

    fn hold(&self, root: &Table) -> R<Hold> {
        let Some(item) = root.get("hold") else { return Ok(Hold::default()) };
        let t = item.as_table().ok_or_else(|| self.at(item, "`hold` is a table"))?;
        self.known(t, "hold", &["locale", "time_zone", "appearance", "animations", "clock", "status_bar", "network_mock"])?;
        Ok(Hold {
            locale: self.str(t, "locale")?,
            time_zone: self.str(t, "time_zone")?,
            appearance: self.choice(t, "appearance", &["light", "dark"])?,
            animations: self.choice(t, "animations", &["on", "off"])?,
            clock: self.choice(t, "clock", &["freeze", "run"])?,
            status_bar: self.choice(t, "status_bar", &["fixed", "none"])?,
            network_mock: self.str(t, "network_mock")?,
        })
    }

    fn engines(&self, root: &Table) -> R<Vec<Engine>> {
        let Some(item) = root.get("engines") else { return Ok(vec![Engine::Tree, Engine::Pixels]) };
        let arr = item.as_array().ok_or_else(|| self.at(item, "`engines` is a list of names"))?;
        let mut out = Vec::new();
        for v in arr.iter() {
            let name = v.as_str().ok_or_else(|| self.err(v.span(), "an engine is a name"))?;
            let e = Engine::parse(name).ok_or_else(|| {
                let all: Vec<_> = Engine::ALL.iter().map(|e| e.as_str()).collect();
                self.err(v.span(), format!("unknown engine `{name}` (known: {})", all.join(", ")))
            })?;
            if out.contains(&e) {
                return Err(self.err(v.span(), format!("engine `{name}` is listed twice")));
            }
            out.push(e);
        }
        if out.is_empty() {
            return Err(self.at(item, "`engines` is empty: name at least one"));
        }
        Ok(out)
    }

    fn masks(&self, root: &Table, cells: &[Cell]) -> R<Vec<Mask>> {
        let Some(item) = root.get("masks") else { return Ok(Vec::new()) };
        let arr = item.as_array_of_tables().ok_or_else(|| self.at(item, "`masks` is an array of tables, `[[masks]]`"))?;
        let mut out = Vec::new();
        for t in arr.iter() {
            self.known(t, "mask", &["text", "node", "region", "cell"])?;
            let given: Vec<_> = ["text", "node", "region"].into_iter().filter(|k| t.contains_key(k)).collect();
            let target = match given.as_slice() {
                [] => return Err(self.err(t.span(), "a mask needs `text`, `node` or `region`")),
                [_, _, ..] => {
                    return Err(self.err(t.span(), format!("a mask is one of `text`, `node`, `region`, not {}", given.join(" and "))));
                }
                ["text"] => {
                    let p = self.str(t, "text")?.unwrap_or_default();
                    let re = Regex::new(&p).map_err(|e| {
                        let first = e.to_string().lines().last().unwrap_or("").trim().to_string();
                        self.at(&t["text"], format!("`text` is not a valid pattern: {first}"))
                    })?;
                    MaskTarget::Text(re)
                }
                ["node"] => MaskTarget::Node(self.str(t, "node")?.unwrap_or_default()),
                _ => {
                    let item = &t["region"];
                    let bad = || self.at(item, "`region` is [x, y, width, height], whole numbers, width and height above 0");
                    let a = item.as_array().ok_or_else(bad)?;
                    let n: Vec<u32> = a.iter().filter_map(|v| v.as_integer()).filter_map(|n| u32::try_from(n).ok()).collect();
                    if n.len() != 4 || a.len() != 4 || n[2] == 0 || n[3] == 0 {
                        return Err(bad());
                    }
                    MaskTarget::Region([n[0], n[1], n[2], n[3]])
                }
            };
            let cell = self.str(t, "cell")?;
            if let Some(c) = cell.as_ref().filter(|c| !cells.iter().any(|x| &x.id == *c)) {
                return Err(self.at(&t["cell"], format!("mask `cell` names no cell: `{c}`")));
            }
            out.push(Mask { target, cell });
        }
        Ok(out)
    }
}
