//! Time to full display (#3789, part of #166): the app's `Fully drawn` report and whether the window
//! manager's transition is still running, as pure logic over `logcat -v epoch` and `dumpsys window`.
//!
//! An app calls `reportFullyDrawn()` when its content is ready; ActivityManager logs
//! `Fully drawn <component>: +1s234ms`, the time from the launch to that call. [`parse_am_start`]
//! (`startup.rs`) gives the time to first display; this is the later one.
//!
//! `dumpsys window`'s `SystemPerformanceHinter:` section lists a `reason=Transition` session while a
//! shell transition (such as the HOME animation) plays, so a hot launch started then is slow for
//! reasons the app doesn't control ([`transition_active`]).
//!
//! [`parse_am_start`]: crate::startup::parse_am_start

/// One `Fully drawn` line: the component, the time it took and the host time it was logged at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullyDrawn {
    /// `pkg/.Activity` as the line names it.
    pub component: String,
    /// Time from the launch to `reportFullyDrawn()`.
    pub ms: u64,
    /// The line's epoch timestamp, in milliseconds.
    pub at_ms: u64,
}

/// The `Fully drawn` lines of `package` logged at or after `since_ms` (`logcat -v epoch` output,
/// either manager tag, LF or CRLF), in log order.
pub fn reports(logcat: &str, package: &str, since_ms: u64) -> Vec<FullyDrawn> {
    logcat
        .lines()
        .filter_map(|line| {
            let (at_ms, message) = manager_line(line)?;
            if at_ms < since_ms {
                return None;
            }
            let component = component(message)?;
            if component.split('/').next() != Some(package) {
                return None;
            }
            Some(FullyDrawn { component: component.to_string(), ms: duration_ms(message)?, at_ms })
        })
        .collect()
}

/// Whether `dumpsys window`'s `SystemPerformanceHinter:` section holds a `reason=Transition`
/// session. False when the section is absent, as on images without shell transitions.
pub fn transition_active(dumpsys_window: &str) -> bool {
    let mut lines = dumpsys_window.lines().skip_while(|l| l.trim() != "SystemPerformanceHinter:").skip(1);
    lines
        .by_ref()
        .take_while(|l| l.is_empty() || l.starts_with(char::is_whitespace))
        .any(|l| l.split(|c: char| !c.is_alphanumeric() && c != '=' && c != '_').any(|w| w == "reason=Transition"))
}

/// A manager line of `logcat -v epoch`: `  1795080634.318   568  588 I ActivityTaskManager: message`.
fn manager_line(line: &str) -> Option<(u64, &str)> {
    let mut it = line.split_whitespace();
    let secs = it.next()?;
    let (pid, tid, level, tag) = (it.next()?, it.next()?, it.next()?, it.next()?);
    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !is_num(pid) || !is_num(tid) || !matches!(level, "V" | "D" | "I" | "W" | "E" | "F") {
        return None;
    }
    if !matches!(tag, "ActivityManager:" | "ActivityTaskManager:") {
        return None;
    }
    let (whole, frac) = secs.split_once('.')?;
    if !is_num(whole) || !is_num(frac) {
        return None;
    }
    let at_ms = (secs.parse::<f64>().ok()? * 1000.0).round() as u64;
    let message = line.split_once(tag)?.1.trim_start();
    Some((at_ms, message))
}

/// The component of `Fully drawn <component>[ for user N]: +...`.
fn component(message: &str) -> Option<&str> {
    let rest = message.split_once("Fully drawn")?.1;
    let rest = rest.strip_prefix(char::is_whitespace)?.trim_start();
    let end = rest.find(|c: char| c.is_whitespace() || c == ':').unwrap_or(rest.len());
    let comp = &rest[..end];
    let after = rest[end..].trim_start();
    let after = match after.strip_prefix("for user ") {
        Some(u) => u.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => after,
    };
    (!comp.is_empty() && after.starts_with(':')).then_some(comp)
}

/// The `+1s234ms`, `+457ms` or `+2s` duration in `message`, in milliseconds.
fn duration_ms(message: &str) -> Option<u64> {
    let rest = message[message.find('+')? + 1..].trim_start();
    let (n, rest) = number(rest)?;
    if let Some(rest) = rest.strip_prefix('s') {
        let secs = n.checked_mul(1000)?;
        return match number(rest) {
            Some((ms, tail)) if tail.starts_with("ms") => secs.checked_add(ms),
            _ => Some(secs),
        };
    }
    rest.starts_with("ms").then_some(n)
}

/// A leading run of digits and what follows it.
fn number(s: &str) -> Option<(u64, &str)> {
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    Some((s.get(..end)?.parse().ok()?, &s[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "dev.l18722.dbg";
    const COMPONENT: &str = "dev.l18722.dbg/dev.l18722.Main";
    const AT_MS: u64 = 1_795_080_634_318;
    const LOGCAT: &str = include_str!("../testdata/fully-drawn/logcat-fully-drawn-api35.txt");
    const IDLE: &str = include_str!("../testdata/fully-drawn/dumpsys-window-hinter-idle-tablet-api35.txt");
    const TRANSITION: &str = include_str!("../testdata/fully-drawn/dumpsys-window-hinter-transition-tablet-api35.txt");

    fn one() -> FullyDrawn {
        FullyDrawn { component: COMPONENT.into(), ms: 1781, at_ms: AT_MS }
    }

    #[test]
    fn reads_the_packages_line_and_skips_displayed_and_other_apps() {
        let other = "1795080634.318 568 588 I ActivityTaskManager: Fully drawn com.example.other/.Main: +457ms";
        assert_eq!(reports(&format!("{LOGCAT}\n{other}"), APP, 0), vec![one()]);
    }

    #[test]
    fn reads_the_pre_api_29_tag_and_user_suffix() {
        let line = "1700000000.001 1 2 I ActivityManager: Fully drawn com.a/.M for user 10: +1s950ms";
        let r = reports(line, "com.a", 0);
        assert_eq!((r[0].component.as_str(), r[0].ms, r[0].at_ms), ("com.a/.M", 1950, 1_700_000_000_001));
    }

    #[test]
    fn reads_crlf_output() {
        assert_eq!(reports(&LOGCAT.replace('\n', "\r\n"), APP, 0), vec![one()]);
    }

    #[test]
    fn drops_lines_logged_before_the_launch() {
        assert_eq!(reports(LOGCAT, APP, AT_MS), vec![one()]);
        assert!(reports(LOGCAT, APP, AT_MS + 1).is_empty());
    }

    #[test]
    fn reads_every_duration_form() {
        let at = |d: &str| reports(&format!("1.000 1 2 I ActivityManager: Fully drawn p/.A: +{d}"), "p", 0);
        assert_eq!(at("457ms")[0].ms, 457);
        assert_eq!(at("2s")[0].ms, 2000);
        assert_eq!(at("1s234ms")[0].ms, 1234);
        assert!(at("soon").is_empty());
    }

    #[test]
    fn a_package_is_matched_whole() {
        assert!(reports(LOGCAT, "dev.l18722", 0).is_empty());
    }

    #[test]
    fn the_hinter_section_says_whether_a_transition_runs() {
        assert!(transition_active(TRANSITION));
        assert!(!transition_active(IDLE));
        assert!(!transition_active("WindowManager:\n  reason=Transition\n"));
        assert!(!transition_active(""));
    }

    #[test]
    fn a_transition_after_the_section_does_not_count() {
        assert!(!transition_active("SystemPerformanceHinter:\n  Active sessions (0):\nOther:\n  reason=Transition\n"));
    }
}
