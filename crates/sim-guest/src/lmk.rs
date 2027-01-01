//! Memory pressure helpers: lmkd kills in logcat, `MemAvailable`, and the payload size.
//!
//! The payload exceeds `MemAvailable` so swap runs out and lmkd kills something; a
//! caller counts [`kills`] afterwards to tell whether it did.

/// Added to `MemAvailable` so the payload outgrows it.
pub const OVERSHOOT_MB: u64 = 128;
/// The smallest payload; less available memory than this minus the overshoot is an error.
pub const MIN_MB: u64 = 256;
/// The largest payload: the most `memory_start` accepts (AutoMobile caps at 16384).
pub const MAX_MB: u64 = sim_core::fault::MEMORY_MAX_MB as u64;

/// One `lowmemorykiller: Kill` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LmkKill {
    pub process: String,
    pub pid: u32,
    pub uid: u32,
    pub oom_score_adj: i32,
    pub rss_kb: u64,
    pub swap_kb: u64,
    pub reason: String,
}

const MARKER: &str = "lowmemorykiller: Kill '";

/// Every lmkd kill line in `text`; other lines, and kill lines whose header is incomplete, are skipped.
pub fn kills(text: &str) -> Vec<LmkKill> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<LmkKill> {
    let at = line.find(MARKER)?;
    // `otherlowmemorykiller` is not lmkd.
    if line[..at].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let rest = &line[at + MARKER.len()..];
    let (process, rest) = rest.split_once("' (")?;
    if process.is_empty() || process.contains(['\'', '\r']) {
        return None;
    }
    let (pid, rest) = rest.split_once(')')?;
    let pid = pid.parse().ok()?;
    if !(rest.is_empty() || rest.starts_with([',', ' '])) {
        return None;
    }
    // The rest is best effort: a kill with a short tail still counts, with zeros.
    let uid = number_after(rest, ", uid ").unwrap_or(0);
    let oom_score_adj = number_after(rest, ", oom_score_adj ").unwrap_or(0);
    let rss_kb = number_after(rest, " to free ").unwrap_or(0);
    let swap_kb = number_after(rest, "kB rss, ").unwrap_or(0);
    let reason = rest.split_once("; reason: ").map_or("", |(_, r)| r.trim()).to_string();
    Some(LmkKill {
        process: process.to_string(),
        pid,
        uid: u32::try_from(uid).unwrap_or(0),
        oom_score_adj: i32::try_from(oom_score_adj).unwrap_or(0),
        rss_kb: u64::try_from(rss_kb).unwrap_or(0),
        swap_kb: u64::try_from(swap_kb).unwrap_or(0),
        reason,
    })
}

fn number_after(s: &str, key: &str) -> Option<i64> {
    let tail = &s[s.find(key)? + key.len()..];
    let end = tail.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && c == '-'))).map_or(tail.len(), |(i, _)| i);
    tail[..end].parse().ok()
}

/// `MemAvailable` in kB from `/proc/meminfo`.
pub fn mem_available_kb(meminfo: &str) -> Result<u64, String> {
    meminfo
        .lines()
        .find_map(|l| {
            let v = l.strip_prefix("MemAvailable:")?.trim().strip_suffix("kB")?;
            v.trim().parse().ok()
        })
        .ok_or_else(|| "could not read MemAvailable from /proc/meminfo".to_string())
}

/// The payload size in MiB: available memory plus the overshoot, capped at [`MAX_MB`].
/// Under [`MIN_MB`] there is too little memory to create pressure.
pub fn pressure_mb(avail_kb: u64) -> Result<u32, String> {
    let size = avail_kb / 1024 + OVERSHOOT_MB;
    if size < MIN_MB {
        return Err("not enough available memory to create pressure".to_string());
    }
    // MAX_MB fits u32.
    Ok(size.min(MAX_MB) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KILLS: &str = include_str!("../testdata/lmk/lmkd-kill-lines.txt");
    const MEMINFO: &str = include_str!("../testdata/lmk/meminfo.txt");

    #[test]
    fn reads_the_four_captured_kills() {
        let k = kills(KILLS);
        assert_eq!(k.len(), 4);
        assert_eq!(
            k[0],
            LmkKill {
                process: "com.android.keychain".into(),
                pid: 1796,
                uid: 1000,
                oom_score_adj: 999,
                rss_kb: 54416,
                swap_kb: 27932,
                reason: "low watermark is breached and swap is low (60048kB < 190340kB)".into(),
            }
        );
        assert_eq!(k[3].process, "com.android.managedprovisioning");
        assert_eq!(k[3].uid, 10094);
    }

    #[test]
    fn ignores_unrelated_lines() {
        let text = "ActivityManager: Killing 123:app\nlowmemorykiller: other\n\
            lowmemorykiller: Kill incomplete\notherlowmemorykiller: Kill 'pkg' (123)\n\
            lowmemorykiller: Kill 'pkg' (abc)";
        assert!(kills(text).is_empty());
        assert!(kills("").is_empty());
    }

    #[test]
    fn short_kill_line_counts_with_zeros() {
        let k = kills("I lowmemorykiller: Kill 'a.b' (7)");
        assert_eq!(k.len(), 1);
        assert_eq!((k[0].pid, k[0].rss_kb, k[0].reason.as_str()), (7, 0, ""));
    }

    #[test]
    fn captured_meminfo_sizes_the_payload() {
        assert_eq!(mem_available_kb(MEMINFO), Ok(1389112));
        assert_eq!(pressure_mb(1389112), Ok(1484));
        assert_eq!(pressure_mb(1189708), Ok(1289));
        assert_eq!(pressure_mb(1532 * 1024), Ok(1660));
        assert_eq!(pressure_mb(1583 * 1024), Ok(1711));
    }

    #[test]
    fn floor_and_cap() {
        assert_eq!(pressure_mb(128 * 1024), Ok(256));
        assert_eq!(pressure_mb(129 * 1024 - 1), Ok(256));
        assert_eq!(pressure_mb((8192 - 128) * 1024 - 1), Ok(8191));
        assert_eq!(pressure_mb((8192 - 128) * 1024), Ok(8192));
        assert_eq!(pressure_mb((8192 - 128 + 1) * 1024), Ok(8192));
        assert_eq!(pressure_mb(99_000_000), Ok(8192));
        for kb in [0, 128 * 1024 - 1] {
            assert!(pressure_mb(kb).is_err_and(|e| e.contains("not enough available memory")));
        }
    }

    #[test]
    fn mem_available_errors() {
        assert!(mem_available_kb("").is_err_and(|e| e.contains("could not read MemAvailable")));
        assert!(mem_available_kb("MemAvailable:   x kB").is_err());
        assert!(mem_available_kb("MemFree: 5 kB").is_err());
    }
}
