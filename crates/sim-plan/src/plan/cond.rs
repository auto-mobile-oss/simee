//! Conditions and requirements of a plan (#4117): `when:` on a step, `requires:` on a plan.
//!
//! - `when:` holds when every key it names holds: `platform` and `formFactor` (one name or a list;
//!   the device matches any of them) against the [`DeviceFacts`] of the device the run drives, and
//!   `contains` / `notContains`, the same literal checks `expect` has, against the output of the
//!   step that ran before it on the same device. A step under a false condition is recorded
//!   `skipped` with the reason.
//! - `requires:` is `session_open`'s requirement (`platform`, `form_factor`, `sub_platform`,
//!   `hardware`, `os`); a device that doesn't satisfy it skips the plan (or, in an included plan,
//!   its steps) instead of failing it. A fact the run doesn't know never satisfies a requirement
//!   that names it.
//!
//! Pure: [`When::check`] and [`check_requirement`] read what they are given.

use serde_json::{Map, Value};
use sim_core::broker::requirement::{Hardware, OsSpec, Requirement, find_family};
use sim_core::form_factor::FormFactor;
use sim_core::platform::{AndroidOs, AppleOs, Platform, SubPlatform};

use super::{PlanError, PlanPlatform, Pos, invalid};

/// What a run knows about the device it drives. Every fact is optional; a condition or requirement
/// that names an unknown one is not met.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceFacts {
    pub platform: Option<PlanPlatform>,
    pub form_factor: Option<FormFactor>,
    /// The device type or AVD profile id, as `Hardware::Exact` names it.
    pub hardware: Option<String>,
    /// A dotted release (`18.2`, `15`).
    pub os_version: Option<String>,
    /// Android: its image's API level.
    pub api_level: Option<u64>,
}

/// A step's `when:`: every named key must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct When {
    /// The device is on one of these platforms (empty: any).
    pub platform: Vec<PlanPlatform>,
    /// The device is one of these form factors (empty: any).
    pub form_factor: Vec<FormFactor>,
    /// The previous step's output has this text.
    pub contains: Option<String>,
    /// The previous step's output does not have this text.
    pub not_contains: Option<String>,
}

/// What must hold for a step to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    When(When),
    /// An included plan's `requires:`; `file` names the plan that asked.
    Requires {
        requirement: Requirement,
        file: String,
    },
}

impl Guard {
    /// `None` when the step may run, else why it is skipped. `previous` is the output of the step
    /// that ran before it on this device (empty before any ran).
    pub fn unmet(&self, facts: &DeviceFacts, previous: &str) -> Option<String> {
        match self {
            Guard::When(w) => w.check(facts, previous).err().map(|why| format!("`when` is false: {why}")),
            Guard::Requires { requirement, file } => {
                check_requirement(requirement, facts).err().map(|why| format!("`{file}` requires {why}"))
            }
        }
    }
}

const WHEN_KEYS: &[&str] = &["platform", "formFactor", "form_factor", "contains", "notContains"];

impl When {
    /// The texts it looks for in the previous output.
    pub(super) fn texts(&self) -> impl Iterator<Item = &String> {
        self.contains.iter().chain(&self.not_contains)
    }

    /// Read a `when:` mapping.
    pub fn parse(at: Pos, v: &Value) -> Result<When, PlanError> {
        let Value::Object(o) = v else { return Err(invalid(at, "`when` is a mapping (platform, formFactor, contains, notContains)")) };
        if let Some(k) = o.keys().find(|k| !WHEN_KEYS.contains(&k.as_str())) {
            return Err(invalid(at, format!("`when` has no `{k}` key (platform, formFactor, contains, notContains)")));
        }
        if o.contains_key("formFactor") && o.contains_key("form_factor") {
            return Err(invalid(at, "`when` names `formFactor` twice (`formFactor` and `form_factor`)"));
        }
        let platform = names(at, o.get("platform"), "platform")?
            .into_iter()
            .map(|n| {
                serde_json::from_value::<PlanPlatform>(Value::String(n.clone()))
                    .map_err(|_| invalid(at, format!("`when.platform` `{n}` is android, ios, tvos, visionos or watchos")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let form_factor = names(at, o.get("formFactor").or_else(|| o.get("form_factor")), "formFactor")?
            .into_iter()
            .map(|n| {
                FormFactor::parse(&n).ok_or_else(|| {
                    let all: Vec<_> = FormFactor::ALL.iter().map(|f| f.as_str()).collect();
                    invalid(at, format!("`when.formFactor` `{n}` is one of {}", all.join(", ")))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let text = |k: &str| match o.get(k) {
            None => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(_) => Err(invalid(at, format!("`when.{k}` is a non-empty string"))),
        };
        let w = When { platform, form_factor, contains: text("contains")?, not_contains: text("notContains")? };
        if w.platform.is_empty() && w.form_factor.is_empty() && w.contains.is_none() && w.not_contains.is_none() {
            return Err(invalid(at, "`when` names a key (platform, formFactor, contains, notContains)"));
        }
        Ok(w)
    }

    /// Whether the condition holds, or the first part that does not.
    pub fn check(&self, facts: &DeviceFacts, previous: &str) -> Result<(), String> {
        if !self.platform.is_empty() {
            match facts.platform {
                None => return Err("the device's platform is unknown".into()),
                Some(p) if !self.platform.contains(&p) => {
                    let want: Vec<_> = self.platform.iter().map(|p| p.as_str()).collect();
                    return Err(format!("the device is {}, not {}", p.as_str(), want.join(" or ")));
                }
                Some(_) => {}
            }
        }
        if !self.form_factor.is_empty() {
            match facts.form_factor {
                None => return Err("the device's form factor is unknown".into()),
                Some(f) if !self.form_factor.contains(&f) => {
                    let want: Vec<_> = self.form_factor.iter().map(|f| f.as_str()).collect();
                    return Err(format!("the device is a {}, not a {}", f.as_str(), want.join(" or ")));
                }
                Some(_) => {}
            }
        }
        if let Some(want) = &self.contains
            && !previous.contains(want.as_str())
        {
            return Err(format!("the previous output does not contain `{want}`"));
        }
        if let Some(not) = &self.not_contains
            && previous.contains(not.as_str())
        {
            return Err(format!("the previous output contains `{not}`"));
        }
        Ok(())
    }
}

/// A string or a non-empty list of strings.
fn names(at: Pos, v: Option<&Value>, key: &str) -> Result<Vec<String>, PlanError> {
    let bad = || invalid(at, format!("`when.{key}` is a name or a non-empty list of names"));
    match v {
        None => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(a)) if !a.is_empty() => a.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(bad)).collect(),
        Some(_) => Err(bad()),
    }
}

/// Read a `requires:` mapping with `session_open`'s requirement model. Its keys are `session_open`'s
/// (`form_factor`, `sub_platform`); the camelCase a plan uses elsewhere is accepted too.
pub fn parse_requirement(at: Pos, v: &Value) -> Result<Requirement, PlanError> {
    let Value::Object(o) = v else { return Err(invalid(at, "`requires` is a mapping: platform, form_factor, sub_platform, hardware, os")) };
    let snake: Map<String, Value> = o
        .iter()
        .map(|(k, v)| {
            let k = match k.as_str() {
                "formFactor" => "form_factor",
                "subPlatform" => "sub_platform",
                other => other,
            };
            (k.to_string(), v.clone())
        })
        .collect();
    if snake.len() != o.len() {
        return Err(invalid(at, "`requires` names a key twice (`formFactor` and `form_factor`)"));
    }
    // A plan installs no apps and starts from no baseline: those two are session_open's, not a skip rule.
    if let Some(k) = ["apps", "state"].into_iter().find(|k| snake.contains_key(*k)) {
        return Err(invalid(at, format!("`requires.{k}` is not a condition of the device: drop it")));
    }
    Requirement::from_json(&Value::Object(snake)).map_err(|r| invalid(at, format!("`requires`: {}", r.message)))
}

/// Whether a device satisfies a requirement, or the first thing it lacks (worded to follow
/// "requires").
pub fn check_requirement(req: &Requirement, facts: &DeviceFacts) -> Result<(), String> {
    let unknown = |what: &str, want: String| format!("{want}: the device's {what} is unknown");
    let platform = facts.platform.map(family);
    match platform {
        None => return Err(unknown("platform", format!("platform {}", req.platform.as_str()))),
        Some(p) if p != req.platform => {
            return Err(format!(
                "platform {}, but the device is {}",
                req.platform.as_str(),
                facts.platform.map_or("", PlanPlatform::as_str)
            ));
        }
        Some(_) => {}
    }
    if let Some(want) = req.form_factor {
        match facts.form_factor {
            None => return Err(unknown("form factor", format!("form factor {}", want.as_str()))),
            Some(got) if got != want => return Err(format!("form factor {}, but the device is a {}", want.as_str(), got.as_str())),
            Some(_) => {}
        }
    }
    if let Some(want) = req.sub_platform {
        let (Some(p), ff) = (facts.platform, facts.form_factor) else {
            return Err(unknown("platform", "a sub-platform".into()));
        };
        match sub_platform_of(p, ff) {
            None => return Err(unknown("form factor", format!("sub-platform {}", sub_name(want)))),
            Some(got) if got != want => return Err(format!("sub-platform {}, but the device is {}", sub_name(want), sub_name(got))),
            Some(_) => {}
        }
    }
    match &req.hardware {
        None => {}
        Some(Hardware::Archetype(a)) => match facts.form_factor {
            None => return Err(unknown("form factor", format!("hardware {}", a.0.as_str()))),
            Some(got) if got != a.0 => return Err(format!("hardware {}, but the device is a {}", a.0.as_str(), got.as_str())),
            Some(_) => {}
        },
        Some(Hardware::Family(name)) => match &facts.hardware {
            None => return Err(unknown("hardware", format!("hardware family {name}"))),
            Some(got) if find_family(req.platform, got, name).is_none() => {
                return Err(format!("hardware family {name}, but the device is {got}"));
            }
            Some(_) => {}
        },
        Some(Hardware::Exact(id)) => match &facts.hardware {
            None => return Err(unknown("hardware", format!("hardware {id}"))),
            Some(got) if got != id => return Err(format!("hardware {id}, but the device is {got}")),
            Some(_) => {}
        },
    }
    if let Some(os @ (OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_))) = &req.os {
        match facts.api_level {
            None => return Err(unknown("API level", describe_os(os))),
            Some(api) if os.matches_api(api) != Some(true) => return Err(format!("{}, but the device is API {api}", describe_os(os))),
            Some(_) => {}
        }
    } else if let Some(os) = &req.os {
        match &facts.os_version {
            None => return Err(unknown("OS version", "an OS release".into())),
            Some(v) if !os.matches(v) => return Err(format!("an OS release {}, but the device runs {v}", describe_os(os))),
            Some(_) => {}
        }
    }
    Ok(())
}

fn describe_os(os: &OsSpec) -> String {
    match os {
        OsSpec::Exact(v) => format!("exactly {v}"),
        OsSpec::Major(m) => format!("{m}.x"),
        OsSpec::Minimum(v) => format!("{v} or later"),
        OsSpec::ApiLevel(n) => format!("API {n}"),
        OsSpec::ApiLevelMin(n) => format!("API {n} or higher"),
    }
}

/// The platform family of a plan platform: tvOS, watchOS and visionOS are Apple's.
fn family(p: PlanPlatform) -> Platform {
    match p {
        PlanPlatform::Android => Platform::Android,
        _ => Platform::Ios,
    }
}

/// The sub-platform a device's platform and form factor imply, when they say.
fn sub_platform_of(p: PlanPlatform, ff: Option<FormFactor>) -> Option<SubPlatform> {
    use FormFactor as F;
    Some(match p {
        PlanPlatform::Tvos => SubPlatform::Apple(AppleOs::TvOs),
        PlanPlatform::Watchos => SubPlatform::Apple(AppleOs::WatchOs),
        PlanPlatform::Visionos => SubPlatform::Apple(AppleOs::VisionOs),
        PlanPlatform::Ios => match ff? {
            F::Tablet => SubPlatform::Apple(AppleOs::IpadOs),
            F::Auto => SubPlatform::Apple(AppleOs::CarPlay),
            _ => SubPlatform::Apple(AppleOs::Ios),
        },
        PlanPlatform::Android => SubPlatform::Android(match ff? {
            F::Watch => AndroidOs::WearOs,
            F::Tv => AndroidOs::Tv,
            F::Auto => AndroidOs::Automotive,
            F::Vision => AndroidOs::Xr,
            F::Phone | F::Tablet | F::Foldable => AndroidOs::Mobile,
        }),
    })
}

fn sub_name(s: SubPlatform) -> &'static str {
    match s {
        SubPlatform::Apple(a) => a.as_str(),
        SubPlatform::Android(a) => a.as_str(),
    }
}
