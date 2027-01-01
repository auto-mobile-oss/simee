//! Runs that stay, over an app that is a shell script: it reads its steps and writes what each did as the two programs do.

use std::process::{Command, Stdio};

use emu_hostart::launch::{self, Leftovers};
use sim_core::scratch::Scratch;

use super::*;

/// What the script does with a step, and that it says it is up. `$R` is its results file.
const APP: &str = r#"
say() { echo "$1" >> "$R"; }
say '{"event":"started","package":"a.b","stood_in":[{"kind":"service","name":"first"}]}'
n=0
while read -r step; do
  n=$((n+1))
  case $step in
    *crash*) say '{"event":"step","ok":false,"crashed":true,"error":"the app crashed on main: boom"}'; say '{"event":"done"}'; exit 0;;
    *missing*) say '{"event":"step","ok":false,"error":"nothing says it"}';;
    *odd*) say '{"event":"step","ok":true,"stood_in":[{"kind":"service","name":"odd"}]}';;
    *hang*) sleep 60;;
    *leave*) exit 3;;
    *) echo "$n" > "step-$((n-1)).png"; say "{\"event\":\"step\",\"ok\":true,\"texts\":[\"$n\"]}";;
  esac
done
"#;

struct Script {
    dir: PathBuf,
    script: &'static str,
}

impl App for Script {
    fn platform(&self) -> Platform {
        Platform::Android
    }
    fn about(&self) -> Value {
        json!({"app": "/a.apk"})
    }
    fn results(&self) -> PathBuf {
        self.dir.join("results.jsonl")
    }
    fn read(&self, p: &Value, now: Option<Profile>) -> Result<Asked, String> {
        let mut asked = asked(&p["steps"], p["timeout_s"].as_u64().unwrap_or(60));
        asked.networks = vec![now; asked.steps.len()];
        Ok(asked)
    }
    fn line(&self, i: usize, step: &Step) -> String {
        step.to_json(&format!("step-{i}.png")).to_string()
    }
    fn run(&self, steps: &File, on_start: &(dyn Fn(u32) + Sync), over: &(dyn Fn() -> bool + Sync)) -> Result<Ended, String> {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(self.script).current_dir(&self.dir).env("R", self.results());
        c.stdin(Stdio::from(steps.try_clone().expect("a handle")));
        let out = launch::supervise_reading(&mut c, Leftovers::Kill, NEVER, 4096, on_start, over).map_err(|e| e.to_string())?;
        Ok(Ended { ending: out.ending, end: None, output: (out.output, out.truncated), why: None })
    }
    fn answer(&self, told: Told<'_>) -> Result<Value, String> {
        let report = sim_core::host_app::parse(&told.results);
        let texts: Vec<_> = report.steps.iter().flat_map(|s| s.texts.clone()).collect();
        let pictures = (0..report.steps.len()).filter(|i| self.dir.join(format!("step-{}.png", told.first + i)).is_file()).count();
        let stood_in = report.stood_in().count();
        let (status, error) = (report.status(&told.ending, told.asked.steps.len()), report.error(&told.ending, &told.asked.lines));
        let package = report.started.as_ref().map(|s| s.package.clone());
        Ok(json!({"status": status, "error": error, "package": package, "texts": texts, "pictures": pictures, "stood_in": stood_in,
            "exact": !told.results.contains("odd"), "pid": told.pid, "output": ""}))
    }
    fn forget(&self, i: usize) {
        let _ = std::fs::remove_file(self.dir.join(format!("step-{i}.png")));
    }
}

fn asked(steps: &Value, timeout: u64) -> Asked {
    let lines: Vec<String> = steps.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect();
    let steps = lines.iter().map(|l| Step::Text(l.clone())).collect();
    Asked { lines, steps, networks: Vec::new(), timeout: Duration::from_secs(timeout) }
}

const LONG: Duration = Duration::from_secs(600);

struct Rig {
    runs: Arc<Runs>,
    dir: Scratch,
}

impl Rig {
    fn new() -> Rig {
        Rig { runs: Arc::default(), dir: Scratch::new("host-app-runs") }
    }

    fn go(&self, script: &'static str, idle: Duration, steps: &[&str], timeout: u64) -> Result<Value, String> {
        let work = WorkDir::new(&self.dir).expect("a folder");
        let app = Script { dir: work.0.clone(), script };
        self.runs.start(Box::new(app), work, idle, &asked(&json!(steps), timeout), None, None)
    }

    fn start(&self) -> String {
        let v = self.go(APP, LONG, &["a"], 60).expect("starts");
        assert_eq!((&v["status"], &v["running"]), (&json!("done"), &json!(true)), "{v}");
        v["run"].as_str().expect("a name").to_owned()
    }

    fn act(&self, run: &str, steps: &[&str]) -> Result<Value, String> {
        self.runs.act(run, &json!({"run": run, "steps": steps}))
    }

    /// The folders of runs that are there.
    fn folders(&self) -> usize {
        std::fs::read_dir(&*self.dir).expect("a folder").count()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.runs.stop_all();
    }
}

fn is_gone(pid: u64) -> bool {
    !emu_avd::pid_alive(i32::try_from(pid).expect("a pid"))
}

#[test]
fn an_app_goes_on_where_the_last_call_left_it_until_it_is_stopped() {
    let rig = Rig::new();
    let first = rig.go(APP, LONG, &["a", "b"], 60).expect("starts");
    assert_eq!((&first["texts"], &first["pictures"], &first["stood_in"]), (&json!(["1", "2"]), &json!(2), &json!(1)), "{first}");
    assert!(first.get("output").is_none(), "known once it ended");
    let run = first["run"].as_str().expect("a name");
    assert!(run.starts_with(&format!("{}-", std::process::id())), "{run}");

    let then = rig.act(run, &["c"]).expect("goes on");
    assert_eq!((&then["texts"], &then["pictures"], &then["pid"]), (&json!(["3"]), &json!(1), &first["pid"]), "{then}");
    assert_eq!((&then["stood_in"], &then["package"]), (&json!(0), &json!("a.b")), "the start's were told");
    let list = rig.runs.list();
    let it = &list["runs"][0];
    assert_eq!(
        (&it["run"], &it["package"], &it["busy"], &it["idle_s"]),
        (&json!(run), &json!("a.b"), &json!(false), &json!(600)),
        "{list}"
    );
    let folder = std::fs::read_dir(&*rig.dir).expect("a folder").next().expect("the run's").expect("read").path();
    assert!(!folder.join("step-0.png").exists() && !folder.join("step-2.png").exists(), "pictures go once they are in an answer");

    let stopped = rig.runs.stop(run).expect("stops");
    assert_eq!((&stopped["stopped"], &stopped["platform"]), (&json!(true), &json!("android")));
    assert!(is_gone(first["pid"].as_u64().expect("a pid")) && rig.folders() == 0);
    assert!(rig.act(run, &["d"]).expect_err("gone").contains("host_app_stop ended it"));
    assert!(rig.runs.stop(run).expect_err("gone").contains("host_app_stop ended it"));
    assert!(rig.act("1-1", &["d"]).expect_err("another server's").contains("no run 1-1 here"));
}

#[test]
fn a_step_that_fails_ends_the_call_and_not_the_run() {
    let rig = Rig::new();
    let run = rig.start();
    let v = rig.act(&run, &["missing", "b"]).expect("an answer");
    assert_eq!((&v["status"], &v["running"]), (&json!("step_failed"), &json!(true)), "{v}");
    let v = rig.act(&run, &["b"]).expect("goes on");
    assert_eq!(v["texts"], json!(["3"]), "the step after the failed one never reached the app");
    assert_eq!(v["exact"], true);
    assert_eq!(rig.act(&run, &["odd"]).expect("goes on")["exact"], false);
    assert_eq!(rig.act(&run, &["b"]).expect("goes on")["exact"], false, "of the whole run");
}

#[test]
fn an_app_that_ends_says_so_to_the_call_and_to_the_next() {
    let rig = Rig::new();
    for (step, status) in [("crash", "crashed"), ("leave", "exit")] {
        let run = rig.start();
        let v = rig.act(&run, &["b", step, "c"]).expect("an answer");
        assert_eq!((&v["status"], &v["running"]), (&json!(status), &json!(false)), "{v}");
        assert!(v.get("idle_s").is_none() && v.get("output").is_some());
        assert!(rig.act(&run, &["c"]).expect_err("gone").contains("has ended"));
        assert_eq!((rig.runs.list()["runs"].as_array().map(Vec::len), rig.folders()), (Some(0), 0));
    }
    let v = rig.go("echo no; exit 1", LONG, &["a"], 60).expect("an answer");
    assert_eq!((&v["status"], &v["running"]), (&json!("exit"), &json!(false)), "{v}");
}

#[test]
fn a_call_past_its_time_ends_the_run() {
    let rig = Rig::new();
    let run = rig.start();
    let v = rig.runs.act(&run, &json!({"steps": ["hang"], "timeout_s": 1})).expect("an answer");
    assert_eq!((&v["status"], &v["running"]), (&json!("timeout"), &json!(false)), "{v}");
    assert!(rig.act(&run, &["a"]).expect_err("gone").contains("longer than its 1 s"));
}

#[test]
fn an_app_that_says_it_failed_and_stays_is_ended() {
    let rig = Rig::new();
    let script = r#"echo '{"event":"started"}' >> "$R"; echo '{"event":"failed","error":"x","stack":"","stood_in":[]}' >> "$R"; sleep 60"#;
    let v = rig.go(script, LONG, &["a"], 60).expect("an answer");
    assert_eq!(v["running"], false);
    assert!(v["error"].as_str().is_some_and(|e| e.contains("didn't end")), "{v}");
}

#[test]
fn a_run_nobody_uses_ends() {
    let rig = Rig::new();
    let v = rig.go(APP, Duration::from_millis(300), &["a"], 60).expect("starts");
    let (run, pid) = (v["run"].as_str().expect("a name"), v["pid"].as_u64().expect("a pid"));
    let until = Instant::now() + Duration::from_secs(20);
    while rig.runs.list()["runs"] != json!([]) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(rig.act(run, &["a"]).expect_err("ended").contains("no call was about it"));
    assert!(is_gone(pid));
}

#[test]
fn there_is_room_for_so_many_and_all_end_with_the_server() {
    let rig = Rig::new();
    let pids: Vec<u64> = (0..MOST).map(|_| rig.go(APP, LONG, &["a"], 60).expect("starts")["pid"].as_u64().expect("a pid")).collect();
    let e = rig.go(APP, LONG, &["a"], 60).expect_err("one too many");
    assert!(e.contains("host_app_stop") && e.contains(&format!("{}-1", std::process::id())), "{e}");
    assert_eq!(rig.folders(), MOST);
    rig.runs.stop_all();
    assert!(pids.into_iter().all(is_gone));
    assert_eq!(rig.folders(), 0);
    assert!(rig.act(&format!("{}-1", std::process::id()), &[]).expect_err("gone").contains(SERVER_STOPPED));
}

#[test]
fn one_call_at_a_time_has_the_app_and_a_stop_ends_a_call_in_it() {
    let rig = Rig::new();
    let run = rig.start();
    std::thread::scope(|s| {
        let held = s.spawn(|| rig.act(&run, &["hang"]));
        while rig.runs.list()["runs"][0]["busy"] != true {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        let e = rig.runs.act(&run, &json!({"steps": ["a"], "timeout_s": 1})).expect_err("its turn doesn't come");
        assert!(e.contains("another call was about run"), "{e}");
        rig.runs.stop(&run).expect("stops");
        let v = held.join().expect("joined").expect("an answer");
        assert_eq!(v["running"], false);
        assert!(v["error"].as_str().is_some_and(|e| e.contains("host_app_stop ended it")), "{v}");
    });
}

/// The app's process reads the end of its steps when the server is killed: nothing else tells it.
#[test]
fn an_app_whose_server_is_gone_ends_by_itself() {
    let dir = Scratch::new("host-app-runs");
    let (theirs, ours) = feed::pipe().expect("a pipe");
    let app = Script { dir: dir.to_path_buf(), script: APP };
    std::thread::scope(|s| {
        let ended = s.spawn(|| app.run(&theirs, &|_| {}, &|| false));
        let mut results = Results::at(app.results());
        results.until(|l| l.contains("started"), &mut || false).expect("starts");
        drop(ours);
        assert_eq!(ended.join().expect("joined").expect("ends").ending, Ending::Completed);
    });
}

#[test]
fn a_call_about_a_run_takes_steps_and_a_deadline_only() {
    let rig = Rig::new();
    let run = rig.start();
    for name in OF_A_START {
        let e = rig.runs.act(&run, &json!({name: "x"})).expect_err("refused");
        assert!(e.contains(&format!("`{name}` is for starting an app")), "{e}");
    }
    assert!(rig.runs.act(&run, &json!({"backend": "stock"})).is_err());
    assert!(rig.runs.act(&run, &json!({"timeout_s": 0})).is_err());
}

#[test]
fn a_call_says_how_long_its_app_stays() {
    assert_eq!(keep_of(&json!({})), Ok(None));
    assert_eq!(keep_of(&json!({"keep": false})), Ok(None));
    assert_eq!(keep_of(&json!({"keep": true})), Ok(Some(Duration::from_secs(IDLE_S))));
    assert_eq!(keep_of(&json!({"keep": true, "idle_s": 9})), Ok(Some(Duration::from_secs(9))));
    for p in [json!({"idle_s": 9}), json!({"keep": true, "idle_s": 0}), json!({"keep": true, "idle_s": 3601}), json!({"keep": "yes"})] {
        assert!(keep_of(&p).is_err(), "{p}");
    }
    let e = check(&json!({"keep": true})).expect_err("no server");
    assert!(e.contains("simee serve"), "{e}");
    assert!(check(&json!({})).is_ok());
}
