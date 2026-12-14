//! Which host processes belong to an iOS simulator device (#4195). A simulator's processes are host
//! processes, so two host-side answers need telling them apart: a crash report's process, and a
//! program `exec` may run from a host path.

use serde_json::Value;

/// Host directories whose programs are the host's own, built for macOS: run in the device's
/// launchd they fail in dyld (no matching platform) and leave a host crash report. `exec` resolves
/// such a path only under the device's runtime root.
const HOST_SYSTEM_DIRS: &[&str] = &["/bin/", "/sbin/", "/usr/", "/System/", "/Library/", "/private/", "/opt/", "/Applications/"];

/// Whether `exec` may run the host file at `path` itself when the runtime root has no such file:
/// an absolute path outside the host's system directories (a simulator binary built on the host).
pub fn host_program_allowed(path: &str) -> bool {
    path.starts_with('/') && !path.split('/').any(|c| c == "..") && !HOST_SYSTEM_DIRS.iter().any(|d| path.starts_with(d))
}

/// The process path a crash report names: an `.ips` report's `procPath` (its second JSON document;
/// the first line is a header) or a `.crash` report's `Path:` line.
fn report_path(text: &str) -> Option<String> {
    let procpath = text
        .split_once('\n')
        .and_then(|(_, body)| serde_json::from_str::<Value>(body.trim_start()).ok())
        .and_then(|v| v.get("procPath")?.as_str().map(str::to_owned));
    if procpath.is_some() {
        return procpath;
    }
    text.lines().take(40).find_map(|l| l.strip_prefix("Path:")).map(|p| p.trim().to_owned())
}

/// Whether the crash report `text` is of a process of the device `udid`: its program lives in the
/// device's data (an installed app) or in a simulator runtime, not on the host. A report that
/// names no program is left out: it can't be told from the host's.
pub fn report_is_device_process(text: &str, udid: &str) -> bool {
    let Some(path) = report_path(text) else { return false };
    let in_runtime = path.contains("/CoreSimulator/") || path.contains(".simruntime/") || path.contains("/RuntimeRoot/");
    in_runtime && text.contains(udid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "6F1C2B7E-0000-4000-8000-000000000001";

    #[test]
    fn host_system_programs_are_not_run_from_the_host() {
        for p in ["/bin/sh", "/usr/bin/false", "/sbin/ping", "/System/Library/x", "/private/tmp/x"] {
            assert!(!host_program_allowed(p), "{p}");
        }
        assert!(host_program_allowed("/Users/dev/build/Tool"));
        assert!(!host_program_allowed("/Users/dev/../../bin/sh"));
        assert!(!host_program_allowed("tool"));
    }

    #[test]
    fn an_ips_of_a_runtime_program_is_the_devices() {
        let ips = format!(
            "{{\"app_name\":\"Demo\"}}\n{{\"procPath\":\"/Users/a/Library/Developer/CoreSimulator/Devices/{UDID}/data/Containers/Bundle/Demo.app/Demo\"}}"
        );
        assert!(report_is_device_process(&ips, UDID));
    }

    #[test]
    fn a_host_shell_that_ran_in_the_device_environment_is_not() {
        let ips = format!("{{\"app_name\":\"sh\"}}\n{{\"procPath\":\"/bin/sh\",\"env\":\"SIMULATOR_UDID={UDID}\"}}");
        assert!(!report_is_device_process(&ips, UDID));
    }

    #[test]
    fn a_crash_file_is_read_by_its_path_line_and_other_devices_are_left_out() {
        let crash = format!("Process: Demo [1]\nPath: /x/CoreSimulator/Devices/{UDID}/data/Demo.app/Demo\n");
        assert!(report_is_device_process(&crash, UDID));
        assert!(!report_is_device_process(&crash, "OTHER-UDID"));
        assert!(!report_is_device_process("Process: sh\nPath: /bin/sh\n", UDID));
        assert!(!report_is_device_process("garbage", UDID));
    }
}
