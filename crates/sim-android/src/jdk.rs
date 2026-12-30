//! The JDK the on-device programs (`ui`, `settings_agent`) are built with (#5575), in a checkout where
//! their sources changed since simee's own dexes were built ([`needed`], #6012): the first one on
//! this host whose `java` really answers. The SDK's `d8` is a script that runs whatever `java` the
//! PATH has, whatever `JAVA_HOME` says, so `javac` and `d8` are both run with the JDK found here.
//! `doctor` reports the same search.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use sim_core::exe::{self, Os};

/// The oldest JDK whose `javac` and `java` build the programs (`d8` needs 11).
pub const OLDEST: u32 = 11;
/// How long `java -version` may take.
const ANSWER: Duration = Duration::from_secs(10);

/// Whether this host has to build an on-device program: the dex simee carries for it is another source's.
pub fn needed() -> bool {
    !(crate::ui::embedded() && crate::settings_agent::embedded())
}

/// A JDK that works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jdk {
    pub java: PathBuf,
    pub javac: PathBuf,
    /// What named it: `JAVA_HOME`, `SIMEE_JAVAC`, `PATH` or `Android Studio`.
    pub from: &'static str,
    /// The version `java -version` printed (`21.0.13`).
    pub version: String,
    /// The JDK's directory, unless it came from the PATH, where `java` may be a launcher.
    pub home: Option<PathBuf>,
}

/// A place that names a JDK simee can't use, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub from: &'static str,
    pub problem: String,
}

/// What the search found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Survey {
    /// The one that is used: the first that works.
    pub used: Option<Jdk>,
    /// Those looked at before it.
    pub rejected: Vec<Rejected>,
}

/// Where to look.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub simee_javac: Option<PathBuf>,
    pub java_home: Option<PathBuf>,
    /// `java` and `javac` on the PATH.
    pub path: (Option<PathBuf>, Option<PathBuf>),
    /// The JDKs Android Studio's usual places hold.
    pub studio: Vec<PathBuf>,
}

struct Candidate {
    from: &'static str,
    java: PathBuf,
    javac: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl Places {
    pub fn from_env() -> Places {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME").or_else(|| var("USERPROFILE"));
        let mut studio: Vec<PathBuf> = if cfg!(target_os = "macos") {
            let app = "Applications/Android Studio.app/Contents/jbr/Contents/Home";
            [Some(PathBuf::from("/")), home].into_iter().flatten().map(|d| d.join(app)).collect()
        } else if cfg!(windows) {
            var("ProgramFiles").map(|d| d.join("Android").join("Android Studio").join("jbr")).into_iter().collect()
        } else {
            let dirs = ["/opt", "/usr/local", "/snap/android-studio/current"].map(PathBuf::from);
            dirs.into_iter().chain(home).map(|d| d.join("android-studio/jbr")).collect()
        };
        studio.retain(|d| d.is_dir());
        Places { simee_javac: var("SIMEE_JAVAC"), java_home: var("JAVA_HOME"), path: (exe::find("java"), exe::find("javac")), studio }
    }

    /// Every place that names a JDK, in the order they are tried.
    fn candidates(&self) -> Vec<Candidate> {
        let of_home = |from, home: &Path| Candidate {
            from,
            java: exe::in_dir(&home.join("bin"), "java", Os::HOST),
            javac: Some(exe::in_dir(&home.join("bin"), "javac", Os::HOST)),
            home: Some(home.to_owned()),
        };
        let mut all = Vec::new();
        if let Some(javac) = &self.simee_javac {
            all.push(Candidate {
                from: "SIMEE_JAVAC",
                java: javac.with_file_name(exe::file_name("java", Os::HOST)),
                javac: Some(javac.clone()),
                home: javac.parent().and_then(Path::parent).map(Path::to_owned),
            });
        }
        all.extend(self.java_home.as_deref().map(|h| of_home("JAVA_HOME", h)));
        if let (Some(java), javac) = &self.path {
            all.push(Candidate { from: "PATH", java: java.clone(), javac: javac.clone(), home: None });
        }
        all.extend(self.studio.iter().map(|h| of_home("Android Studio", h)));
        all
    }

    /// The first JDK that works, and what is wrong with those before it.
    pub fn survey(&self) -> Survey {
        // A javac named on its own serves whichever java works.
        let named = self.simee_javac.as_ref().filter(|p| p.is_file());
        let mut rejected = Vec::new();
        for c in self.candidates() {
            match c.check(named) {
                Ok(jdk) => return Survey { used: Some(jdk), rejected },
                Err(problem) => rejected.push(Rejected { from: c.from, problem }),
            }
        }
        Survey { used: None, rejected }
    }

    /// The `java` a shell finds when that isn't the JDK in use, and what it is or what is wrong with it: other tools run it.
    pub fn other_on_path(&self, used: &Jdk) -> Option<String> {
        let java = self.path.0.clone()?;
        // macOS's own /usr/bin/java runs the JDK JAVA_HOME names.
        if used.from == "PATH" || java == used.java || (cfg!(target_os = "macos") && java == Path::new("/usr/bin/java")) {
            return None;
        }
        let c = Candidate { from: "PATH", java: java.clone(), javac: None, home: None };
        match c.version() {
            Ok(version) => (version != used.version).then(|| format!("Java {version} at {}", java.display())),
            Err(problem) => Some(problem),
        }
    }
}

impl Survey {
    /// The JDK, or what to do about having none.
    pub fn jdk(self) -> Result<Jdk, String> {
        let why = self.why_none();
        self.used.ok_or_else(|| {
            format!("the UI server is compiled on this host and found no working JDK, {OLDEST} or later ({why}): install one, or set JAVA_HOME to it")
        })
    }

    /// What was wrong at each place, in one line.
    pub fn why_none(&self) -> String {
        if self.rejected.is_empty() {
            return "JAVA_HOME is unset and the PATH has no java".into();
        }
        self.rejected.iter().map(|r| format!("{}: {}", r.from, r.problem)).collect::<Vec<_>>().join("; ")
    }
}

impl Candidate {
    fn check(&self, named: Option<&PathBuf>) -> Result<Jdk, String> {
        if !self.java.is_file() {
            return Err(format!("there is no {}", self.java.display()));
        }
        let version = self.version()?;
        match major(&version) {
            Some(n) if n >= OLDEST => {}
            _ => return Err(format!("{} is Java {version}, older than {OLDEST}", self.java.display())),
        }
        let javac = match (named, &self.javac) {
            (Some(p), _) => p.clone(),
            (None, Some(p)) if p.is_file() => p.clone(),
            (None, Some(p)) => {
                return Err(format!("{} is a Java {version} with no compiler: there is no {}", self.java.display(), p.display()));
            }
            (None, None) => return Err(format!("{} is Java {version}, and there is no javac beside it on the PATH", self.java.display())),
        };
        Ok(Jdk { java: self.java.clone(), javac, from: self.from, version, home: self.home.clone() })
    }

    /// The version `java -version` prints, or what it did instead.
    fn version(&self) -> Result<String, String> {
        let java = self.java.display();
        let mut cmd = Command::new(&self.java);
        cmd.arg("-version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        environment(&mut cmd, &self.java, self.home.as_deref());
        let mut child = cmd.spawn().map_err(|e| format!("{java} doesn't run: {e}"))?;
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(format!("{java} has no output to read"));
        };
        let read = sim_core::bounded::read_both(out, err, Some(ANSWER));
        if read.is_none() {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| format!("{java}: {e}"))?;
        let Some(read) = read else {
            return Err(format!("`{java} -version` didn't end within {} s", ANSWER.as_secs()));
        };
        let (out, err) = read.map_err(|e| format!("{java}: {e}"))?;
        let text = format!("{}{}", String::from_utf8_lossy(&err), String::from_utf8_lossy(&out));
        let first = text.lines().map(str::trim).find(|l| !l.is_empty());
        if !status.success() {
            return Err(format!("`{java} -version` failed ({status}): {}", first.unwrap_or("it printed nothing")));
        }
        version_in(&text).ok_or_else(|| match first {
            Some(line) => format!("`{java} -version` names no version: {line}"),
            None => format!("`{java} -version` printed nothing, so it is no Java"),
        })
    }
}

impl Jdk {
    /// Makes `cmd`, and any script it is, run this JDK's `java`.
    pub fn apply(&self, cmd: &mut Command) {
        environment(cmd, &self.java, self.home.as_deref());
    }

    /// `Java 21.0.13 at /jdk/bin/java, from JAVA_HOME`.
    pub fn describe(&self) -> String {
        format!("Java {} at {}, from {}", self.version, self.java.display(), self.from)
    }
}

/// `java`'s directory first on the PATH, and `JAVA_HOME` its JDK or unset: one that names another
/// JDK would redirect a launcher.
fn environment(cmd: &mut Command, java: &Path, home: Option<&Path>) {
    let rest = std::env::var_os("PATH").unwrap_or_default();
    let dirs = java.parent().map(Path::to_owned).into_iter().chain(std::env::split_paths(&rest));
    // A directory whose name holds the separator can't be on a PATH: the PATH stays as it is.
    let path: OsString = std::env::join_paths(dirs).unwrap_or(rest);
    cmd.env("PATH", path);
    match home {
        Some(home) => cmd.env("JAVA_HOME", home),
        None => cmd.env_remove("JAVA_HOME"),
    };
}

/// The version in `java -version`'s output: `openjdk version "21.0.13" 2026-10-20`. A line that
/// `JAVA_TOOL_OPTIONS` adds comes before it.
fn version_in(text: &str) -> Option<String> {
    let after = text.lines().find_map(|l| l.split_once(" version \""))?.1;
    let version = after.split('"').next()?;
    major(version).map(|_| version.to_owned())
}

/// 21 of `21.0.13`, 17 of `17-ea`, 8 of `1.8.0_392`.
fn major(version: &str) -> Option<u32> {
    let mut numbers = version.split(|c: char| !c.is_ascii_digit()).map(str::parse::<u32>);
    match numbers.next()?.ok()? {
        1 => numbers.next()?.ok(),
        n => Some(n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_as_java_prints_them() {
        let of = |text: &str| version_in(text).and_then(|v| major(&v));
        assert_eq!(of("openjdk version \"21.0.13.1\" 2026-11-17\nOpenJDK Runtime Environment"), Some(21));
        assert_eq!(of("Picked up JAVA_TOOL_OPTIONS: -Dx\nopenjdk version \"17-ea\" 2021-09-14"), Some(17));
        assert_eq!(of("java version \"1.8.0_392\""), Some(8));
        assert_eq!(of("java version \"\""), None);
        assert_eq!(of("The operation couldn't be completed. Unable to locate a Java Runtime."), None);
    }

    #[cfg(unix)]
    mod on_unix {
        use super::super::*;
        use sim_core::script::write_script;

        /// A JDK in `dir` whose java prints `version`, or nothing.
        fn jdk(dir: &Path, version: &str) -> PathBuf {
            std::fs::create_dir_all(dir.join("bin")).expect("bin");
            let body = if version.is_empty() { "exit 0\n".to_owned() } else { format!("echo 'openjdk version \"{version}\"' >&2\n") };
            write_script(&dir.join("bin/java"), &body);
            write_script(&dir.join("bin/javac"), "exit 0\n");
            dir.to_owned()
        }

        fn on_path(home: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
            (Some(home.join("bin/java")), Some(home.join("bin/javac")))
        }

        #[test]
        fn java_home_comes_first_and_what_is_wrong_with_it_is_said() {
            let d = sim_core::scratch::Scratch::new("simee-jdk");
            let (new, old, silent) = (jdk(&d.join("new"), "21.0.1"), jdk(&d.join("old"), "1.8.0_392"), jdk(&d.join("silent"), ""));
            let gone = d.join("gone");

            let good = Places { java_home: Some(new.clone()), path: on_path(&old), ..Places::default() };
            let s = good.survey();
            let used = s.used.clone().expect("JAVA_HOME's");
            assert_eq!((used.from, used.version.as_str(), s.rejected.len()), ("JAVA_HOME", "21.0.1", 0));
            assert_eq!(
                good.other_on_path(&used),
                Some(format!("Java 1.8.0_392 at {}", old.join("bin/java").display())),
                "a shell runs another"
            );
            let beside = Places { path: on_path(&silent), ..good };
            assert!(beside.other_on_path(&used).is_some_and(|p| p.contains("printed nothing")), "a placeholder on the PATH is said");

            // A stale JAVA_HOME doesn't stop a build another JDK can do.
            let stale = Places { java_home: Some(gone.clone()), path: on_path(&silent), studio: vec![new.clone()], ..Places::default() };
            let s = stale.survey();
            assert_eq!(s.used.as_ref().map(|j| j.from), Some("Android Studio"));
            assert_eq!(s.rejected[0], Rejected { from: "JAVA_HOME", problem: format!("there is no {}", gone.join("bin/java").display()) });
            assert!(s.rejected[1].problem.contains("printed nothing"), "{s:?}");

            let none = Places { java_home: Some(gone.clone()), path: on_path(&old), ..Places::default() };
            let e = none.survey().jdk().expect_err("no JDK");
            assert!(
                e.contains(&format!("JAVA_HOME: there is no {}", gone.display())) && e.contains("Java 1.8.0_392, older than 11"),
                "{e}"
            );
            assert!(Places::default().survey().jdk().expect_err("none").contains("JAVA_HOME is unset"));
        }

        #[test]
        fn a_java_without_a_compiler_is_only_good_with_a_named_javac() {
            let d = sim_core::scratch::Scratch::new("simee-jre");
            let jre = jdk(&d.join("jre"), "17.0.1");
            std::fs::remove_file(jre.join("bin/javac")).expect("no javac");
            let mut places = Places { java_home: Some(jre.clone()), ..Places::default() };
            assert!(places.survey().rejected[0].problem.contains("no compiler"));
            std::fs::create_dir(d.join("alone")).expect("dir");
            let javac = d.join("alone/javac");
            write_script(&javac, "exit 0\n");
            places.simee_javac = Some(javac.clone());
            let used = places.survey().used.expect("both");
            assert_eq!((used.java, used.javac), (jre.join("bin/java"), javac));
        }
    }
}
