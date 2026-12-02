//! Booting a running emulator again with the flags it was started with (#1265): what a reboot
//! simee makes (`sim_android::wear_debug::AvdReboots`, a Play phone's debug boot and the normal
//! boot after it) carries over from the instance's command line, so a phone started with
//! `-memory`, `-cores`, `-gpu` or `-prop` comes back with them, under the stock emulator's flag
//! names that `emu` shares.
//!
//! The command line comes from the instance's running-instance advertisement (`cmdline="argv0"
//! "-avd" "x" ...`, written by `emu` and by stock 37.x with gRPC), else from the process table.

/// Flags the relaunch sets itself, each with whether it takes a value: the AVD and console port
/// (the reboot keeps the same serial), and what simee's own launch adds (logcat to its file, the
/// boot animation, silence).
const SET_BY_RELAUNCH: &[(&str, bool)] = &[
    ("avd", true),
    ("port", true),
    ("ports", true),
    ("logcat", true),
    ("logcat-output", true),
    ("no-boot-anim", false),
    ("no-audio", false),
    ("debug-boot", false),
];

/// Flags that act once and must not repeat on a reboot: `-wipe-data` would erase what the boot
/// before it set up, `-dry-run` would boot nothing.
const ONE_SHOT: &[&str] = &["wipe-data", "dry-run"];

/// A flag's name without its one or two leading dashes; `None` for a word that isn't a flag.
fn flag_name(word: &str) -> Option<&str> {
    word.strip_prefix("--").or_else(|| word.strip_prefix('-')).filter(|n| !n.is_empty())
}

/// The words of an advertisement's `cmdline` value: each word in double quotes, separated by
/// spaces (`"/path/emu" "-avd" "pixel"`); an unquoted word runs to the next space. A backslash in
/// a quoted word keeps the character after it.
pub fn parse_cmdline(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = value.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut word = String::new();
        if c == '"' {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => word.extend(chars.next()),
                    c => word.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                word.push(c);
                chars.next();
            }
        }
        words.push(word);
    }
    words
}

/// The flags of `argv` (an emulator's command line, its program first) that a relaunch carries
/// over: everything but the program, the AVD (`-avd NAME`, `@NAME`), the flags the relaunch sets
/// itself and the one-shot ones. Everything from `-qemu` on is kept as it is (it belongs to QEMU).
pub fn carried_flags(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = argv.iter().peekable();
    // The program: the first word, unless the line starts at the flags already.
    if words.peek().is_some_and(|w| flag_name(w).is_none() && !w.starts_with('@')) {
        words.next();
    }
    while let Some(word) = words.next() {
        if word.starts_with('@') {
            continue;
        }
        let Some(name) = flag_name(word) else {
            out.push(word.clone());
            continue;
        };
        if name == "qemu" {
            out.push(word.clone());
            out.extend(words.by_ref().cloned());
            break;
        }
        if let Some(&(_, value)) = SET_BY_RELAUNCH.iter().find(|(n, _)| *n == name) {
            if value {
                words.next();
            }
            continue;
        }
        if ONE_SHOT.contains(&name) {
            continue;
        }
        out.push(word.clone());
    }
    out
}

/// Whether `flags` keep every disk write in memory (`-read-only`): then nothing a boot writes
/// survives to the next one.
pub fn read_only(flags: &[String]) -> bool {
    flags.iter().any(|w| flag_name(w) == Some("read-only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn an_advertised_cmdline_splits_into_its_quoted_words() {
        let v = r#""/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless" "-avd" "Pixel 9" "-port" "5556" "-prop" "a=\"b\"""#;
        assert_eq!(
            parse_cmdline(v),
            ["/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless", "-avd", "Pixel 9", "-port", "5556", "-prop", "a=\"b\""]
        );
        assert_eq!(parse_cmdline("emu -avd x  \"\" y"), ["emu", "-avd", "x", "", "y"]);
        assert!(parse_cmdline("  ").is_empty());
    }

    #[test]
    fn a_relaunch_keeps_the_user_flags_and_drops_what_it_sets_itself() {
        let argv = words(
            "/sdk/emulator/qemu/qemu-system-aarch64 -avd pixel -port 5556 -memory 4096 -cores 6 -gpu swiftshader_indirect \
             -no-boot-anim -no-audio -logcat *:I -logcat-output /tmp/l.txt -prop debug.x=1 -debug-boot -no-window",
        );
        assert_eq!(carried_flags(&argv), words("-memory 4096 -cores 6 -gpu swiftshader_indirect -prop debug.x=1 -no-window"));
    }

    #[test]
    fn one_shot_flags_and_the_avd_by_at_name_are_not_repeated() {
        assert_eq!(carried_flags(&words("emu @pixel -wipe-data -read-only --ports 5560,5561 -dry-run")), words("-read-only"));
        // A line that starts at its flags has no program to drop.
        assert_eq!(carried_flags(&words("-avd pixel -cores 2")), words("-cores 2"));
        assert!(carried_flags(&[]).is_empty());
    }

    #[test]
    fn everything_after_qemu_is_kept_as_it_is() {
        assert_eq!(carried_flags(&words("emu -avd x -qemu -m 2048 -port 9")), words("-qemu -m 2048 -port 9"));
    }

    #[test]
    fn read_only_is_seen_with_either_dash_form() {
        assert!(read_only(&words("-cores 2 -read-only")));
        assert!(read_only(&words("--read-only")));
        assert!(!read_only(&words("-cores 2")));
    }
}
