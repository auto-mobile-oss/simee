//! A running device's CPU, over adb, for a settle wait: one probe reads the guest's uptime,
//! whether it finished booting, and every process's accumulated CPU time from `/proc/<pid>/stat`
//! (kernel threads included), in one `adb shell` call.
//!
//! The probe's own shell and the `cat` it runs are left out, so sampling doesn't make the device
//! look busier than it is. adbd, which serves the probe, is counted: a few milliseconds a sample.
//!
//! A guest that went quiet may still not take input: an "Application Not Responding" dialog with
//! the focus (System UI's, after a boot on a starved host, #2323) takes every tap and key.
//! [`Adb::not_responding`] reads the focus once, when the CPU has settled, and [`not_ready`] says
//! why the device isn't ready. Nothing dismisses the dialog: the caller waits or answers it.

use std::time::{Duration, Instant};

use crate::apps::Adb;

/// What one probe of a running device read.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuSample {
    /// The guest's `/proc/uptime`, seconds: when the sample was taken, on the guest's clock.
    pub uptime_s: f64,
    /// `sys.boot_completed` is 1.
    pub boot_completed: bool,
    /// Every process but the probe's own.
    pub procs: Vec<ProcCpu>,
}

impl CpuSample {
    /// Whether a process of this name is running (`system_server`, `com.android.systemui`).
    pub fn running(&self, name: &str) -> bool {
        self.procs.iter().any(|p| p.name == name)
    }
}

/// One guest process's CPU so far.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcCpu {
    pub pid: i32,
    pub ppid: i32,
    /// The kernel's name for it (`comm`, at most 15 bytes).
    pub name: String,
    /// User plus system CPU time since it started, seconds.
    pub cpu_s: f64,
}

/// The probe: the shell's own pid (to leave it and its `cat` out), the guest's uptime, the boot
/// flag, then every process's stat line. A process that exits between the glob and the read is
/// skipped by `cat` (its error dropped); `true` makes that no failure.
pub const PROBE: &str = "echo @self $$; cat /proc/uptime; getprop sys.boot_completed; cat /proc/[0-9]*/stat 2>/dev/null; true";

/// Linux's `USER_HZ`, the unit of `/proc/<pid>/stat`'s CPU times: 100 on every Android ABI.
const USER_HZ: f64 = 100.0;

impl Adb {
    /// One [`PROBE`] of the device: a single `adb shell` call.
    pub fn cpu_sample(&self) -> Result<CpuSample, String> {
        let (_, out) = self.run(&["shell", PROBE], self.deadlines.query)?;
        parse_sample(&out).ok_or_else(|| crate::apps::failure("the CPU probe", &out))
    }
}

/// What an emulated CPU's `model name` starts with: simee's own (`emu_x86cpu`'s brand string), and QEMU's TCG with
/// `-cpu max`, as the stock emulator may have it and `emu` had up to v0.6.0.
const EMULATED: [&str; 2] = ["simee virtual x86-64 CPU", "QEMU TCG CPU"];

/// Whether the guest's CPU is emulated, from its first `model name` line (`/proc/cpuinfo`): only
/// simee's own CPU and QEMU's TCG name themselves so. A KVM guest runs the
/// host's model (`-cpu host`), or on a generic CPU says "QEMU Virtual CPU", which is not TCG. Nothing
/// else in cpuinfo tells an emulated CPU from KVM (`hypervisor` is set in both), so this stays narrow: a guest
/// whose line says something else counts as accelerated. `None` when there is no line (an arm64 guest).
pub fn cpu_emulated(cpuinfo: &str) -> Option<bool> {
    let model = cpuinfo.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split_once(':')).map(|(_, m)| m.trim()))?;
    Some(EMULATED.iter().any(|name| model.starts_with(name)))
}

impl Adb {
    /// Whether this device's guest runs in software mode (simee's own x86-64 CPU or QEMU's TCG), asked of the guest, not the host:
    /// `-accel off` on a KVM host is software, and a client that can't open `/dev/kvm` can still
    /// talk to a KVM guest (#4389). A guest that can't say counts as accelerated.
    pub fn software_guest(&self) -> bool {
        self.run(&["shell", "grep -m1 'model name' /proc/cpuinfo"], self.deadlines.query)
            .ok()
            .and_then(|(_, out)| cpu_emulated(&out))
            .unwrap_or(false)
    }
}

/// The process that used the most CPU between two samples, as `(name, pid, percent of one core)`:
/// what a settle wait that timed out names as the busiest. A process only in `new` counts all it
/// has used; `None` when no time passed or nothing ran.
pub fn busiest(old: &CpuSample, new: &CpuSample) -> Option<(String, i32, f64)> {
    let dt = new.uptime_s - old.uptime_s;
    if dt <= 0.0 {
        return None;
    }
    new.procs
        .iter()
        .map(|p| {
            let before = old.procs.iter().find(|o| o.pid == p.pid && o.name == p.name).map_or(0.0, |o| o.cpu_s);
            (p, (p.cpu_s - before).max(0.0))
        })
        .filter(|(_, used)| *used > 0.0)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, used)| (p.name.clone(), p.pid, 100.0 * used / dt))
}

/// The focus check: the window manager's display dump, which names the focused window
/// (`mCurrentFocus=`). Run once a wait settles, not with every [`PROBE`]: a dump costs
/// system_server CPU the probe would count.
pub const FOCUS: &str = "dumpsys window displays";

impl Adb {
    /// The process whose "Application Not Responding" dialog has the guest's focus, or None when
    /// another window (or none) has it: one [`FOCUS`] call.
    pub fn not_responding(&self) -> Result<Option<String>, String> {
        let text = self.shell(FOCUS, self.deadlines.query)?;
        Ok(sim_core::window::not_responding(&text))
    }
}

/// Why a device whose CPU settled after `settle_s` seconds isn't ready: `process`'s ANR dialog
/// has the focus.
pub fn not_ready(process: &str, settle_s: f64) -> String {
    format!(
        "device settled in {settle_s}s, but {process} isn't responding: its \"Application Not Responding\" dialog has focus and takes every tap and key; wait and settle again, or answer the dialog (Wait keeps {process} running)"
    )
}

/// [`PROBE`]'s output as a sample; `None` when it has no `@self` line or no uptime (adb printed
/// an error instead).
pub fn parse_sample(text: &str) -> Option<CpuSample> {
    let mut lines = text.lines().map(str::trim);
    let me: i32 = lines.next()?.strip_prefix("@self ")?.trim().parse().ok()?;
    let uptime_s: f64 = lines.next()?.split_whitespace().next()?.parse().ok()?;
    let boot_completed = lines.next()? == "1";
    let procs = lines.filter_map(parse_stat).filter(|p| p.pid != me && p.ppid != me).collect();
    Some(CpuSample { uptime_s, boot_completed, procs })
}

/// One `/proc/<pid>/stat` line. The name is in parentheses and may hold spaces and parentheses
/// itself, so the fields are counted from the last `)`.
fn parse_stat(line: &str) -> Option<ProcCpu> {
    let (head, rest) = line.rsplit_once(')')?;
    let (pid, name) = head.split_once(" (")?;
    // After the name: state (field 3), ppid (4), ... utime (14), stime (15).
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let num = |i: usize| fields.get(i).and_then(|f| f.parse::<u64>().ok());
    Some(ProcCpu {
        pid: pid.trim().parse().ok()?,
        ppid: fields.get(1)?.parse().ok()?,
        name: name.to_owned(),
        cpu_s: (num(11)? + num(12)?) as f64 / USER_HZ,
    })
}

/// The boot's ANR check (#2403): the window list, cut on the guest to the lines that can name an
/// "Application Not Responding" dialog ([`sim_core::window::anr_dialog`]), so one short line or
/// none crosses adb. The list, not the focus: at `sys.boot_completed` a starved boot's dialog is
/// often listed but not shown yet, the launcher still focused. `true`: grep's no-match is no failure.
pub const ANR_DIALOG: &str = "dumpsys window windows | grep -F 'Application Not Responding'; true";

/// How long a boot waits for an "isn't responding" dialog it finds on a booted device to clear
/// (#2403), at most what is left of the boot's own timeout. A starved first boot's System UI ANR
/// often clears once the boot's burst of work is over.
pub const BOOT_ANR_WAIT: Duration = Duration::from_secs(60);
/// How often a boot looks again at an "isn't responding" dialog it is waiting out.
pub const BOOT_ANR_POLL: Duration = Duration::from_secs(1);

/// A booted device's readiness past `sys.boot_completed` (#2403): `dialog` (the process of the ANR
/// dialog listed, shown or about to be: `Some(None)` for none, `None` when it couldn't be read, see
/// [`ANR_DIALOG`]) is asked once, and
/// no dialog, or no answer, is `Ok(None)`: the device is ready. A dialog is asked about again every
/// `poll` for up to `wait`: one that clears is `Ok(Some(note))` saying the boot waited it out, one
/// still up is the error saying so ([`boot_anr_up`]). Nothing dismisses the dialog.
pub fn wait_out_anr(mut dialog: impl FnMut() -> Option<Option<String>>, wait: Duration, poll: Duration) -> Result<Option<String>, String> {
    let Some(Some(mut process)) = dialog() else { return Ok(None) };
    let started = Instant::now();
    let until = crate::clock::now(crate::clock::Scope::Wait) + wait;
    loop {
        let now = crate::clock::now(crate::clock::Scope::Wait);
        if now >= until {
            crate::clock::expired();
            return Err(boot_anr_up(&process, started.elapsed().as_secs_f64()));
        }
        std::thread::sleep(poll.min(until - now));
        match dialog() {
            Some(None) => return Ok(Some(boot_anr_waited(&process, started.elapsed().as_secs_f64()))),
            Some(Some(p)) => process = p,
            None => {}
        }
    }
}

/// What an ANR dialog is called in a boot's note or error: "System UI ANR" for System UI's.
fn anr_name(process: &str) -> String {
    if process == "com.android.systemui" { "System UI ANR".to_owned() } else { format!("ANR in {process}") }
}

/// The note of a boot that waited out `process`'s ANR dialog, which cleared after `waited_s`.
pub fn boot_anr_waited(process: &str, waited_s: f64) -> String {
    format!(
        "{} after boot: waited it out; its \"isn't responding\" dialog cleared after {waited_s:.1}s (the host's CPU or disk was likely too slow for the boot)",
        anr_name(process)
    )
}

/// The error of a boot whose `process` ANR dialog was still up after waiting `waited_s`:
/// the device is running, but the dialog takes its input.
pub fn boot_anr_up(process: &str, waited_s: f64) -> String {
    format!(
        "{} after boot: the host's CPU or disk was too slow for it; its \"isn't responding\" dialog was still up after waiting {waited_s:.0}s. \
         The device is running, but the dialog takes every tap and key: answer it (Wait keeps {process} running), or shut the \
         device down and boot it with fewer others at once",
        anr_name(process)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_model_says_whether_the_guest_is_emulated() {
        assert_eq!(cpu_emulated("model name\t: QEMU TCG CPU version 2.5+\n"), Some(true));
        assert_eq!(cpu_emulated("model name\t: simee virtual x86-64 CPU\n"), Some(true));
        assert_eq!(cpu_emulated("model name\t: QEMU Virtual CPU version 2.5+\n"), Some(false), "a KVM guest on a generic CPU");
        assert_eq!(cpu_emulated("processor\t: 0\nmodel name\t: Intel(R) Xeon(R) CPU\n"), Some(false));
        assert_eq!(cpu_emulated(""), None);
        assert_eq!(cpu_emulated("Hardware\t: arm\n"), None);
    }

    /// What an API 36 guest's probe prints (trimmed): the probe's shell is 7000, its `cat` 7001.
    const PROBE_OUT: &str = "@self 7000
4217.43 15890.12
1
1 (init) S 0 1 1 0 -1 4194560 31264 1031570 213 2042 163 640 2513 2766 20 0 1 0 2 11186176 2826 18446744073709551615 1 1 0 0 0 0 0 0 0
2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 12 0 0 20 0 1 0 2 0 0 18446744073709551615 0 0 0 0 0 0 0 0 0
612 (system_server) S 310 310 0 0 -1 1077936448 512033 0 4209 0 31710 9050 0 0 18 -2 213 0 1034 0 0
900 (ndroid.systemui) S 310 310 0 0 -1 1077936448 9 0 0 0 1200 300 0 0 20 0 50 0 1100 0 0
950 (weird ) name)) S 1 950 0 0 -1 0 0 0 0 0 7 3 0 0 20 0 1 0 1200 0 0
7000 (sh) S 206 7000 0 0 -1 4194560 300 0 0 0 1 1 0 0 20 0 1 0 421743 0 0
7001 (cat) R 7000 7000 0 0 -1 4194560 120 0 0 0 0 1 0 0 20 0 1 0 421744 0 0
";

    #[test]
    fn a_probe_reads_uptime_the_boot_flag_and_each_processes_cpu() {
        let s = parse_sample(PROBE_OUT).expect("sample");
        assert_eq!((s.uptime_s, s.boot_completed), (4217.43, true));
        let pids: Vec<i32> = s.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [1, 2, 612, 900, 950], "the probe's shell and its cat are left out");
        let server = &s.procs[2];
        assert_eq!((server.name.as_str(), server.ppid), ("system_server", 310));
        // utime 31710 + stime 9050 ticks at 100 Hz.
        assert!((server.cpu_s - 407.6).abs() < 1e-9, "{}", server.cpu_s);
        assert!(s.running("system_server") && !s.running("SpringBoard"));
    }

    #[test]
    fn the_busiest_process_is_the_one_that_used_the_most_cpu_between_two_samples() {
        let at = |uptime_s: f64, a: f64, b: f64| CpuSample {
            uptime_s,
            boot_completed: true,
            procs: vec![
                ProcCpu { pid: 1, ppid: 0, name: "init".into(), cpu_s: 10.0 },
                ProcCpu { pid: 612, ppid: 1, name: "system_server".into(), cpu_s: a },
                ProcCpu { pid: 700, ppid: 1, name: "dex2oat".into(), cpu_s: b },
            ],
        };
        let (name, pid, pct) = busiest(&at(100.0, 50.0, 5.0), &at(110.0, 52.0, 9.0)).expect("busy");
        assert_eq!((name.as_str(), pid), ("dex2oat", 700));
        assert!((pct - 40.0).abs() < 1e-9, "{pct}");
        assert_eq!(busiest(&at(100.0, 50.0, 5.0), &at(100.0, 52.0, 9.0)), None, "no time passed");
        assert_eq!(busiest(&at(100.0, 50.0, 5.0), &at(110.0, 50.0, 5.0)), None, "nothing ran");
    }

    #[test]
    fn a_name_with_spaces_and_parentheses_is_read_from_the_last_one() {
        let s = parse_sample(PROBE_OUT).expect("sample");
        let weird = s.procs.iter().find(|p| p.pid == 950).expect("950");
        assert_eq!((weird.name.as_str(), weird.ppid), ("weird ) name)", 1));
        assert!((weird.cpu_s - 0.1).abs() < 1e-9);
    }

    #[test]
    fn a_device_that_is_not_ready_says_which_process_is_not_responding() {
        assert_eq!(
            not_ready("com.android.systemui", 12.3),
            "device settled in 12.3s, but com.android.systemui isn't responding: its \"Application Not Responding\" dialog has focus and takes every tap and key; wait and settle again, or answer the dialog (Wait keeps com.android.systemui running)"
        );
    }

    #[test]
    fn a_guest_still_booting_and_an_adb_error_read_as_such() {
        let booting = PROBE_OUT.replacen("\n1\n", "\n\n", 1);
        assert!(!parse_sample(&booting).expect("sample").boot_completed, "an empty sys.boot_completed");
        assert_eq!(parse_sample("adb: device offline"), None);
        assert_eq!(parse_sample("@self 1\nnot a number\n"), None);
        // A torn line (a process that exited mid-read) is skipped, not fatal.
        let torn = format!("{PROBE_OUT}8000 (gone) S 1\n");
        assert_eq!(parse_sample(&torn).expect("sample").procs.len(), 5);
    }

    #[test]
    fn a_boot_with_no_dialog_or_no_answer_is_ready_at_once() {
        let t = Instant::now();
        assert_eq!(wait_out_anr(|| Some(None), Duration::from_secs(60), Duration::from_secs(1)), Ok(None));
        assert_eq!(wait_out_anr(|| None, Duration::from_secs(60), Duration::from_secs(1)), Ok(None), "the window list unreadable");
        assert!(t.elapsed() < Duration::from_millis(500), "one look, no wait");
    }

    #[test]
    fn a_boot_waits_out_a_system_ui_anr_that_clears_and_says_so() {
        let answers = std::cell::RefCell::new(vec![Some(None), None, Some(Some("com.android.systemui".to_owned()))]);
        let dialog = || answers.borrow_mut().pop().expect("asked too often");
        let note = wait_out_anr(dialog, Duration::from_secs(5), Duration::from_millis(5)).expect("cleared").expect("a note");
        assert!(note.starts_with("System UI ANR after boot: waited it out;"), "{note}");
        assert!(answers.borrow().is_empty(), "asked until it cleared, an unreadable answer skipped");
    }

    #[test]
    fn a_boot_reports_an_anr_still_up_after_the_wait() {
        let t = Instant::now();
        let e = wait_out_anr(|| Some(Some("com.android.systemui".to_owned())), Duration::from_millis(40), Duration::from_millis(5))
            .expect_err("still up");
        assert!(t.elapsed() >= Duration::from_millis(40) && t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(e.starts_with("System UI ANR after boot: the host's CPU or disk was too slow for it;"), "{e}");
        assert!(e.contains("device is running") && e.contains("Wait keeps com.android.systemui running"), "{e}");
        assert!(boot_anr_up("com.example.app", 60.0).starts_with("ANR in com.example.app after boot"));
        assert!(boot_anr_waited("com.example.app", 2.04).contains("cleared after 2.0s"));
    }
}
