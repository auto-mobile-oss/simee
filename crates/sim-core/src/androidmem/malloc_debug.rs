//! What `launch {malloc_stack_logging}` on Android decides from text: whether `wrap.<package>`
//! can work on an API level, and whether logcat says malloc_debug came up in a process. The adb
//! half is `sim_android::malloc_debug`.

/// The longest a property's value may be (`PROP_VALUE_MAX` is 92, with the NUL).
pub const PROP_VALUE_MAX_LEN: usize = 91;

/// What `wrap.<package>` is set to.
pub const WRAP_VALUE: &str = "LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper";

/// `getprop` of `ro.build.version.sdk` against what `wrap.<package>` needs: an error saying what to
/// do, or `None`. `zygote_loop` is `dalvik.vm.force-java-zygote-fork-loop`'s value.
pub fn wrap_refusal(api: u32, zygote_loop: &str) -> Option<String> {
    match api {
        0..=25 => Some(format!(
            "`wrap.<package>` needs Android 8 (API 26) or later; this device is API {api}. malloc_stack_logging can't be used here"
        )),
        31 | 32 if zygote_loop.trim() != "true" => Some(format!(
            "Android 12 (API {api}) has a bug that can stop `wrap.<package>` from working, so the app would start without stacks. Run \
             `adb shell setprop dalvik.vm.force-java-zygote-fork-loop true; adb shell stop; adb shell start` (a framework restart: every \
             app on the device restarts; simee does not do it for you), wait for the device to boot, then launch again"
        )),
        _ => None,
    }
}

/// Whether a `logcat -v threadtime` listing has `malloc debug enabled` logged by `malloc_debug` from one of
/// `pids` (a line: `08-16 15:54:16.060 26947 26947 I malloc_debug: /system/bin/app_process64: malloc debug enabled`).
pub fn malloc_debug_enabled(logcat: &str, pids: &[u32]) -> bool {
    logcat.lines().any(|line| {
        let mut f = line.split_whitespace();
        let pid = f.nth(2).and_then(|p| p.parse::<u32>().ok());
        let tag = f.nth(2);
        line.contains("malloc debug enabled")
            && tag.is_some_and(|t| t.trim_end_matches(':') == "malloc_debug")
            && pid.is_some_and(|p| pids.contains(&p))
    })
}

/// The library malloc_debug loads into a process that has it on.
pub const LIBRARY: &str = "libc_malloc_debug.so";

/// Whether a `/proc/<pid>/maps` listing maps [`LIBRARY`] (a line ending in its path, as bionic loads
/// it from the runtime APEX).
pub fn maps_library(maps: &str) -> bool {
    // A library replaced on disk while mapped (an APEX update) reads `... (deleted)`.
    maps.lines().any(|l| {
        let l = l.trim_end();
        l.strip_suffix(" (deleted)").unwrap_or(l).rsplit('/').next() == Some(LIBRARY)
    })
}

/// The pids of `reads` (each with its `maps`, `None` when it could not be read) that have
/// malloc_debug on: those that map [`LIBRARY`]. A pid whose maps can't be read falls back to
/// `logcat` (`malloc debug enabled`, which bionic logs only when its options include `verbose`).
/// `logcat` is asked for only when a read failed.
pub fn pids_with_malloc_debug(reads: &[(u32, Option<String>)], logcat: impl FnOnce() -> String) -> Vec<u32> {
    let mut log = None;
    let mut logcat = Some(logcat);
    reads
        .iter()
        .filter(|(pid, maps)| match maps {
            Some(maps) => maps_library(maps),
            None => {
                let log = log.get_or_insert_with(|| logcat.take().map(|f| f()).unwrap_or_default());
                malloc_debug_enabled(log, &[*pid])
            }
        })
        .map(|(pid, _)| *pid)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_fits_a_property() {
        assert!(WRAP_VALUE.len() <= PROP_VALUE_MAX_LEN);
    }

    #[test]
    fn wrap_needs_android_8_and_android_12_needs_its_fix() {
        assert!(wrap_refusal(25, "").is_some_and(|e| e.contains("API 26")));
        assert_eq!(wrap_refusal(26, ""), None);
        assert_eq!(wrap_refusal(30, ""), None);
        for api in [31, 32] {
            let e = wrap_refusal(api, "").expect("android 12");
            assert!(e.contains("dalvik.vm.force-java-zygote-fork-loop") && e.contains("simee does not do it"), "{e}");
            assert_eq!(wrap_refusal(api, "true\n"), None);
        }
        assert_eq!(wrap_refusal(36, ""), None);
    }

    #[test]
    fn the_log_line_has_to_be_from_the_apps_own_process() {
        let log = "--------- beginning of main\n\
        08-16 15:54:16.060 26947 26947 I malloc_debug: /system/bin/app_process64: malloc debug enabled\n";
        assert!(malloc_debug_enabled(log, &[26947]));
        assert!(!malloc_debug_enabled(log, &[1, 2]), "another process's line");
        assert!(!malloc_debug_enabled("08-16 15:54:16.060 26947 26947 I malloc_debug: something else\n", &[26947]));
        assert!(!malloc_debug_enabled("08-16 15:54:16.060 26947 26947 I libc    : malloc debug enabled\n", &[26947]));
    }

    const MAPS: &str = "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so\n\
        7a1d000000-7a1d010000 r--p 00000000 fd:05 1235  /apex/com.android.runtime/lib64/bionic/libc_malloc_debug.so\n";

    #[test]
    fn the_library_in_the_maps_is_malloc_debug_on() {
        assert!(maps_library(MAPS));
        assert!(!maps_library("7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so\n"));
        assert!(!maps_library("7a-7b r--p 0 fd:05 1  /data/x/not_libc_malloc_debug.so.bak\n"));
        assert!(!maps_library(""));
        assert!(maps_library("7a-7b r-xp 0 fd:05 1  /apex/com.android.runtime/lib64/bionic/libc_malloc_debug.so (deleted)\n"));
    }

    #[test]
    fn each_pid_is_judged_by_its_own_maps_and_an_unreadable_one_by_the_log() {
        let plain = "7a-7b r-xp 0 fd:05 1  /apex/com.android.runtime/lib64/bionic/libc.so\n".to_owned();
        let log = "08-16 15:54:16.060 30 30 I malloc_debug: /system/bin/app_process64: malloc debug enabled\n".to_owned();
        let asked = std::cell::Cell::new(0);
        let reads = [(10, Some(MAPS.to_owned())), (20, Some(plain.clone())), (30, None), (40, None)];
        let got = pids_with_malloc_debug(&reads, || {
            asked.set(asked.get() + 1);
            log.clone()
        });
        assert_eq!(got, [10, 30], "10 maps it, 20 doesn't (its log line, if any, is ignored), 30 only the log says, 40 nothing");
        assert_eq!(asked.get(), 1, "the log is read once");
        let none = pids_with_malloc_debug(&[(10, Some(MAPS.to_owned()))], || panic!("no read failed: no log needed"));
        assert_eq!(none, [10]);
        assert!(pids_with_malloc_debug(&[(20, Some(plain))], String::new).is_empty());
    }
}
