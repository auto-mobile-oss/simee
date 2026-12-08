//! Android's app compatibility framework (#2589): the changes `dumpsys platform_compat` lists, the
//! overrides `am compat` / `cmd platform_compat` set per package, and `target_sdk:N`, the changes a
//! target bump turns on. No I/O: `sim-api`'s `android_compat.rs` runs the commands.
//!
//! `dumpsys platform_compat` prints one line per change, `ChangeId(<id>; name=<NAME>;
//! enableSinceTargetSdk=<N>; disabled; loggingOnly; overridable; packageOverrides={pkg=true})`
//! (releases before Android 14 print `enableAfterTargetSdk=<N-1>`). Fields come and go with the
//! release, so a line is read by key and what isn't known is ignored.

use serde::Serialize;

use crate::fault::Argv;

/// One change the platform lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Change {
    pub id: u64,
    pub name: Option<String>,
    /// The target SDK from which the change is on by default (`enableSinceTargetSdk`, or
    /// `enableAfterTargetSdk` plus one), `None` when it is on or off for every target.
    pub enable_since_target_sdk: Option<u32>,
    /// Off by default for every target (`disabled`).
    pub disabled: bool,
    /// Only logged, never changes behavior (`loggingOnly`).
    pub logging_only: bool,
    pub overridable: bool,
    /// Package overrides in force: `(package, enabled)`.
    pub overrides: Vec<(String, bool)>,
}

impl Change {
    /// The override in force for `package`, if any.
    pub fn override_for(&self, package: &str) -> Option<bool> {
        self.overrides.iter().find(|(p, _)| p == package).map(|(_, on)| *on)
    }
}

/// The changes in `dumpsys platform_compat`'s output, in its order. A line that isn't a
/// `ChangeId(…)` is skipped.
pub fn parse_changes(out: &str) -> Vec<Change> {
    out.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Change> {
    let line = line.trim();
    let body = line.strip_prefix("ChangeId(")?;
    let body = body.rfind(')').map_or(body, |end| &body[..end]);
    let (overrides_at, overrides) = match body.find("packageOverrides={") {
        Some(at) => {
            let rest = &body[at + "packageOverrides={".len()..];
            let close = rest.find('}').unwrap_or(rest.len());
            (Some(at), &rest[..close])
        }
        None => (None, ""),
    };
    let head = overrides_at.map_or(body, |at| &body[..at]);
    let mut fields = head.split(';').map(str::trim).filter(|f| !f.is_empty());
    let id = fields.next()?.parse().ok()?;
    let mut change = Change { id, ..Change::default() };
    for field in fields {
        let (key, value) = field.split_once('=').map_or((field, ""), |(k, v)| (k.trim(), v.trim()));
        match key {
            "name" => change.name = Some(value.to_owned()),
            "enableSinceTargetSdk" => change.enable_since_target_sdk = value.parse().ok().filter(|n| *n > 0),
            "enableAfterTargetSdk" => change.enable_since_target_sdk = value.parse::<u32>().ok().filter(|n| *n > 0).map(|n| n + 1),
            "disabled" => change.disabled = true,
            "loggingOnly" => change.logging_only = true,
            "overridable" => change.overridable = true,
            _ => {}
        }
    }
    change.overrides = overrides
        .split(',')
        .filter_map(|pair| {
            let (package, on) = pair.split_once('=')?;
            Some((package.trim().to_owned(), on.trim() == "true"))
        })
        .filter(|(package, _)| !package.is_empty())
        .collect();
    Some(change)
}

/// What a `change` parameter names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    /// A change id or name, as given: the platform resolves it.
    One(String),
    /// `target_sdk:N`: every change a target SDK of N turns on.
    TargetSdk(u32),
}

impl Selector {
    pub fn parse(text: &str) -> Result<Selector, String> {
        let text = text.trim();
        if let Some(n) = text.strip_prefix("target_sdk:") {
            let n = n
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("`{text}`: target_sdk needs a whole API level, as target_sdk:37"))?;
            return Ok(Selector::TargetSdk(n));
        }
        let valid = !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !valid {
            return Err(format!("change `{text}` isn't a change id or name (digits, or letters, digits and `_`), or target_sdk:N"));
        }
        Ok(Selector::One(text.to_owned()))
    }

    /// The changes in `all` this selects: for a name or id, the one that matches (none: the caller
    /// passes the text on to the platform); for a target, every change on from that target and
    /// that changes behavior (not one that is only logged or off for everyone).
    pub fn expand<'a>(&self, all: &'a [Change]) -> Vec<&'a Change> {
        match self {
            Selector::One(text) => all.iter().filter(|c| c.name.as_deref() == Some(text) || c.id.to_string() == *text).collect(),
            Selector::TargetSdk(n) => {
                all.iter().filter(|c| c.enable_since_target_sdk == Some(*n) && !c.logging_only && !c.disabled).collect()
            }
        }
    }
}

/// Which override to set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Enable,
    Disable,
    Reset,
}

impl Action {
    pub fn word(self) -> &'static str {
        match self {
            Action::Enable => "enable",
            Action::Disable => "disable",
            Action::Reset => "reset",
        }
    }
}

/// How a command reaches the framework: `am compat` is the stock tool, `cmd platform_compat` the
/// service's own shell command (`am compat` forwards to it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Am,
    Cmd,
}

fn prefix(tool: Tool) -> Argv {
    match tool {
        Tool::Am => vec!["am".into(), "compat".into()],
        Tool::Cmd => vec!["cmd".into(), "platform_compat".into()],
    }
}

/// The command that sets one change's override for `package`.
pub fn set(tool: Tool, action: Action, change: &str, package: &str) -> Argv {
    let mut argv = prefix(tool);
    argv.extend([action.word().to_owned(), change.to_owned(), package.to_owned()]);
    argv
}

/// The command that clears every override of `package`.
pub fn reset_all(tool: Tool, package: &str) -> Argv {
    let mut argv = prefix(tool);
    argv.extend(["reset-all".to_owned(), package.to_owned()]);
    argv
}

/// The command that prints every change.
pub fn dump() -> Argv {
    vec!["dumpsys".into(), "platform_compat".into()]
}

/// What a setter's output says it did, or why it didn't: `Enabled change 123 for pkg.`,
/// `Disabled …`, `Reset …` and `Reset all compat changes for pkg.` are success; anything else (an
/// unknown change, a non-debuggable app on a user build) is the platform's refusal, quoted.
pub fn setter_result(out: &str) -> Result<String, String> {
    let line = out.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let done = ["Enabled change", "Disabled change", "Reset change", "Reset all compat changes", "Removed override", "Reset all"];
    if done.iter().any(|d| line.starts_with(d)) {
        Ok(line.to_owned())
    } else if line.is_empty() {
        Err("the device printed nothing, so the override isn't known to be set".to_owned())
    } else {
        Err(line.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "\
Compat change id reporting rate limit: 20
ChangeId(135634846; name=DOWNSCALED; enableSinceTargetSdk=29)
ChangeId(143937733; name=ENFORCE_INTENTS_TO_MATCH_INTENT_FILTERS; enableSinceTargetSdk=31; overridable)
ChangeId(161252188; name=CAMERA_MIC_INDICATORS_NOT_PRESENT; disabled; overridable)
ChangeId(174042980; name=RESTRICT_STORAGE_ACCESS_FRAMEWORK; enableAfterTargetSdk=35; packageOverrides={com.example.app=false, com.other=true})
ChangeId(200000001; name=LOG_ONLY; enableSinceTargetSdk=36; loggingOnly)
ChangeId(300; enableSinceTargetSdk=36)
not a change
ChangeId(x; name=BAD)
";

    #[test]
    fn reads_each_change_by_key() {
        let all = parse_changes(DUMP);
        assert_eq!(all.len(), 6);
        assert_eq!(
            all[0],
            Change { id: 135634846, name: Some("DOWNSCALED".into()), enable_since_target_sdk: Some(29), ..Change::default() }
        );
        assert!(all[1].overridable);
        assert!(all[2].disabled && all[2].enable_since_target_sdk.is_none());
        assert_eq!(all[5].name, None);
    }

    #[test]
    fn after_target_sdk_is_one_below_since() {
        let all = parse_changes(DUMP);
        assert_eq!(all[3].enable_since_target_sdk, Some(36));
    }

    #[test]
    fn reads_package_overrides() {
        let all = parse_changes(DUMP);
        assert_eq!(all[3].override_for("com.example.app"), Some(false));
        assert_eq!(all[3].override_for("com.other"), Some(true));
        assert_eq!(all[3].override_for("com.none"), None);
        assert_eq!(all[0].override_for("com.example.app"), None);
    }

    #[test]
    fn selectors_parse() {
        assert_eq!(Selector::parse("target_sdk:37"), Ok(Selector::TargetSdk(37)));
        assert_eq!(Selector::parse(" DOWNSCALED "), Ok(Selector::One("DOWNSCALED".into())));
        assert_eq!(Selector::parse("135634846"), Ok(Selector::One("135634846".into())));
        assert!(Selector::parse("target_sdk:x").expect_err("refused").contains("whole API level"));
        assert!(Selector::parse("target_sdk:0").is_err());
        assert!(Selector::parse("a b; rm").expect_err("refused").contains("isn't a change"));
        assert!(Selector::parse("").is_err());
    }

    #[test]
    fn a_target_expands_to_the_behavior_changes_it_turns_on() {
        let all = parse_changes(DUMP);
        let ids: Vec<u64> = Selector::TargetSdk(36).expand(&all).iter().map(|c| c.id).collect();
        assert_eq!(ids, [174042980, 300], "the logging-only change is left out");
        assert!(Selector::TargetSdk(99).expand(&all).is_empty());
    }

    #[test]
    fn a_name_or_id_picks_its_change() {
        let all = parse_changes(DUMP);
        assert_eq!(Selector::One("DOWNSCALED".into()).expand(&all)[0].id, 135634846);
        assert_eq!(Selector::One("300".into()).expand(&all)[0].id, 300);
        assert!(Selector::One("NOPE".into()).expand(&all).is_empty());
    }

    #[test]
    fn commands_per_tool() {
        assert_eq!(set(Tool::Am, Action::Enable, "X", "p"), ["am", "compat", "enable", "X", "p"]);
        assert_eq!(set(Tool::Cmd, Action::Reset, "1", "p"), ["cmd", "platform_compat", "reset", "1", "p"]);
        assert_eq!(reset_all(Tool::Cmd, "p"), ["cmd", "platform_compat", "reset-all", "p"]);
        assert_eq!(dump(), ["dumpsys", "platform_compat"]);
    }

    #[test]
    fn setter_output() {
        assert_eq!(setter_result("Enabled change 1 for com.a.\n").as_deref(), Ok("Enabled change 1 for com.a."));
        assert!(setter_result("Reset all compat changes for com.a.").is_ok());
        assert_eq!(setter_result("Unknown change: X\n"), Err("Unknown change: X".into()));
        assert!(setter_result("").expect_err("refused").contains("nothing"));
    }
}
