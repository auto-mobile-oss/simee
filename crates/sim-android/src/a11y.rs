//! The accessibility tree of a running device, read with `uiautomator dump` over adb (#671).
//!
//! No agent is installed: UiAutomation runs as the shell user. The dump costs about 2 s per call
//! on a 4-vCPU guest (the time is the JVM starting, not the tree), and has no heading flag, state
//! description or accessibility focus; `docs/research/a11y-tree.md` has the numbers and the
//! decision. The parsing is `sim_core::a11y::uiautomator`.

use std::time::Duration;

use sim_core::a11y::{A11yNode, uiautomator};

use crate::apps::Adb;

/// `--compressed` leaves out the views accessibility ignores. `/dev/tty` under `exec-out` (no pty)
/// is the command's stdout, so no file is written on the device.
const DUMP: &str = "uiautomator dump --compressed /dev/tty";
/// How long one dump gets; a loaded guest takes several seconds.
const DUMP_LIMIT: Duration = Duration::from_secs(30);
/// How often a dump that failed the way an animating screen makes it fail is tried again.
const ATTEMPTS: usize = 3;
/// What uiautomator prints when the window is changing under it.
const TRANSIENT: [&str; 2] = ["null root node", "could not get idle state"];

impl Adb {
    /// The screen's accessibility tree. An animating screen can make uiautomator fail; that is
    /// tried again up to three times before it is reported.
    pub fn a11y_tree(&self) -> Result<A11yNode, String> {
        let mut last = String::new();
        for _ in 0..ATTEMPTS {
            let (_, text) = self.run(&["exec-out", DUMP], DUMP_LIMIT)?;
            match uiautomator::parse(&text) {
                Ok(tree) => return Ok(tree),
                Err(why) => {
                    let transient = TRANSIENT.iter().any(|t| text.contains(t));
                    last = if text.trim().is_empty() { why } else { format!("{why}: {}", first_line(&text)) };
                    if !transient {
                        break;
                    }
                }
            }
        }
        Err(format!("uiautomator couldn't dump the screen ({last})"))
    }
}

fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::write_script;

    const FORM: &str = include_str!("../../sim-core/testdata/a11y-uiautomator-api36-form.xml");

    /// An adb whose `exec-out` prints the files `answer-1`, `answer-2`... in turn (the last one again
    /// after that) and counts its calls in `calls`.
    fn rig(tag: &str, answers: &[&str]) -> (std::path::PathBuf, Adb) {
        let dir = std::env::temp_dir().join(format!("sa-a11y-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        for (i, a) in answers.iter().enumerate() {
            std::fs::write(dir.join(format!("answer-{}", i + 1)), a).expect("answer");
        }
        let script = r#"d="$(dirname "$0")"
echo "$*" >> "$d/calls"
n=$(wc -l < "$d/calls" | tr -d ' ')
[ -e "$d/answer-$n" ] || n=$(ls "$d" | grep -c '^answer-')
cat "$d/answer-$n"
"#;
        write_script(&dir.join("adb"), script);
        let adb = Adb {
            adb: dir.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: crate::apps::Deadlines::default(),
            native: None,
        };
        (dir, adb)
    }

    fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    #[test]
    fn reads_the_dump_over_exec_out_without_a_file_on_the_device() {
        let (dir, adb) = rig("ok", &[&format!("{FORM}UI hierarchy dumped to: /dev/tty\n")]);
        let tree = adb.a11y_tree().expect("tree");
        assert_eq!(tree.count(), 9);
        assert_eq!(calls(&dir), ["-s emulator-5554 exec-out uiautomator dump --compressed /dev/tty"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_animating_screen_is_tried_again() {
        let (dir, adb) = rig("retry", &["ERROR: null root node returned by UiTestAutomationBridge.\n", FORM]);
        assert!(adb.a11y_tree().is_ok());
        assert_eq!(calls(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dump_that_keeps_failing_says_what_uiautomator_printed() {
        let (dir, adb) = rig("fail", &["ERROR: null root node returned by UiTestAutomationBridge.\n"]);
        let why = adb.a11y_tree().expect_err("no tree");
        assert!(why.contains("null root node"), "{why}");
        assert_eq!(calls(&dir).len(), 3, "three attempts");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_failure_is_reported_at_once() {
        let (dir, adb) = rig("other", &["uiautomator: not found\n"]);
        let why = adb.a11y_tree().expect_err("no tree");
        assert!(why.contains("not found"), "{why}");
        assert_eq!(calls(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
