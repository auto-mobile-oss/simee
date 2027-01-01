//! `tasks` (#2483): Android's tasks, their activity stacks and windowing modes, read from
//! `dumpsys activity activities`. The layout changed across releases, so each field takes its
//! first source that has it: the task's own header (`mode=`, API 30+), the enclosing root task's
//! header (API 28-31), the top activity's configuration; bounds from the task's resolved
//! `bounds=[l,t][r,b]` (API 30+), its override `mBounds=Rect(...)`, its root task's, or the top
//! activity's. An empty override rect (`Rect(0, 0 - 0, 0)`) means "inherit" and carries no bounds.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

/// A rectangle in display pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    pub fn to_json(self) -> Value {
        json!({"left": self.left, "top": self.top, "right": self.right, "bottom": self.bottom})
    }
}

/// One activity record of a task's stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// `com.example.app/.MainActivity`, as `dumpsys` prints it.
    pub component: String,
    /// Its place in the task's stack: 0 is the root, the highest is the top. `dumpsys` counts from 0 in
    /// each half of a split task; here the halves are one stack (#5137).
    pub index: u32,
}

/// One task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Task {
    pub id: u32,
    pub user: Option<u32>,
    /// On Android 11+ prefixed with the app's uid (`10164:com.example.app`).
    pub affinity: Option<String>,
    /// The component of the task's intent (`I=`), when its header has one.
    pub root_activity: Option<String>,
    /// `fullscreen`, `freeform`, `pinned`, `multi-window`, `split-screen-primary`,
    /// `split-screen-secondary` or `undefined`; none on API 24-27, which print no mode.
    pub mode: Option<String>,
    pub bounds: Option<Bounds>,
    /// Bottom (the root) to top.
    pub activities: Vec<Activity>,
    /// The task holds the resumed (focused) activity.
    pub resumed: bool,
}

impl Task {
    /// The package of the task's root activity, else of its first activity.
    pub fn package(&self) -> Option<&str> {
        let component = self.root_activity.as_deref().or_else(|| self.activities.first().map(|a| a.component.as_str()))?;
        component.split('/').next().filter(|p| !p.is_empty())
    }

    /// The component a launcher-style start of this task names: its root activity.
    pub fn start_component(&self) -> Option<&str> {
        self.activities.first().map(|a| a.component.as_str()).or(self.root_activity.as_deref())
    }

    /// Whether any activity of the task is the package's.
    fn holds(&self, package: &str) -> bool {
        self.package() == Some(package) || self.activities.iter().any(|a| a.component.split('/').next() == Some(package))
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "user": self.user,
            "package": self.package(),
            "affinity": self.affinity,
            "root_activity": self.root_activity.as_deref().or_else(|| self.activities.first().map(|a| a.component.as_str())),
            "top_activity": self.activities.last().map(|a| a.component.as_str()),
            "mode": self.mode,
            "bounds": self.bounds.map(Bounds::to_json),
            "resumed": self.resumed,
            "activities": self.activities.iter().map(|a| json!({"component": a.component, "index": a.index})).collect::<Vec<_>>(),
        })
    }
}

/// Every task of a dump, topmost first as `dumpsys` lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tasks {
    pub tasks: Vec<Task>,
}

impl Tasks {
    pub fn get(&self, id: u32) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// The task to act on for `package`: the resumed one if it holds the package, else the
    /// topmost that does.
    pub fn for_package(&self, package: &str) -> Option<&Task> {
        let holding = || self.tasks.iter().filter(|t| t.holds(package));
        holding().find(|t| t.resumed).or_else(|| holding().next())
    }

    pub fn resumed(&self) -> Option<&Task> {
        self.tasks.iter().find(|t| t.resumed)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "count": self.tasks.len(),
            "resumed_task": self.resumed().map(|t| t.id),
            "tasks": self.tasks.iter().map(Task::to_json).collect::<Vec<_>>(),
        })
    }
}

/// What a task's lines say, before the sources are picked between.
#[derive(Default)]
struct Evidence {
    header_mode: Option<String>,
    root_task_mode: Option<String>,
    activity_mode: Option<String>,
    resolved: Option<Bounds>,
    override_bounds: Option<Bounds>,
    root_task_bounds: Option<Bounds>,
    activity_bounds: Option<Bounds>,
    user: Option<u32>,
    affinity: Option<String>,
    component: Option<String>,
    activities: Vec<Seen>,
}

/// An activity record as the dump lists it, topmost first.
struct Seen {
    /// The record's identity: a later section lists the same one again.
    record: String,
    component: String,
    index: u32,
    /// `rootOfTask=true`.
    root: bool,
}

/// A task's activities, bottom to top. Two records with one index are of different task fragments
/// (a split or embedded task), and there the dump's own order is all that says which is above.
fn stack(mut seen: Vec<Seen>) -> Vec<Activity> {
    let mut indexes: Vec<u32> = seen.iter().map(|a| a.index).collect();
    indexes.sort_unstable();
    if indexes.windows(2).all(|w| w[0] != w[1]) {
        seen.sort_by_key(|a| a.index);
        return seen.into_iter().map(|a| Activity { component: a.component, index: a.index }).collect();
    }
    seen.reverse();
    // `sort_by_key` keeps the order of the others.
    seen.sort_by_key(|a| !a.root);
    seen.into_iter().zip(0..).map(|(a, index)| Activity { component: a.component, index }).collect()
}

#[derive(Default)]
struct RootTask {
    mode: Option<String>,
    bounds: Option<Bounds>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static ROOT_TASK_HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:Stack|RootTask)\s+#\d+:(.*)$"));
static MODERN_TASK_HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\*\s*Task\{\S+\s+#(\d+)\b(.*)$"));
// Anchored: `task=TaskRecord{...}` inside a Hist row is no header.
static LEGACY_TASK_HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:Task\s+id\s+#(\d+)\b|\*?\s*TaskRecord\{\S+\s+#(\d+)\b(.*))$"));
static MODE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)mode=([^\s}]+)"));
static AFFINITY: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)A=([^\s}]+)"));
static COMPONENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)a?I=([^\s}]+)"));
static USER: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)U=(\d+)(?:\s|\}|$)"));
static OVERRIDE_BOUNDS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*mBounds=Rect\((-?\d+), (-?\d+) - (-?\d+), (-?\d+)\)"));
static RESOLVED_BOUNDS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*bounds=\[(-?\d+),(-?\d+)\]\[(-?\d+),(-?\d+)\]"));
static CONFIG_BOUNDS: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*CurrentConfiguration=.*?winConfig=\{\s*mBounds=Rect\((-?\d+), (-?\d+) - (-?\d+), (-?\d+)\)"));
static CONFIG_MODE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*CurrentConfiguration=.*?\smWindowingMode=([^\s}]+)"));
static CHILD_BULLET: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\*\s"));
// `Hist  #0: ActivityRecord{2b2ce0f u0 com.example/.Main t61}`; API 33 closes the component's
// brace before the task id: `ActivityRecord{a9cf40f u0 com.example/.Main} t8}`.
static HIST: LazyLock<Regex> = LazyLock::new(|| re(r"Hist\s+#(\d+):\s+ActivityRecord\{(\S+)\s+u\d+\s+([^\s}]+)([^\n]*\})"));
static ROOT_OF_TASK: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*rootOfTask=true\b"));
static TASK_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s}])t(\d+)(?:[\s}]|$)"));
static RESUMED: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:topResumedActivity|mResumedActivity|ResumedActivity)[=:]\s*(?:ActivityRecord)?\{\S+\s+u\d+\s+([^\s}]+)([^\n]*)")
});

fn rect(c: &regex::Captures<'_>) -> Option<Bounds> {
    let n = |i: usize| c.get(i)?.as_str().parse::<i32>().ok();
    let (left, top, right, bottom) = (n(1)?, n(2)?, n(3)?, n(4)?);
    // An empty rect is how the dump says "no override; inherit the parent's".
    (right > left && bottom > top).then_some(Bounds { left, top, right, bottom })
}

fn first<'a>(r: &Regex, text: &'a str) -> Option<&'a str> {
    r.captures(text)?.get(1).map(|m| m.as_str())
}

/// The task header on `line`: its id and the rest of the line.
fn task_header(line: &str) -> Option<(u32, String)> {
    if let Some(c) = MODERN_TASK_HEADER.captures(line) {
        return Some((c[1].parse().ok()?, c[2].to_owned()));
    }
    let c = LEGACY_TASK_HEADER.captures(line)?;
    let id = c.get(1).or_else(|| c.get(2))?.as_str().parse().ok()?;
    Some((id, c.get(3).map_or(String::new(), |m| m.as_str().to_owned())))
}

/// Reads `dumpsys activity activities`.
pub fn parse(dump: &str) -> Tasks {
    let mut order: Vec<u32> = Vec::new();
    let mut evidence: HashMap<u32, Evidence> = HashMap::new();
    let (mut root, mut current, mut own_fields) = (None::<RootTask>, None::<u32>, false);
    let mut resumed: Option<(String, Option<u32>)> = None;
    // The record whose fields the lines are.
    let mut listed: Option<(u32, String)> = None;

    for line in dump.lines() {
        if line.starts_with(|c: char| !c.is_whitespace()) {
            // A top-level section ends every scope.
            (root, current, listed) = (None, None, None);
            continue;
        }
        if resumed.is_none()
            && let Some(c) = RESUMED.captures(line)
        {
            let task = TASK_TOKEN.captures(&c[2]).and_then(|t| t[1].parse().ok());
            resumed = Some((c[1].to_owned(), task));
        }
        if let Some(c) = ROOT_TASK_HEADER.captures(line) {
            root = Some(RootTask { mode: first(&MODE, &c[1]).map(str::to_owned), bounds: None });
            current = None;
            continue;
        }
        if let Some((id, tail)) = task_header(line) {
            if !evidence.contains_key(&id) {
                order.push(id);
            }
            let e = evidence.entry(id).or_default();
            // First sighting wins: later sections repeat headers with other, thinner blocks.
            e.header_mode = e.header_mode.take().or_else(|| first(&MODE, &tail).map(str::to_owned));
            e.root_task_mode = e.root_task_mode.take().or_else(|| root.as_ref().and_then(|r| r.mode.clone()));
            e.root_task_bounds = e.root_task_bounds.or_else(|| root.as_ref().and_then(|r| r.bounds));
            e.user = e.user.or_else(|| first(&USER, &tail).and_then(|u| u.parse().ok()));
            e.affinity = e.affinity.take().or_else(|| first(&AFFINITY, &tail).map(str::to_owned));
            e.component = e.component.take().or_else(|| first(&COMPONENT, &tail).map(str::to_owned));
            current = Some(id);
            own_fields = true;
            continue;
        }
        if let Some(c) = HIST.captures(line) {
            let owner = TASK_TOKEN.captures(&c[4]).and_then(|t| t[1].parse().ok()).or(current);
            if let (Some(owner), Ok(index)) = (owner, c[1].parse::<u32>()) {
                if !evidence.contains_key(&owner) {
                    order.push(owner);
                }
                let e = evidence.entry(owner).or_default();
                if !e.activities.iter().any(|a| a.record == c[2]) {
                    e.activities.push(Seen { record: c[2].to_owned(), component: c[3].to_owned(), index, root: false });
                }
                listed = Some((owner, c[2].to_owned()));
            }
            own_fields = false;
            continue;
        }
        if ROOT_OF_TASK.is_match(line)
            && let Some((owner, record)) = &listed
            && let Some(a) = evidence.get_mut(owner).and_then(|e| e.activities.iter_mut().find(|a| a.record == *record))
        {
            a.root = true;
            continue;
        }
        if CHILD_BULLET.is_match(line) {
            own_fields = false;
        }
        if let Some(c) = OVERRIDE_BOUNDS.captures(line) {
            let bounds = rect(&c);
            match (current, own_fields, root.as_mut()) {
                (Some(id), true, _) => {
                    let e = evidence.entry(id).or_default();
                    e.override_bounds = e.override_bounds.or(bounds);
                }
                // A pre-API-32 root task's bounds precede its tasks.
                (None, _, Some(r)) => r.bounds = bounds,
                _ => {}
            }
            continue;
        }
        let Some(id) = current else { continue };
        let e = evidence.entry(id).or_default();
        if own_fields && let Some(c) = RESOLVED_BOUNDS.captures(line) {
            e.resolved = e.resolved.or_else(|| rect(&c));
        } else if let Some(c) = CONFIG_BOUNDS.captures(line) {
            // The first activity printed under a task is its top one.
            e.activity_bounds = e.activity_bounds.or_else(|| rect(&c));
            e.activity_mode = e.activity_mode.take().or_else(|| first(&CONFIG_MODE, line).map(str::to_owned));
        }
    }

    let resumed_task = resumed.as_ref().and_then(|(component, id)| {
        id.or_else(|| order.iter().copied().find(|t| evidence[t].activities.iter().any(|a| &a.component == component)))
    });
    let tasks = order
        .into_iter()
        .filter_map(|id| {
            let e = evidence.remove(&id)?;
            Some(Task {
                id,
                user: e.user,
                affinity: e.affinity,
                root_activity: e.component,
                mode: e.header_mode.or(e.root_task_mode).or(e.activity_mode),
                bounds: e.resolved.or(e.override_bounds).or(e.root_task_bounds).or(e.activity_bounds),
                activities: stack(e.activities),
                resumed: resumed_task == Some(id),
            })
        })
        // A task with no activity of its own is a container (a root task that holds the home
        // task, or the split screen's organizer and its stages) or a reference in another section:
        // nothing to list, and nothing to move.
        .filter(|t| !t.activities.is_empty())
        .collect();
    Tasks { tasks }
}

/// The native path's request to simee's guest agent (its `svc` op, #2483): the activity service's
/// own dump of its `activities` section, the text `dumpsys activity activities` prints.
pub fn agent_request() -> Value {
    json!({"op": "svc", "call": "dump", "service": "activity", "args": ["activities"]})
}

/// The tasks in the agent's reply to [`agent_request`]: its dump, read as the stock dump is.
pub fn from_agent(reply: &Value) -> Result<Tasks, String> {
    let text = reply["output"].as_str().ok_or_else(|| format!("the guest agent's activity dump has no output: {reply}"))?;
    Ok(parse(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// API 34: tasks print `* Task{... mode=...}`, resolved bounds under the Z-ordered tokens.
    const API34: &str = "\
ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)
Display #0 (activities from top to bottom):
  * Task{4a1c2d3 #12 type=standard A=10164:com.example.app U=0 visible=true mode=freeform translucent=false sz=2}
    mFillsParent=true
    mBounds=Rect(100, 200 - 700, 900)
    bounds=[100,200][700,900]
    * Hist  #1: ActivityRecord{6d5b2c1 u0 com.example.app/.DetailActivity t12}
        packageName=com.example.app
        rootOfTask=false task=Task{4a1c2d3 #12 type=standard A=10164:com.example.app U=0 visible=true mode=freeform translucent=false sz=2}
    * Hist  #0: ActivityRecord{9e8f7a6 u0 com.example.app/.MainActivity t12}
        rootOfTask=true task=Task{4a1c2d3 #12 type=standard A=10164:com.example.app U=0 visible=true mode=freeform translucent=false sz=2}
  * Task{b7e1a90 #3 type=home I=com.android.launcher3/.Launcher U=0 visible=false mode=fullscreen translucent=false sz=1}
    mBounds=Rect(0, 0 - 0, 0)
    bounds=[0,0][1080,2400]
    * Hist  #0: ActivityRecord{1c2d3e4 u0 com.android.launcher3/.Launcher t3}
ActivityTaskSupervisor state:
  topResumedActivity=ActivityRecord{6d5b2c1 u0 com.example.app/.DetailActivity t12}
";

    #[test]
    fn modern_tasks_have_modes_bounds_and_stacks() {
        let tasks = parse(API34);
        assert_eq!(tasks.tasks.iter().map(|t| t.id).collect::<Vec<_>>(), [12, 3]);
        let app = tasks.get(12).expect("task 12");
        assert_eq!(app.mode.as_deref(), Some("freeform"));
        assert_eq!(app.bounds, Some(Bounds { left: 100, top: 200, right: 700, bottom: 900 }));
        assert_eq!((app.user, app.affinity.as_deref()), (Some(0), Some("10164:com.example.app")));
        assert_eq!(app.package(), Some("com.example.app"));
        let stack: Vec<_> = app.activities.iter().map(|a| a.component.as_str()).collect();
        assert_eq!(stack, ["com.example.app/.MainActivity", "com.example.app/.DetailActivity"], "bottom to top");
        assert!(app.resumed);
        let home = tasks.get(3).expect("home");
        assert_eq!((home.mode.as_deref(), home.package(), home.resumed), (Some("fullscreen"), Some("com.android.launcher3"), false));
        // The empty override is skipped for the resolved rect.
        assert_eq!(home.bounds, Some(Bounds { left: 0, top: 0, right: 1080, bottom: 2400 }));
        assert_eq!(tasks.resumed().map(|t| t.id), Some(12));
    }

    /// API 29: the mode is the root task's, the bounds its override.
    const API29: &str = "\
ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)
Display #0 (activities from top to bottom):
  Stack #7: type=standard mode=split-screen-primary
  isSleeping=false
  mBounds=Rect(0, 0 - 1080, 1200)
    Task id #41
    mBounds=Rect(0, 0 - 0, 0)
    * TaskRecord{1d3813b #41 A=com.example.app U=0 StackId=7 sz=1}
      affinity=com.example.app
      * Hist #0: ActivityRecord{2b2ce0f u0 com.example.app/.Main t41}
          frontOfTask=true task=TaskRecord{1d3813b #41 A=com.example.app U=0 StackId=7 sz=1}
  mResumedActivity: ActivityRecord{2b2ce0f u0 com.example.app/.Main t41}
";

    #[test]
    fn legacy_tasks_take_the_root_tasks_mode_and_bounds() {
        let tasks = parse(API29);
        assert_eq!(tasks.tasks.len(), 1, "{tasks:?}");
        let t = &tasks.tasks[0];
        assert_eq!((t.id, t.mode.as_deref()), (41, Some("split-screen-primary")));
        assert_eq!(t.bounds, Some(Bounds { left: 0, top: 0, right: 1080, bottom: 1200 }));
        assert_eq!(t.package(), Some("com.example.app"));
        assert!(t.resumed);
    }

    #[test]
    fn the_activity_configuration_is_the_last_source() {
        let tasks = parse(
            "Display #0:\n  * Task{aa #5 type=standard A=x.y U=0 sz=1}\n    * Hist  #0: ActivityRecord{1 u0 x.y/.A t5}\n      CurrentConfiguration={1.0 ?mcc?mnc winConfig={ mBounds=Rect(10, 20 - 300, 400) mAppBounds=Rect(0, 0 - 1 ,1) mWindowingMode=pinned mActivityType=standard}}\n",
        );
        let t = &tasks.tasks[0];
        assert_eq!(t.mode.as_deref(), Some("pinned"));
        assert_eq!(t.bounds, Some(Bounds { left: 10, top: 20, right: 300, bottom: 400 }));
    }

    #[test]
    fn api_33_closes_the_component_before_the_task_id() {
        let tasks = parse(
            "Display #0:\n  * Task{aa #8 type=standard A=x.y U=0 mode=fullscreen sz=1}\n    * Hist  #0: ActivityRecord{a9cf40f u0 x.y/.Main} t8}\n",
        );
        assert_eq!(tasks.tasks[0].activities[0].component, "x.y/.Main");
    }

    #[test]
    fn package_lookup_prefers_the_resumed_task() {
        let mut tasks = parse(API34);
        assert_eq!(tasks.for_package("com.example.app").map(|t| t.id), Some(12));
        assert_eq!(tasks.for_package("com.android.launcher3").map(|t| t.id), Some(3));
        assert!(tasks.for_package("com.missing.app").is_none());
        tasks.tasks[0].resumed = false;
        assert_eq!(tasks.for_package("com.example.app").map(|t| t.id), Some(12));
    }

    /// A captured API 36 dump: the home root task (#1) and the split screen's organizer and
    /// stages (#3, #4, #5) hold other tasks or none, and are no tasks to list.
    #[test]
    fn container_tasks_of_a_real_api_36_dump_are_skipped() {
        let tasks = parse(include_str!("../../sim-core/testdata/foreground/activities-api36.txt"));
        let ids: Vec<u32> = tasks.tasks.iter().map(|t| t.id).collect();
        assert_eq!(ids, [10, 9, 8, 6], "{tasks:?}");
        assert_eq!(tasks.get(6).and_then(Task::package), Some("com.google.android.apps.nexuslauncher"));
        assert!(tasks.tasks.iter().all(|t| !t.activities.is_empty()));
    }

    #[test]
    fn both_halves_of_a_split_task_are_listed_over_its_root() {
        // #5137: task 9 holds two task fragments, each with a `Hist #0`.
        let tasks = parse(include_str!("../../sim-core/testdata/foreground/activities-api34.txt"));
        let t = tasks.get(9).expect("the settings task");
        let stack: Vec<(&str, u32)> = t.activities.iter().map(|a| (a.component.as_str(), a.index)).collect();
        assert_eq!(
            stack,
            [("com.android.settings/.homepage.DeepLinkHomepageActivity", 0), ("com.android.settings/.Settings$WifiSettingsActivity", 1)]
        );
        assert_eq!(t.start_component(), Some("com.android.settings/.homepage.DeepLinkHomepageActivity"));
        assert!(tasks.tasks.iter().filter(|t| t.id != 9).all(|t| t.activities.iter().zip(0..).all(|(a, i)| a.index == i)));
        // A root listed above the other half is still the root.
        let dump = "Display #0 (activities from top to bottom):\n  * Task{a #5 type=standard A=1:x U=0 mode=fullscreen sz=2}\n    * Hist  #0: ActivityRecord{1 u0 x/.Root t5}\n        rootOfTask=true task=Task{a #5}\n    * Hist  #0: ActivityRecord{2 u0 x/.Side t5}\n        rootOfTask=false task=Task{a #5}\n";
        assert_eq!(parse(dump).get(5).and_then(Task::start_component), Some("x/.Root"));
    }

    #[test]
    fn nothing_to_read_is_no_tasks() {
        assert!(parse("").tasks.is_empty());
        assert!(parse("Display #0 (activities from top to bottom):\n  No tasks\n").tasks.is_empty());
        let json = parse(API34).to_json();
        assert_eq!((json["count"].as_u64(), json["resumed_task"].as_u64()), (Some(2), Some(12)));
        assert_eq!(json["tasks"][0]["top_activity"], "com.example.app/.DetailActivity");
    }

    /// A real API 36 tablet (simee's emu): Clock in freeform and resumed, Settings with the same
    /// activity twice on its back stack, the launcher; the containers (the home root task, the
    /// split organizer and its stages) and the Z-ordered repeats are no tasks.
    #[test]
    fn a_real_api_36_tablet_dump_has_a_freeform_task_and_a_back_stack() {
        let tasks = parse(include_str!("../testdata/tasks/activities-api36-freeform-tablet.txt"));
        assert_eq!(tasks.tasks.iter().map(|t| t.id).collect::<Vec<_>>(), [17, 16, 6]);
        let clock = tasks.get(17).expect("clock");
        assert_eq!((clock.mode.as_deref(), clock.resumed), (Some("freeform"), true));
        assert_eq!(clock.bounds, Some(Bounds { left: 200, top: 200, right: 1200, bottom: 1000 }));
        assert_eq!(clock.package(), Some("com.google.android.deskclock"));
        let settings = tasks.get(16).expect("settings");
        let wifi = "com.android.settings/.Settings$WifiSettingsActivity";
        assert_eq!(settings.activities.iter().map(|a| (a.index, a.component.as_str())).collect::<Vec<_>>(), [(0, wifi), (1, wifi)]);
        assert_eq!((settings.mode.as_deref(), settings.resumed), (Some("fullscreen"), false));
        assert_eq!(settings.bounds, Some(Bounds { left: 0, top: 0, right: 2560, bottom: 1600 }));
        assert_eq!(tasks.resumed().map(|t| t.id), Some(17));
    }

    #[test]
    fn the_agents_dump_reads_as_the_stock_one() {
        assert_eq!(agent_request(), json!({"op": "svc", "call": "dump", "service": "activity", "args": ["activities"]}));
        let reply = json!({"ok": true, "output": API34, "code": null});
        assert_eq!(from_agent(&reply), Ok(parse(API34)));
        let e = from_agent(&json!({"ok": true})).expect_err("no output");
        assert!(e.contains("no output"), "{e}");
    }
}
