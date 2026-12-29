//! A fake guest with `perfetto` on it, behind a fake `adb` binary and, through
//! [`PerfettoGuest::through`], the fake adbd: `sim-android`'s and `sim-api`'s tests of on-demand
//! traces (#668). The shell lines run in the host's `sh` with `/proc` and the trace directory
//! moved into the guest's own, so the scripts under test are the ones a device gets; a recorder is
//! a real process that ends on SIGTERM or at its config's `duration_ms`, then writes the trace.

use std::path::{Path, PathBuf};

use super::{Answer, FakeAdbd};

/// `adb`: `pull`, the app's `pidof`, `am start` and launcher query, and every other shell line as is.
const ADB: &str = r#"d="$(cd "$(dirname "$0")" && pwd)"
[ "$1" = "-s" ] && shift 2
printf '%s\n' "$*" >> "$d/adb.log"
case "$1" in
  pull) cp "$d/traces/${2##*/}" "$3"; exit;;
  shell) ;;
  *) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
case "$2" in
  "pidof -s "*) cat "$d/app-pid" 2>/dev/null; exit;;
  "cmd package query-activities "*) echo "com.example.app/.Main"; exit;;
  "am start "*) echo 100 > "$d/app-pid"; echo "Status: ok"; exit;;
esac
printf '%s\n' "$2" | sed "s#/proc/#$d/proc/#g; s#/data/misc/perfetto-traces#$d/traces#g" > "$d/line.$$"
PATH="$d/guest:$PATH" sh "$d/line.$$"
code=$?
rm -f "$d/line.$$"
exit $code
"#;

/// `perfetto`: `--version`, or a detached recorder whose pid it prints. `slow` holds the start
/// until the file goes; `refused` is what it says instead of starting.
const PERFETTO: &str = r#"d="$(cd "$(dirname "$0")/.." && pwd)"
if [ "$1" = "--version" ]; then echo "Perfetto v49.0"; exit; fi
while [ $# -gt 0 ]; do [ "$1" = "-o" ] && out="$2"; shift; done
cat > "$d/config"
if [ -e "$d/refused" ]; then cat "$d/refused" >&2; exit 1; fi
sh "$d/guest/recorder" "$d" "$out" "$(sed -n 's/^duration_ms: //p' "$d/config")" </dev/null >/dev/null 2>&1 &
pid=$!
: > "$out"
mkdir "$d/proc/$pid"
printf 'perfetto\0--background\0-o\0%s\0' "$out" > "$d/proc/$pid/cmdline"
touch "$d/started"
while [ -e "$d/slow" ]; do sleep 0.02; done
echo $pid
"#;

const RECORDER: &str = r#"stop=
trap 'stop=1' TERM
i=0
while [ -z "$stop" ] && [ $((i * 20)) -lt "$3" ]; do sleep 0.02; i=$((i+1)); done
until [ -s "$1/proc/$$/cmdline" ]; do sleep 0.02; done
if [ -e "$2" ]; then cat "$1/trace" > "$2"; fi
rm -rf "$1/proc/$$"
"#;

/// The guest's directory: its adb, its processes, its trace files.
#[derive(Clone, Debug)]
pub struct PerfettoGuest(PathBuf);

impl PerfettoGuest {
    /// A guest in `dir` (an SDK's `platform-tools`, for a device's adb) whose recorders write `trace`.
    pub fn new(dir: PathBuf, trace: &[u8]) -> PerfettoGuest {
        for sub in ["proc", "traces", "guest"] {
            std::fs::create_dir_all(dir.join(sub)).expect("guest dir");
        }
        std::fs::write(dir.join("trace"), trace).expect("trace");
        super::write_script(&dir.join("adb"), ADB);
        super::write_script(&dir.join("guest/perfetto"), PERFETTO);
        super::write_script(&dir.join("guest/pidof"), "ls \"$(dirname \"$0\")/../proc\"\n");
        std::fs::write(dir.join("guest/recorder"), RECORDER).expect("recorder");
        PerfettoGuest(dir)
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }

    pub fn adb(&self) -> PathBuf {
        self.0.join("adb")
    }

    /// The recorders still running on the guest, by pid.
    pub fn running(&self) -> Vec<String> {
        self.names("proc")
    }

    /// The trace files on the guest.
    pub fn files(&self) -> Vec<String> {
        self.names("traces")
    }

    fn names(&self, sub: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.0.join(sub))
            .expect("guest dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The last recorder's config.
    pub fn config(&self) -> String {
        std::fs::read_to_string(self.0.join("config")).unwrap_or_default()
    }

    /// The app runs as `pid`; `None`: it doesn't.
    pub fn app(&self, pid: Option<u32>) {
        let file = self.0.join("app-pid");
        match pid {
            Some(pid) => std::fs::write(file, format!("{pid}\n")).expect("app pid"),
            None => drop(std::fs::remove_file(file)),
        }
    }

    /// Every later start fails, saying `why`.
    pub fn refuse(&self, why: &str) {
        std::fs::write(self.0.join("refused"), why).expect("refused");
    }

    /// Holds a start after its recorder runs and before it answers, until `slow(false)`.
    pub fn slow(&self, on: bool) {
        let file = self.0.join("slow");
        if on { std::fs::write(file, "").expect("slow") } else { std::fs::remove_file(file).expect("slow") }
    }

    /// Whether a recorder was ever started.
    pub fn started(&self) -> bool {
        self.0.join("started").exists()
    }

    /// The fake adbd's answer to `line`, by the same guest: simee's own adb client reaches what
    /// the `adb` binary does. The guest's trace files are put where its `sync:` reads.
    pub fn through(&self, line: &str, adbd: &FakeAdbd) -> Answer {
        let out = std::process::Command::new(self.adb()).args(["shell", line]).output().expect("fake adb");
        let mut files = adbd.files.lock().unwrap_or_else(|p| p.into_inner());
        for name in self.files() {
            if let Ok(bytes) = std::fs::read(self.0.join("traces").join(&name)) {
                files.insert(format!("/data/misc/perfetto-traces/{name}"), bytes);
            }
        }
        (out.stdout, out.stderr, out.status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1))
    }
}
