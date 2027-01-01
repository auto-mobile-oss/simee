//! Android's ANRs as `hang_watch` reads them (#184): the lines ActivityManager logs when it gives
//! up on an app (`ANR in <package> (<component>)`, then `PID:` and `Reason:`), and the main
//! thread's stack in the ART thread dump an ANR leaves, in `/data/anr` or in the DropBox `*_anr`
//! entry. Pure text in, values out.

/// One ANR ActivityManager logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogAnr {
    /// The logcat time of the `ANR in` line (`MM-DD HH:MM:SS.mmm`).
    pub at: String,
    pub package: String,
    /// The component that was in front (`com.example.app/.MainActivity`), when the line names one.
    pub component: Option<String>,
    pub pid: Option<u32>,
    /// What timed out (`Input dispatching timed out ...`, `Broadcast of Intent ...`).
    pub reason: Option<String>,
}

/// The ANRs in `logcat -v threadtime` output of the `ActivityManager` tag, oldest first. A line of
/// any other tag, or one not in that format, is skipped; the `PID:` and `Reason:` lines that
/// follow an `ANR in` line belong to it until the next one.
pub fn parse_log(text: &str) -> Vec<LogAnr> {
    let mut out: Vec<LogAnr> = Vec::new();
    for line in text.lines() {
        let Some((at, tag, msg)) = threadtime(line) else { continue };
        if tag != "ActivityManager" {
            continue;
        }
        if let Some(rest) = msg.strip_prefix("ANR in ") {
            let (package, tail) = rest.split_once(' ').unwrap_or((rest, ""));
            let component = tail.trim().strip_prefix('(').and_then(|t| t.split_once(')')).map(|(c, _)| c.to_owned());
            out.push(LogAnr { at: at.to_owned(), package: package.to_owned(), component, pid: None, reason: None });
        } else if let Some(last) = out.last_mut() {
            if let Some(pid) = msg.strip_prefix("PID: ") {
                last.pid = pid.trim().parse().ok().or(last.pid);
            } else if let Some(reason) = msg.strip_prefix("Reason: ") {
                last.reason = Some(reason.trim().to_owned());
            }
        }
    }
    out
}

/// `(time, tag, message)` of a `-v threadtime` line: `MM-DD HH:MM:SS.mmm PID TID L tag: message`.
fn threadtime(line: &str) -> Option<(&str, &str, &str)> {
    let mut words = line.split_whitespace();
    let (date, clock) = (words.next()?, words.next()?);
    let (_pid, _tid, level) = (words.next()?, words.next()?, words.next()?);
    if date.len() != 5 || !date.as_bytes()[2].eq(&b'-') || clock.len() != 12 || level.len() != 1 {
        return None;
    }
    // The tag runs to the first `:`; the message follows its one space.
    let start = line.find(&format!(" {level} "))? + 3;
    let (tag, msg) = line[start..].split_once(':')?;
    let at = &line[..date.len() + 1 + clock.len()];
    Some((at, tag.trim(), msg.strip_prefix(' ').unwrap_or(msg)))
}

/// The main thread's block in an ART thread dump: the `"main" prio=… tid=1 <state>` line and the
/// frames after it, up to the blank line. In a dump holding several processes (`----- pid N at
/// … -----` sections) it is `pid`'s section's, and `None` when `pid` has none (the first
/// section is often system_server's); with no `pid`, or no section headers, the first main thread.
/// `None` when the text has no main thread.
pub fn main_thread_stack(text: &str, pid: Option<u32>) -> Option<String> {
    let section = match pid {
        Some(p) if text.contains("----- pid ") => section_of(text, p)?,
        _ => text,
    };
    let mut lines = section.lines().skip_while(|l| !is_main_header(l));
    let first = lines.next()?;
    let mut out = vec![first.trim_end()];
    for line in lines {
        if line.trim().is_empty() || line.starts_with("----- end ") {
            break;
        }
        out.push(line.trim_end());
    }
    Some(out.join("\n"))
}

fn is_main_header(line: &str) -> bool {
    line.starts_with("\"main\" ") && line.contains("tid=1 ")
}

/// The part of `text` from `----- pid <pid> at ` to the next `----- pid ` header.
fn section_of(text: &str, pid: u32) -> Option<&str> {
    let head = format!("----- pid {pid} at ");
    let start = text.find(&head)?;
    let after = start + head.len();
    let end = text[after..].find("\n----- pid ").map_or(text.len(), |i| after + i);
    Some(&text[start..end])
}

#[cfg(test)]
mod tests;
