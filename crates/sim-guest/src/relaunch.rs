//! Booting a running emulator again with the flags it was started with (#1265): what a reboot
//! simee makes (`sim_android::wear_debug::AvdReboots`, a Play phone's debug boot and the normal
//! boot after it) carries over from the instance's command line, so a phone started with
//! `-memory`, `-cores`, `-gpu` or `-prop` comes back with them, under the stock emulator's flag
//! names that `emu` shares.
//!
//! The command line comes from the instance's running-instance advertisement (`cmdline="argv0"
//! "-avd" "x" ...`, written by `emu` and by stock 37.x with gRPC), else from the process table
//! ([`Source`]), whose words are split at spaces and may not be the words the emulator was given.
//! So the carried flags are not trusted: the relaunch's whole command line goes through emu's own
//! parser (`emu -dry-run`) before the instance is stopped, and [`unparsed`] says why it was refused.

/// Where an instance's command line was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Its running-instance advertisement's `cmdline`: the words as given.
    Advertised,
    /// The host's process table: one string, split here at spaces.
    ProcessTable,
}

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
/// itself and the one-shot ones. Everything from `-qemu` on is dropped: it belongs to QEMU, which
/// emu isn't (emu ignores it), and emu's parser gives every word after `-qemu` to it, so carried
/// it would swallow any flag after it.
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

/// `flags` ([`carried_flags`]) with the project file whose pins the instance was started with (`file`, a full path from its
/// advertisement): the relaunch looks for none by itself, and one named on the instance's own command line may be relative to a
/// directory that isn't this process's.
pub fn with_project_file(mut flags: Vec<String>, file: Option<&str>) -> Vec<String> {
    let Some(file) = file else { return flags };
    while let Some(at) = flags.iter().position(|w| flag_name(w) == Some("project-file")) {
        flags.drain(at..(at + 2).min(flags.len()));
    }
    flags.extend(["-project-file".to_owned(), file.to_owned()]);
    flags
}

/// The value `argv` gives the flag `name` (`cores` for `-cores 4`): the last one before `-qemu`, as
/// emu's parser takes it.
pub fn flag_value<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    let end = argv.iter().position(|w| flag_name(w) == Some("qemu")).unwrap_or(argv.len());
    argv[..end].windows(2).rev().find(|w| flag_name(&w[0]) == Some(name)).map(|w| w[1].as_str())
}

/// Whether `flags` keep every disk write in memory (`-read-only`): then nothing a boot writes
/// survives to the next one.
pub fn read_only(flags: &[String]) -> bool {
    flags.iter().any(|w| flag_name(w) == Some("read-only"))
}

/// Why `avd` isn't relaunched: emu's parser refused the relaunch's command line with `why` (its
/// last line), the instance's flags (`flags`, read from `source`) among it. Nothing was stopped.
pub fn unparsed(avd: &str, flags: &[String], source: Source, why: &str) -> String {
    let read = match source {
        Source::Advertised => "as its running-instance advertisement gives them",
        Source::ProcessTable => "as the process table shows them (words split at spaces: a value with a space in it can't be told apart)",
    };
    let why = why.trim();
    let why = why.strip_prefix("emu: ").unwrap_or(why);
    let why = why.strip_prefix("error: ").unwrap_or(why);
    format!(
        "emu would not start {avd} again with the flags it runs with ({}; {read}): {why}. It was left running; restart it \
         with flags emu accepts and try again",
        if flags.is_empty() { "none".to_owned() } else { flags.join(" ") }
    )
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
        assert_eq!(flag_value(&words("emu -avd x -cores 2 --cores 6 -qemu -cores 8"), "cores"), Some("6"));
        assert_eq!(flag_value(&words("emu -avd x -cores"), "cores"), None);
    }

    #[test]
    fn everything_from_qemu_on_is_dropped() {
        // emu gives QEMU every word after -qemu: carried, it would swallow -debug-boot after it.
        assert_eq!(carried_flags(&words("emu -avd x -cores 2 -qemu -m 2048 -port 9")), words("-cores 2"));
        assert!(carried_flags(&words("emu -avd x --qemu -debug-boot")).is_empty());
    }

    #[test]
    fn a_refusal_names_the_flags_where_they_were_read_and_emus_reason() {
        let flags = words("-grpc-use-token -idle-grpc-timeout 300");
        let e = unparsed("pixel", &flags, Source::ProcessTable, "emu: error: unexpected argument '300'\n");
        assert!(e.starts_with("emu would not start pixel again"), "{e}");
        assert!(e.contains("-grpc-use-token -idle-grpc-timeout 300") && e.contains("process table"), "{e}");
        assert!(e.contains("): unexpected argument '300'. It was left running"), "{e}");
        let e = unparsed("pixel", &[], Source::Advertised, "missing /x/kernel");
        assert!(e.contains("(none; as its running-instance advertisement gives them): missing /x/kernel"), "{e}");
    }

    #[test]
    fn the_project_file_an_instance_used_is_carried_by_its_full_path() {
        let file = Some("/p/a b/simee.toml");
        let with = ["-cores", "2", "-project-file", "/p/a b/simee.toml"];
        assert_eq!(with_project_file(words("-cores 2"), file), with, "it found the file by itself");
        assert_eq!(with_project_file(words("-project-file simee.toml -cores 2"), file), with);
        assert_eq!(with_project_file(words("-cores 2"), None), words("-cores 2"));
    }

    #[test]
    fn read_only_is_seen_with_either_dash_form() {
        assert!(read_only(&words("-cores 2 -read-only")));
        assert!(read_only(&words("--read-only")));
        assert!(!read_only(&words("-cores 2")));
    }
}
