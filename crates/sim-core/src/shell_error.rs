//! What `am`, `pm` and `cmd` print when they fail, read for its cause.
//!
//! Android's shell commands exit 0 or 255 and print a header (`Exception occurred while
//! executing 'hide':`), then the exception (`java.lang.IllegalArgumentException: Unknown
//! package: x`), then the stack (`at android.os.Binder.execTransact(Binder.java:1365)`). Taking
//! the first or the last line gives the header or a frame; the cause is the exception's line.

/// Why a command's output says it failed: the exception line, else an `Error:` line, else the
/// header of an `Exception occurred` block, else a line that reads as a refusal. `None` when the
/// output reads as a success.
pub fn cause(out: &str) -> Option<String> {
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let found = |pred: &dyn Fn(&str) -> bool| lines.iter().find(|l| !is_frame(l) && pred(l)).map(|l| (*l).to_owned());
    found(&|l| is_exception(l))
        .or_else(|| found(&|l| l.starts_with("Error:") || (l.starts_with("Error ") && !l.starts_with("Error type"))))
        .or_else(|| found(&|l| l.starts_with("Exception occurred while executing")))
        .or_else(|| {
            found(&|l| {
                ["Unable", "Can't find service", "cmd: Can't find service", "No shell command implementation", "Bad ", "Invalid"]
                    .iter()
                    .any(|s| l.starts_with(s))
            })
        })
}

/// A stack frame (`at android.os.Binder.execTransact(Binder.java:1365)`, `... 3 more`): never a
/// cause on its own.
fn is_frame(line: &str) -> bool {
    line.starts_with("at ") || line.starts_with("... ") && line.ends_with(" more")
}

/// `java.lang.SecurityException: ...`, `android.os.RemoteException: ...`, `Security exception: ...`:
/// a dotted class name ending in `Exception` or `Error`, optionally followed by `: message`.
fn is_exception(line: &str) -> bool {
    let head = line.split_once(':').map_or(line, |(h, _)| h);
    if head.eq_ignore_ascii_case("Security exception") {
        return true;
    }
    head.contains('.')
        && !head.contains(' ')
        && (head.ends_with("Exception") || head.ends_with("Error"))
        && head.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '$')
}

/// `trim` on a process that is already at or past the level asked: `am send-trim-memory` refuses
/// a level that isn't higher than the one the process has, so a repeated warning "fails" though
/// the process has the warning.
pub fn trim_already_applied(out: &str) -> bool {
    out.contains("Unable to set a higher trim level than current level")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRIM_REPEAT: &str = "Exception occurred while executing 'send-trim-memory':\njava.lang.IllegalArgumentException: Unable to set a higher trim level than current level\n\tat com.android.server.am.ActivityManagerService.setProcessTrimLevel(ActivityManagerService.java:1)\n\tat android.os.Binder.execTransact(Binder.java:1365)\n";
    const NO_PACKAGE: &str = "Exception occurred while executing 'send-trim-memory':\njava.lang.IllegalArgumentException: Unknown process: dev.simee.nope\n\tat com.android.server.am.ActivityManagerShellCommand.runSendTrimMemory(ActivityManagerShellCommand.java:2)\n\tat android.os.Binder.execTransact(Binder.java:1365)\n";
    const PROTECTED: &str = "Exception occurred while executing 'broadcast':\njava.lang.SecurityException: Permission Denial: not allowed to send broadcast android.intent.action.BOOT_COMPLETED from pid=1, uid=2000\n\tat com.android.server.am.ActivityManagerService.broadcastIntentLocked(ActivityManagerService.java:3)\n";
    const HIDE: &str = "Exception occurred while executing 'hide':\njava.lang.IllegalArgumentException: Unknown package: dev.simee.nope\n\tat com.android.server.pm.PackageManagerShellCommand.runHide(PackageManagerShellCommand.java:4)\n\tat android.os.Binder.execTransact(Binder.java:1365)\n";

    #[test]
    fn the_exception_line_is_the_cause_not_the_header_or_a_frame() {
        assert_eq!(
            cause(TRIM_REPEAT).as_deref(),
            Some("java.lang.IllegalArgumentException: Unable to set a higher trim level than current level")
        );
        assert_eq!(cause(NO_PACKAGE).as_deref(), Some("java.lang.IllegalArgumentException: Unknown process: dev.simee.nope"));
        assert!(cause(PROTECTED).expect("cause").starts_with("java.lang.SecurityException: Permission Denial"));
        assert_eq!(cause(HIDE).as_deref(), Some("java.lang.IllegalArgumentException: Unknown package: dev.simee.nope"));
    }

    #[test]
    fn without_an_exception_the_error_line_or_the_header_stands() {
        assert_eq!(
            cause("Starting: Intent { }\nError type 3\nError: Activity class {a/b} does not exist.\n").as_deref(),
            Some("Error: Activity class {a/b} does not exist.")
        );
        assert_eq!(
            cause("Exception occurred while executing 'resize':\n").as_deref(),
            Some("Exception occurred while executing 'resize':")
        );
        assert_eq!(cause("cmd: Can't find service: thermalservice\n").as_deref(), Some("cmd: Can't find service: thermalservice"));
        assert_eq!(cause("Security exception: Permission Denial: x\n").as_deref(), Some("Security exception: Permission Denial: x"));
    }

    #[test]
    fn a_frame_alone_and_a_success_have_no_cause() {
        assert_eq!(cause("at android.os.Binder.execTransact(Binder.java:1365)\n... 3 more\n"), None);
        assert_eq!(cause("Broadcast completed: result=0\n"), None);
        assert_eq!(cause("Success\n"), None);
        assert_eq!(cause(""), None);
    }

    #[test]
    fn a_repeated_trim_is_recognized() {
        assert!(trim_already_applied(TRIM_REPEAT));
        assert!(!trim_already_applied(NO_PACKAGE));
    }
}
