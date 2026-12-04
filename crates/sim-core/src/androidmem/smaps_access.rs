//! How `mem_vmmap` reaches `/proc/<pid>/smaps` (#1815): as root first (adbd root, else `su 0`),
//! then, when that is refused and the process is an app's, as the app's own uid through `run-as
//! <package>`, which a user (`google_apis_playstore`) image allows for a debuggable app. The shell
//! lines, what a failed read means and the refusal when both ways fail are here as text; the adb
//! half is `sim_android::mem`.

/// The line between `smaps` and `smaps_rollup` in one adb call.
pub const ROLLUP_MARK: &str = "@rollup";

/// The shell line that reads `pid`'s `smaps` and (where the kernel has it) `smaps_rollup` as root:
/// directly when adbd is root, else through `su 0`.
pub fn root_command(pid: i32) -> String {
    format!(
        "f=/proc/{pid}; if [ \"$(id -u)\" = 0 ]; then s=; else s='su 0'; fi; $s cat $f/smaps || exit $?; echo {ROLLUP_MARK}; \
         $s cat $f/smaps_rollup 2>/dev/null; true"
    )
}

/// The shell line that reads the same as `package`'s uid. `package` must already be checked as a
/// package name (letters, digits, `_` and dots), which needs no quoting.
pub fn run_as_command(package: &str, pid: i32) -> String {
    format!("run-as {package} sh -c 'f=/proc/{pid}; cat $f/smaps || exit $?; echo {ROLLUP_MARK}; cat $f/smaps_rollup 2>/dev/null; true'")
}

/// What one way's output says when it exited non-zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// The process is gone (`cat: /proc/<pid>/smaps: No such file or directory`).
    Gone,
    /// `run-as`: the app isn't debuggable (`run-as: package not debuggable: <package>`).
    NotDebuggable,
    /// `run-as`: no such package (`run-as: unknown package: <package>`).
    UnknownPackage,
    /// Anything else: no `su`, permission denied (another uid's process), a SELinux refusal.
    Refused,
}

/// Reads what a failed read printed.
pub fn failed(text: &str) -> Failed {
    // `run-as: couldn't stat <data dir>: No such file or directory` is the app's data directory
    // missing, not the process gone.
    if text.contains("No such file") && !text.contains("couldn't stat") {
        Failed::Gone
    } else if text.contains("not debuggable") {
        Failed::NotDebuggable
    } else if text.contains("unknown package") {
        Failed::UnknownPackage
    } else {
        Failed::Refused
    }
}

/// What to do after the root read failed with `text`, for a process of `package` (`None`: a native
/// process, which `run-as` can't reach).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterRoot<'a> {
    /// The process is gone: say so.
    Gone,
    /// Try `run-as <package>`.
    RunAs(&'a str),
    /// No other way: refuse.
    Refuse,
}

/// The step after a failed root read.
pub fn after_root<'a>(text: &str, package: Option<&'a str>) -> AfterRoot<'a> {
    match (failed(text), package) {
        (Failed::Gone, _) => AfterRoot::Gone,
        (_, Some(package)) => AfterRoot::RunAs(package),
        (_, None) => AfterRoot::Refuse,
    }
}

/// The image's own say on root: `ro.debuggable` and `ro.build.type`, empty when unread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Image<'a> {
    pub debuggable: &'a str,
    pub build_type: &'a str,
}

/// How `run-as` failed, for the refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunAsFailure<'a> {
    pub package: &'a str,
    /// Its last line of output, as `run-as` printed it.
    pub said: &'a str,
}

/// The error when every way in failed: `su` said `su_said`; `run_as` is `None` when it wasn't
/// tried (a native process). It says what the image is and what would work instead.
pub fn refusal(pid: i32, su_said: &str, image: Image<'_>, run_as: Option<RunAsFailure<'_>>) -> String {
    let unknown = |v: &str| if v.trim().is_empty() { "unknown".to_owned() } else { v.trim().to_owned() };
    let image_says = format!("this image has ro.debuggable={} (ro.build.type {})", unknown(image.debuggable), unknown(image.build_type));
    let su_said = su_said.trim().trim_start_matches("run-as: ");
    match run_as {
        None => format!(
            "reading /proc/{pid}/smaps needs root, and `su 0` failed ({su_said}); {image_says}. Another uid's /proc files are readable \
             on a google_apis (userdebug) image, not a google_apis_playstore (user) one, and pid {pid} isn't an app's process, so \
             `run-as` can't read it; `mem_meminfo` needs no root"
        ),
        Some(RunAsFailure { package, said }) => {
            let said = said.trim().trim_start_matches("run-as: ");
            let why = match failed(said) {
                Failed::NotDebuggable => format!("{package} isn't debuggable"),
                Failed::UnknownPackage => format!("{package} isn't installed"),
                Failed::Gone | Failed::Refused => format!("`run-as {package}` couldn't read it"),
            };
            format!(
                "reading /proc/{pid}/smaps needs root or a debuggable app: `su 0` failed ({su_said}) and {why} ({said}); {image_says}. \
                 Install a debuggable build of {package}, or use a google_apis (userdebug) image rather than a google_apis_playstore \
                 (user) one; `mem_meminfo` needs no root"
            )
        }
    }
}

/// One read's output split into `smaps` and, when the kernel had it, `smaps_rollup`.
pub fn split_rollup(text: &str) -> (String, Option<String>) {
    match text.split_once(&format!("\n{ROLLUP_MARK}\n")) {
        Some((smaps, rollup)) => (smaps.to_owned(), Some(rollup.to_owned()).filter(|r| !r.trim().is_empty())),
        None => (text.replace(&format!("\n{ROLLUP_MARK}"), ""), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_root_read_tries_run_as_for_an_app_only() {
        let no_su = "/system/bin/sh: su: inaccessible or not found";
        assert_eq!(after_root(no_su, Some("com.example.app")), AfterRoot::RunAs("com.example.app"));
        assert_eq!(after_root(no_su, None), AfterRoot::Refuse, "a native process has no package for run-as");
        assert_eq!(after_root("cat: /proc/9/smaps: No such file or directory", Some("com.example.app")), AfterRoot::Gone);
    }

    #[test]
    fn run_as_refusals_are_told_apart() {
        assert_eq!(failed("run-as: package not debuggable: com.example.app"), Failed::NotDebuggable);
        assert_eq!(failed("run-as: unknown package: com.example.app"), Failed::UnknownPackage);
        assert_eq!(failed("cat: /proc/4321/smaps: No such file or directory"), Failed::Gone);
        assert_eq!(failed("cat: /proc/612/smaps: Permission denied"), Failed::Refused);
        assert_eq!(failed("run-as: couldn't stat /data/user/0/com.example.app: No such file or directory"), Failed::Refused);
    }

    #[test]
    fn both_ways_failing_says_why_each_did_and_what_works() {
        let image = Image { debuggable: "0\n", build_type: "user" };
        let e = refusal(
            4321,
            "/system/bin/sh: su: inaccessible or not found",
            image,
            Some(RunAsFailure { package: "com.example.app", said: "run-as: package not debuggable: com.example.app" }),
        );
        assert!(e.contains("needs root or a debuggable app"), "{e}");
        assert!(e.contains("com.example.app isn't debuggable (package not debuggable: com.example.app)"), "{e}");
        assert!(e.contains("ro.debuggable=0 (ro.build.type user)"), "{e}");
        assert!(e.contains("google_apis (userdebug)") && e.contains("mem_meminfo"), "{e}");
        let native = refusal(612, "su: not found", Image::default(), None);
        assert!(native.contains("needs root") && native.contains("ro.debuggable=unknown"), "{native}");
        assert!(native.contains("isn't an app's process"), "{native}");
    }

    #[test]
    fn both_ways_read_the_same_files_and_the_package_is_not_quoted() {
        assert!(root_command(7).contains("cat $f/smaps || exit $?; echo @rollup; ") && root_command(7).contains("su 0"));
        let run_as = run_as_command("com.example.app", 7);
        assert_eq!(
            run_as,
            "run-as com.example.app sh -c 'f=/proc/7; cat $f/smaps || exit $?; echo @rollup; cat $f/smaps_rollup 2>/dev/null; true'"
        );
    }

    #[test]
    fn the_rollup_is_split_off_or_absent() {
        assert_eq!(split_rollup("a\nb\n@rollup\nr\n"), ("a\nb".to_owned(), Some("r\n".to_owned())));
        assert_eq!(split_rollup("a\n@rollup\n  \n"), ("a".to_owned(), None));
        assert_eq!(split_rollup("a\n@rollup"), ("a".to_owned(), None));
    }
}
