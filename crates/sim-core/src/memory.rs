//! An Android device's memory as emu sees it (#776): the emu process's resident memory on the
//! host, and, with `-balloon`, the virtio-balloon's size and target and the guest's own
//! statistics (free, available, total), which the balloon's stats queue carries.
//!
//! The console line ([`Report::to_line`], [`Report::parse_line`]) is how emu's console answers
//! `memory` and `memory target <MiB>` (a simee extension; the stock console has neither) to
//! `sim-android`, and so to the API's `memory` method.

/// Where the balloon is: emu started without one, a balloon the guest's driver hasn't taken
/// yet (still booting, or a kernel without `virtio_balloon`), or one the driver runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Balloon {
    /// emu was started without `-balloon`.
    None,
    /// The device is there but no driver has it running.
    Waiting,
    /// The guest's driver has the device running.
    Active,
}

impl Balloon {
    pub fn name(self) -> &'static str {
        match self {
            Balloon::None => "none",
            Balloon::Waiting => "waiting",
            Balloon::Active => "active",
        }
    }

    pub fn parse(s: &str) -> Option<Balloon> {
        [Balloon::None, Balloon::Waiting, Balloon::Active].into_iter().find(|b| b.name() == s)
    }
}

/// What emu's console `memory` reports. Byte counts throughout; `None` is unknown (the host
/// couldn't be read, or the guest hasn't sent that statistic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The emu process's resident memory on the host: guest RAM it has touched and not given
    /// back, plus the VMM and renderer.
    pub host_rss_bytes: Option<u64>,
    pub balloon: Balloon,
    /// Whether the guest's driver took free page reporting (pages it reports free go back to
    /// the host).
    pub reporting: bool,
    /// What the balloon holds now (the driver's `actual`).
    pub balloon_bytes: u64,
    /// What the host asked the balloon to hold.
    pub target_bytes: u64,
    /// Bytes the guest reported free since the device started.
    pub reported_bytes: u64,
    /// Bytes of host memory the balloon gave back (reported plus inflated).
    pub released_bytes: u64,
    /// The guest's `MemTotal`, `MemFree`, `MemAvailable` and page cache, from its last statistics.
    pub guest_total_bytes: Option<u64>,
    pub guest_free_bytes: Option<u64>,
    pub guest_available_bytes: Option<u64>,
    pub guest_caches_bytes: Option<u64>,
}

impl Report {
    /// A report for an emu without a balloon: only the host's side.
    pub fn without_balloon(host_rss_bytes: Option<u64>) -> Report {
        Report {
            host_rss_bytes,
            balloon: Balloon::None,
            reporting: false,
            balloon_bytes: 0,
            target_bytes: 0,
            reported_bytes: 0,
            released_bytes: 0,
            guest_total_bytes: None,
            guest_free_bytes: None,
            guest_available_bytes: None,
            guest_caches_bytes: None,
        }
    }

    /// One `key=value` line: `host_rss`, `balloon` (none, waiting or active), `reporting` (0 or
    /// 1), `balloon_bytes`, `target`, `reported`, `released`, `guest_total`, `guest_free`,
    /// `guest_available`, `guest_caches`; bytes, `-` when unknown.
    pub fn to_line(&self) -> String {
        format!(
            "host_rss={} balloon={} reporting={} balloon_bytes={} target={} reported={} released={} guest_total={} guest_free={} \
             guest_available={} guest_caches={}",
            opt(self.host_rss_bytes),
            self.balloon.name(),
            u8::from(self.reporting),
            self.balloon_bytes,
            self.target_bytes,
            self.reported_bytes,
            self.released_bytes,
            opt(self.guest_total_bytes),
            opt(self.guest_free_bytes),
            opt(self.guest_available_bytes),
            opt(self.guest_caches_bytes),
        )
    }

    /// Parses [`Report::to_line`]'s line. Unknown keys are skipped (a newer emu may add some); a
    /// missing or malformed known key is an error naming it.
    pub fn parse_line(line: &str) -> Result<Report, String> {
        let get = |key: &str| -> Result<&str, String> {
            line.split_whitespace()
                .find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
                .ok_or_else(|| format!("memory: no `{key}` in `{line}`"))
        };
        let num = |key: &str| -> Result<u64, String> {
            let v = get(key)?;
            v.parse::<u64>().map_err(|_| format!("memory: bad `{key}={v}`"))
        };
        let maybe = |key: &str| -> Result<Option<u64>, String> { if get(key)? == "-" { Ok(None) } else { num(key).map(Some) } };
        let balloon = get("balloon")?;
        Ok(Report {
            host_rss_bytes: maybe("host_rss")?,
            balloon: Balloon::parse(balloon).ok_or_else(|| format!("memory: bad `balloon={balloon}`"))?,
            reporting: num("reporting")? != 0,
            balloon_bytes: num("balloon_bytes")?,
            target_bytes: num("target")?,
            reported_bytes: num("reported")?,
            released_bytes: num("released")?,
            guest_total_bytes: maybe("guest_total")?,
            guest_free_bytes: maybe("guest_free")?,
            guest_available_bytes: maybe("guest_available")?,
            guest_caches_bytes: maybe("guest_caches")?,
        })
    }
}

fn opt(v: Option<u64>) -> String {
    v.map_or_else(|| "-".into(), |v| v.to_string())
}

/// The balloon's target is set in 4 KiB pages (virtio's `num_pages`, a 32-bit count).
pub const PAGE_BYTES: u64 = 4096;

/// The console command that asks the balloon to hold `mib` MiB (0 lets it all go).
pub fn target_command(mib: u64) -> Result<String, String> {
    target_pages(mib)?;
    Ok(format!("memory target {mib}"))
}

/// `mib` MiB in balloon pages, refused past what virtio's 32-bit page count holds.
pub fn target_pages(mib: u64) -> Result<u32, String> {
    mib.checked_mul((1 << 20) / PAGE_BYTES)
        .and_then(|p| u32::try_from(p).ok())
        .ok_or_else(|| format!("a balloon target of {mib} MiB is past the 16 TiB virtio's page count holds"))
}

/// Why a target of `mib` MiB can't go to a guest with `total` bytes of memory: the balloon would
/// take all of it. `None` when it fits, or when the guest's total isn't known yet.
pub fn target_refusal(mib: u64, total: Option<u64>) -> Option<String> {
    let total = total?;
    (mib.saturating_mul(1 << 20) >= total)
        .then(|| format!("a balloon target of {mib} MiB is all of the guest's {} MiB; give less", total >> 20))
}

/// The resident set in bytes from `/proc/<pid>/status`'s text (`VmRSS:  1234 kB`).
pub fn rss_from_proc_status(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// The resident set in bytes from `ps -o rss=`'s output (KiB).
pub fn rss_from_ps(out: &str) -> Option<u64> {
    out.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> Report {
        Report {
            host_rss_bytes: Some(1_500_000_000),
            balloon: Balloon::Active,
            reporting: true,
            balloon_bytes: 256 << 20,
            target_bytes: 256 << 20,
            reported_bytes: 3 << 30,
            released_bytes: (3 << 30) + (256 << 20),
            guest_total_bytes: Some(2 << 30),
            guest_free_bytes: Some(900 << 20),
            guest_available_bytes: Some(1200 << 20),
            guest_caches_bytes: Some(300 << 20),
        }
    }

    #[test]
    fn the_line_round_trips_with_and_without_a_balloon() {
        for r in [active(), Report::without_balloon(Some(4096)), Report::without_balloon(None)] {
            assert_eq!(Report::parse_line(&r.to_line()), Ok(r.clone()), "{}", r.to_line());
        }
        let none = Report::without_balloon(None).to_line();
        assert!(none.starts_with("host_rss=- balloon=none reporting=0 "), "{none}");
        assert!(none.ends_with("guest_caches=-"), "{none}");
    }

    #[test]
    fn parsing_skips_new_keys_and_names_bad_ones() {
        let line = format!("{} pressure=low", active().to_line());
        assert_eq!(Report::parse_line(&line), Ok(active()));
        let missing = active().to_line().replace("target=268435456 ", "");
        assert!(Report::parse_line(&missing).expect_err("no target").contains("no `target`"));
        let bad = active().to_line().replace("balloon=active", "balloon=popped");
        assert!(Report::parse_line(&bad).expect_err("bad state").contains("bad `balloon=popped`"));
        let bad = active().to_line().replace("released=", "released=x");
        assert!(Report::parse_line(&bad).expect_err("bad number").contains("bad `released="));
        // `balloon_bytes` is its own key: `balloon=` doesn't match it, nor it `balloon=`.
        assert_eq!(Report::parse_line(&active().to_line()).map(|r| r.balloon_bytes), Ok(256 << 20));
    }

    #[test]
    fn targets_are_mib_in_4k_pages_and_checked() {
        assert_eq!(target_pages(0), Ok(0));
        assert_eq!(target_pages(1), Ok(256));
        assert_eq!(target_pages(1024), Ok(262_144));
        assert!(target_pages(16 << 20).expect_err("16 TiB").contains("past the 16 TiB"));
        assert_eq!(target_command(512), Ok("memory target 512".into()));
        assert!(target_command(u64::MAX).is_err());
        assert_eq!(target_refusal(512, Some(2 << 30)), None);
        assert_eq!(target_refusal(4096, None), None, "unknown total: the guest decides");
        assert!(target_refusal(2048, Some(2 << 30)).expect("all of it").contains("all of the guest's 2048 MiB"));
    }

    #[test]
    fn rss_reads_proc_and_ps() {
        assert_eq!(rss_from_proc_status("Name:\temu\nVmPeak:\t 9 kB\nVmRSS:\t  1234 kB\nVmData: 1 kB\n"), Some(1234 * 1024));
        assert_eq!(rss_from_proc_status("Name:\temu\n"), None);
        assert_eq!(rss_from_ps("  52344\n"), Some(52344 * 1024));
        assert_eq!(rss_from_ps(""), None);
    }
}
