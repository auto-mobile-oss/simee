//! `launch {malloc_stack_logging: true}` on Android: the app starts with malloc_debug's
//! `backtrace` option on, so `mem_leaks` can name where each leak was allocated.
//!
//! The per-app route of bionic's malloc_debug README: `setprop wrap.<package>
//! '"LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper"'` before the app's zygote fork, which reads
//! the property for the new process's name. Never `libc.debug.malloc.options`: set without
//! `libc.debug.malloc.program` it turns malloc_debug on in every process. Setting a `wrap.*`
//! property needs root (adbd root or `su 0`: a userdebug image, e.g. `google_apis`).
//!
//! The property outlives the launch (it stays until a reboot, so every later start of the app,
//! after a crash or a swipe-away, would be slowed too), so it is cleared as soon as `launch`
//! returns, whatever it returned. A process that restarts on its own afterwards runs without
//! backtraces; `launch` again to get them.
//!
//! What the property needs: Android 8 (API 26) or later; on Android 12 and 12L (API 31, 32) a bug
//! can stop it working, unless `dalvik.vm.force-java-zygote-fork-loop` is true (set and the
//! framework restarted: every app restarts, so the caller does it, not simee).

use crate::apps::{Adb, Launched, failure, package_name};
use sim_trace::androidmem::malloc_debug::{WRAP_VALUE, pids_with_malloc_debug, wrap_refusal};

/// What `launch` started and whether malloc_debug came up in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktraceLaunch {
    pub launched: Launched,
    /// Whether one of the app's processes maps `libc_malloc_debug.so` (or, for one whose maps can't
    /// be read, logs `malloc debug enabled`). `false` means the property was set but nothing confirmed it took (the app may have crashed or its process
    /// was not the one that logged it): the report will not have stacks.
    pub verified: bool,
}

/// A property's value as `getprop` printed it: the output less its line ending, nothing else, so a
/// value's own leading or trailing spaces survive.
fn getprop_value(output: &str) -> &str {
    let output = output.strip_suffix('\n').unwrap_or(output);
    output.strip_suffix('\r').unwrap_or(output)
}

impl Adb {
    /// [`Adb::launch`] (always a restart: the property is read at process start) with malloc_debug's
    /// backtraces on in the app. Refuses, saying why and what to use instead, without root or where
    /// `wrap.<package>` can't work; clears the property afterwards.
    pub fn launch_with_backtraces(&self, package: &str) -> Result<BacktraceLaunch, String> {
        let package = package_name(package)?;
        let api = self.api_level()?;
        let zygote_loop = self.shell("getprop dalvik.vm.force-java-zygote-fork-loop", self.deadlines.query).unwrap_or_default();
        if let Some(why) = wrap_refusal(api, &zygote_loop) {
            return Err(why);
        }
        let property = format!("wrap.{package}");
        // Whatever was there (a developer's own wrap) comes back after the launch, verbatim; our own
        // value, left by a launch that died, is not worth restoring. A value that can't be read
        // can't be put back, so nothing is set.
        let previous = self.shell(&format!("getprop {property}"), self.deadlines.query).map_err(|e| {
            format!(
                "reading {property} failed, so malloc_stack_logging set nothing (it couldn't put the current value back afterwards): {e}"
            )
        })?;
        let previous = getprop_value(&previous);
        let previous = if previous == WRAP_VALUE { String::new() } else { previous.to_owned() };
        self.set_wrap(&property, WRAP_VALUE)?;
        let launched = self.launch(package, true);
        // Whatever launch did, the property doesn't stay behind.
        let restored = self.set_wrap(&property, &previous);
        let launched = launched?;
        restored
            .map_err(|e| format!("{package} started, but resetting {property} failed, so its later starts keep malloc_debug on: {e}"))?;
        let verified = self.backtraces_enabled(package);
        Ok(BacktraceLaunch { launched, verified })
    }

    /// A `wrap.<package>` that is exactly what [`launch_with_backtraces`](Adb::launch_with_backtraces)
    /// sets, left by a launch that died before clearing it, would slow every later start of the app.
    /// Clears it (as root); without root, says so. Any other value is someone else's (a wrap.sh, ASan,
    /// heapprofd) and is left alone. Returns a warning for the caller to pass on, if any.
    pub fn clear_stale_wrap(&self, package: &str) -> Result<Option<String>, String> {
        let package = package_name(package)?;
        let property = format!("wrap.{package}");
        let value = self.shell(&format!("getprop {property}"), self.deadlines.query).unwrap_or_default();
        let value = value.trim();
        if value != WRAP_VALUE {
            return Ok(None);
        }
        match self.set_wrap(&property, "") {
            Ok(()) => {
                Ok(Some(format!("{property} was set to `{value}` (a malloc_stack_logging launch that never cleared it); cleared it")))
            }
            Err(_) => Ok(Some(format!(
                "{property} is set to `{value}`, so every start of the app runs with it, and clearing it needs root (adbd isn't root and `su 0` isn't there): reboot the device or run `adb -s {} shell setprop {property} \"\"` as root",
                self.serial
            ))),
        }
    }

    /// `setprop <property> "<value>"` as root: adbd already root, else `su 0`.
    fn set_wrap(&self, property: &str, value: &str) -> Result<(), String> {
        // Inside double quotes: a value from the device (a developer's wrap) may hold `$` or quotes.
        let value = value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`");
        let inner = format!("setprop {property} \"{value}\"");
        let command = format!("if [ \"$(id -u)\" = 0 ]; then s=; else s='su 0'; fi; $s sh -c {}", crate::apps::shell_quote(&inner));
        let (ok, text) = self.run(&["shell", &command], self.deadlines.query)?;
        if ok {
            return Ok(());
        }
        if text.contains("su:") && (text.contains("not found") || text.contains("inaccessible")) {
            let prop =
                |name: &str| self.shell(&format!("getprop {name}"), self.deadlines.query).map(|v| v.trim().to_owned()).unwrap_or_default();
            return Err(format!(
                "malloc_stack_logging needs root to set {property}, and adbd isn't root and `su 0` isn't there (ro.debuggable={}); use a \
                 google_apis (userdebug) image, not a google_apis_playstore one, or run `adb -s {} root`. Without root, `mem_leaks` still \
                 lists the leaks, without stacks, or build the app with the NDK's wrap.sh",
                match prop("ro.debuggable").as_str() {
                    "" => "unknown".to_owned(),
                    d => d.to_owned(),
                },
                self.serial
            ));
        }
        Err(failure(&format!("setprop {property}"), &text))
    }

    /// Whether malloc_debug is on in one of `package`'s processes: its `/proc/<pid>/maps` (read as root,
    /// which the launch needs anyway) maps `libc_malloc_debug.so`. A pid whose maps can't be read is
    /// judged by logcat's `malloc debug enabled`, which bionic logs only with the `verbose` option.
    fn backtraces_enabled(&self, package: &str) -> bool {
        let pids: Vec<u32> = self
            .shell(&format!("pidof {package}"), self.deadlines.query)
            .map(|t| t.split_whitespace().filter_map(|p| p.parse().ok()).collect())
            .unwrap_or_default();
        let reads: Vec<(u32, Option<String>)> = pids
            .into_iter()
            .map(|pid| {
                let command = format!("if [ \"$(id -u)\" = 0 ]; then s=; else s='su 0'; fi; $s cat /proc/{pid}/maps");
                let maps = self.run(&["shell", &command], self.deadlines.query).ok().filter(|(ok, _)| *ok).map(|(_, text)| text);
                (pid, maps)
            })
            .collect();
        !pids_with_malloc_debug(&reads, || {
            self.shell("logcat -d -v threadtime -s malloc_debug:I", self.deadlines.query).unwrap_or_default()
        })
        .is_empty()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::testing::AdbRig;

    fn setprops(rig: &AdbRig) -> Vec<String> {
        rig.fake.calls().into_iter().filter(|c| c.contains("setprop wrap.")).collect()
    }

    #[test]
    fn launch_sets_wrap_before_the_start_and_clears_it_after() {
        let rig = AdbRig::new("mallocwrap");
        rig.fake.put("malloc.maps", b"7a1d-7a1e r--p 0 fd:05 1  /apex/com.android.runtime/lib64/bionic/libc_malloc_debug.so\n");
        let adb = rig.adb("emulator-5554");
        let l = adb.launch_with_backtraces("com.example.app").expect("launch");
        assert_eq!((l.launched.pid, l.verified), (Some(4321), true));
        let calls = rig.fake.calls();
        let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap_or_else(|| panic!("no `{needle}` in {calls:?}"));
        let (set, start, clear) = (at("backtrace logwrapper"), at("am start -W -S"), at("setprop wrap.com.example.app \"\""));
        assert!(set < start && start < clear, "{calls:?}");
        assert!(calls[set].contains("setprop wrap.com.example.app \"LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper\""), "{}", calls[set]);
        assert!(!calls.iter().any(|c| c.contains("libc.debug.malloc")), "never the every-process property: {calls:?}");
    }

    #[test]
    fn logcat_confirms_a_pid_whose_maps_cant_be_read() {
        let rig = AdbRig::new("mallocfallback");
        rig.fake.put("maps.unreadable", b"");
        let adb = rig.adb("emulator-5554");
        assert!(!adb.launch_with_backtraces("com.example.app").expect("launch").verified, "no maps, no log line");
        rig.fake.put("malloc.logcat", b"08-16 15:54:16.060 4321 4321 I malloc_debug: /system/bin/app_process64: malloc debug enabled\n");
        assert!(adb.launch_with_backtraces("com.example.app").expect("launch").verified);
    }

    #[test]
    fn a_launch_nothing_confirmed_says_so() {
        let rig = AdbRig::new("mallocunverified");
        let l = rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect("launch");
        assert!(!l.verified);
        assert_eq!(setprops(&rig).len(), 2, "set and cleared anyway");
    }

    #[test]
    fn without_root_it_fails_before_starting_the_app_and_says_what_to_use() {
        let rig = AdbRig::new("mallocnoroot");
        rig.fake.no_root();
        let e = rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect_err("no root");
        assert!(e.contains("needs root") && e.contains("google_apis") && e.contains("without stacks"), "{e}");
        assert!(!rig.fake.calls().iter().any(|c| c.contains("am start")), "{:?}", rig.fake.calls());
    }

    #[test]
    fn android_12_fails_before_touching_anything() {
        let rig = AdbRig::new("mallocandroid12");
        rig.fake.put("sdk", b"31");
        let e = rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect_err("android 12");
        assert!(e.contains("force-java-zygote-fork-loop"), "{e}");
        assert!(setprops(&rig).is_empty() && !rig.fake.calls().iter().any(|c| c.contains("am start")), "{:?}", rig.fake.calls());
        // With the fix in place it goes on.
        rig.fake.put("zygote-loop", b"");
        rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect("fixed");
    }

    #[test]
    fn the_property_is_cleared_when_the_launch_fails() {
        let rig = AdbRig::new("mallocfail");
        let e = rig.adb("emulator-5554").launch_with_backtraces("com.example.crash").expect_err("activity is gone");
        assert!(e.starts_with("launching com.example.crash"), "{e}");
        let props = setprops(&rig);
        assert_eq!(props.len(), 2, "{props:?}");
        assert!(props[1].contains("setprop wrap.com.example.crash \"\""), "{props:?}");
    }

    #[test]
    fn someone_elses_wrap_property_is_left_alone_and_comes_back_after_a_backtrace_launch() {
        let rig = AdbRig::new("mallocforeign");
        let adb = rig.adb("emulator-5554");
        rig.fake.put("wrap.stale", b"LIBC_DEBUG_MALLOC_OPTIONS=fill $HOME logwrapper\n");
        assert_eq!(adb.clear_stale_wrap("com.example.app"), Ok(None));
        assert!(setprops(&rig).is_empty(), "a foreign wrap isn't touched: {:?}", rig.fake.calls());
        adb.launch_with_backtraces("com.example.app").expect("launch");
        let props = setprops(&rig);
        assert_eq!(props.len(), 2, "{props:?}");
        assert!(props[1].contains(r#"setprop wrap.com.example.app "LIBC_DEBUG_MALLOC_OPTIONS=fill \$HOME logwrapper""#), "{}", props[1]);
    }

    #[test]
    fn a_wrap_property_that_cant_be_read_stops_the_launch_before_anything_is_set() {
        let rig = AdbRig::new("mallocunreadable");
        rig.fake.put("wrap.unreadable", b"");
        let e = rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect_err("getprop failed");
        assert!(e.contains("reading wrap.com.example.app failed") && e.contains("set nothing"), "{e}");
        assert!(setprops(&rig).is_empty() && !rig.fake.calls().iter().any(|c| c.contains("am start")), "{:?}", rig.fake.calls());
    }

    #[test]
    fn a_wrap_value_comes_back_with_its_own_spaces() {
        let rig = AdbRig::new("mallocspaces");
        rig.fake.put("wrap.stale", b" logwrapper \n");
        rig.adb("emulator-5554").launch_with_backtraces("com.example.app").expect("launch");
        let props = setprops(&rig);
        assert_eq!(props.len(), 2, "{props:?}");
        assert!(props[1].contains(r#"setprop wrap.com.example.app " logwrapper ""#), "{}", props[1]);
    }

    #[test]
    fn getprop_output_loses_only_its_line_ending() {
        assert_eq!(super::getprop_value(" a b \n"), " a b ");
        assert_eq!(super::getprop_value("x\r\n"), "x");
        assert_eq!(super::getprop_value(""), "");
    }

    #[test]
    fn a_stale_wrap_property_is_cleared_with_root_and_reported_without() {
        let rig = AdbRig::new("mallocstale");
        let adb = rig.adb("emulator-5554");
        assert_eq!(adb.clear_stale_wrap("com.example.app"), Ok(None));
        assert!(setprops(&rig).is_empty(), "nothing set, nothing cleared");
        rig.fake.put("wrap.stale", b"LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper\n");
        let said = adb.clear_stale_wrap("com.example.app").expect("clear").expect("a warning");
        assert!(said.contains("cleared"), "{said}");
        assert_eq!(adb.clear_stale_wrap("com.example.app"), Ok(None), "it is gone");
        rig.fake.put("wrap.stale", b"LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper\n");
        rig.fake.no_root();
        let said = adb.clear_stale_wrap("com.example.app").expect("warn").expect("a warning");
        assert!(said.contains("needs root") && said.contains("reboot"), "{said}");
    }

    #[test]
    fn a_package_name_is_checked_before_it_reaches_a_shell() {
        let rig = AdbRig::new("mallocname");
        assert!(rig.adb("emulator-5554").launch_with_backtraces("com.example;reboot").is_err());
        assert!(rig.fake.calls().is_empty());
    }
}
