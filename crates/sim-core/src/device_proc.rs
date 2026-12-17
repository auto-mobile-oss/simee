//! Which host processes belong to an iOS simulator device (#4195). A simulator's processes are host
//! processes, so two host-side answers need telling them apart: a crash report's process, and a
//! program `exec` may run from a host path.

use serde_json::Value;

/// Host directories whose programs are the host's own, built for macOS: run in the device's
/// launchd they fail in dyld (no matching platform) and leave a host crash report. `exec` resolves
/// such a path only under the device's runtime root.
const HOST_SYSTEM_DIRS: &[&str] = &["/bin/", "/sbin/", "/usr/", "/System/", "/Library/", "/private/", "/opt/", "/Applications/"];

/// Xcode's simulator platforms: what they hold (the xctest agent, platform tools) is built for the
/// simulator, though it sits under `/Applications/`.
const SIMULATOR_PLATFORMS: &[&str] =
    &["/iPhoneSimulator.platform/", "/AppleTVSimulator.platform/", "/WatchSimulator.platform/", "/XRSimulator.platform/"];

/// Whether `path` is in one of Xcode's simulator platforms ([`SIMULATOR_PLATFORMS`]).
fn in_simulator_platform(path: &str) -> bool {
    SIMULATOR_PLATFORMS.iter().any(|p| path.contains(p))
}

/// Whether `exec` may run the host file at `path` itself when the runtime root has no such file:
/// an absolute path in one of Xcode's simulator platforms or outside the host's system directories
/// (a simulator binary built on the host).
pub fn host_program_allowed(path: &str) -> bool {
    path.starts_with('/')
        && !path.split('/').any(|c| c == "..")
        && (in_simulator_platform(path) || !HOST_SYSTEM_DIRS.iter().any(|d| path.starts_with(d)))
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
/// device's data (an installed app), in a simulator runtime, or anywhere else `exec` runs a host
/// path from ([`host_program_allowed`]: Xcode's simulator platforms, a tool built on the host), not
/// in the host's system directories. A report that names no program is left out: it can't be told
/// from the host's.
pub fn report_is_device_process(text: &str, udid: &str) -> bool {
    let Some(path) = report_path(text) else { return false };
    let in_runtime = path.contains("/CoreSimulator/") || path.contains(".simruntime/") || path.contains("/RuntimeRoot/");
    (in_runtime || host_program_allowed(&path)) && text.contains(udid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "6F1C2B7E-0000-4000-8000-000000000001";
    const XCTEST: &str =
        "/Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/Library/Xcode/Agents/xctest";

    #[test]
    fn host_system_programs_are_not_run_from_the_host() {
        for p in ["/bin/sh", "/usr/bin/false", "/sbin/ping", "/System/Library/x", "/private/tmp/x"] {
            assert!(!host_program_allowed(p), "{p}");
        }
        assert!(host_program_allowed("/Users/dev/build/Tool"));
        assert!(host_program_allowed(XCTEST), "Xcode's simulator platform, under /Applications/");
        assert!(!host_program_allowed("/Applications/Xcode.app/Contents/MacOS/Xcode"));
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
    fn the_xctest_agent_and_a_host_built_simulator_tool_are_the_devices() {
        for path in [XCTEST, "/Users/dev/build/Debug-iphonesimulator/Tool"] {
            let ips = format!("{{\"app_name\":\"x\"}}\n{{\"procPath\":\"{path}\",\"env\":\"SIMULATOR_UDID={UDID}\"}}");
            assert!(report_is_device_process(&ips, UDID), "{path}");
            assert!(!report_is_device_process(&ips, "OTHER-UDID"), "{path}");
        }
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
