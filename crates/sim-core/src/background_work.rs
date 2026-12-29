//! Android's scheduled background work (#2513): the jobs `dumpsys jobscheduler` lists, the alarms
//! `dumpsys alarm` lists, and what `cmd jobscheduler run` prints. Pure: the parsers take the
//! dumps' text, and running the commands is `sim-api`'s `android_background`.
//!
//! The dump formats are AOSP's and stable from API 29 to 36; lines are matched by label, not
//! position, because their order and set vary by release. Durations in a dump are
//! `TimeUtils.formatDuration`'s (`+1h2m3s4ms`, `-5s`, `0`).

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

/// WorkManager's job service: a job that runs it is WorkManager's.
pub const WORK_MANAGER_JOB_SERVICE: &str = "androidx.work.impl.background.systemjob.SystemJobService";

/// The broadcast WorkManager's `DiagnosticsReceiver` answers by logging its work (2.4 and later).
pub const DIAGNOSTICS_ACTION: &str = "androidx.work.diagnostics.REQUEST_DIAGNOSTICS";

/// The worker that writes that log.
const DIAGNOSTICS_WORKER: &str = "androidx.work.impl.workers.DiagnosticsWorker";

/// The longest `operation` text an alarm keeps.
const OPERATION_MAX: usize = 200;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

/// One JobScheduler job an app registered. Times are relative to the moment of the dump.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Job {
    pub job_id: i64,
    /// The JobScheduler namespace it is in (API 34 and later): WorkManager's jobs are in
    /// `androidx.work.systemjobscheduler`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub user_id: u32,
    /// The calling uid as the dump prints it (`u0a123`, `1000`): what the queues name a job by.
    #[serde(skip)]
    pub uid: String,
    pub package: String,
    /// The job service, `package/.Class`.
    pub service: String,
    /// WorkManager schedules it (its service is WorkManager's `SystemJobService`).
    pub work_manager: bool,
    /// Its worker's class, which isn't in the dump: from WorkManager's diagnostics in the log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_class: Option<String>,
    pub periodic: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flex_ms: Option<i64>,
    pub required_constraints: Vec<String>,
    pub unsatisfied_constraints: Vec<String>,
    /// `none`, `any`, `unmetered`, `not-roaming` or `cellular`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_type: Option<String>,
    /// Milliseconds until it may first run; negative when it already may.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earliest_run_in_ms: Option<i64>,
    /// Milliseconds until its deadline; negative when overdue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_run_in_ms: Option<i64>,
    /// Waiting in the pending or ready queue.
    pub pending: bool,
    /// Running now.
    pub running: bool,
}

/// One pending AlarmManager alarm.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Alarm {
    pub package: String,
    /// `RTC_WAKEUP`, `RTC`, `ELAPSED_WAKEUP` or `ELAPSED`.
    pub alarm_type: String,
    pub wakeup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Milliseconds until it is due (elapsed-realtime based); negative when overdue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_in_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_interval_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flags: Option<u32>,
    /// The `PendingIntent` or listener that fires.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

/// Milliseconds in a `TimeUtils.formatDuration` text: `+1h2m3s4ms`, `-5s`, `0`. `None` for `none`,
/// `unspecified` and anything else that isn't a duration.
pub fn duration_ms(text: &str) -> Option<i64> {
    static DURATION: LazyLock<Regex> = LazyLock::new(|| re(r"^([+-]?)((?:\d+(?:ms|d|h|m|s))+)$"));
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"(\d+)(ms|d|h|m|s)"));
    let text = text.trim();
    if text == "0" {
        return Some(0);
    }
    let m = DURATION.captures(text)?;
    let total = TOKEN.captures_iter(&m[2]).try_fold(0i64, |sum, t| {
        let unit = match &t[2] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            _ => 86_400_000,
        };
        t[1].parse::<i64>().ok()?.checked_mul(unit)?.checked_add(sum)
    })?;
    Some(if &m[1] == "-" { -total } else { total })
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Registered,
    Pending,
    Active,
    Other,
}

struct Block {
    namespace: Option<String>,
    uid: String,
    job_id: i64,
    first_line_service: String,
    section: Section,
    body: Vec<String>,
}

/// The first match of `pattern` in any line of `body`.
fn labeled<'a>(body: &'a [String], pattern: &Regex) -> Option<regex::Captures<'a>> {
    body.iter().find_map(|l| pattern.captures(l))
}

fn constraint_names(text: &str) -> Vec<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\b[A-Z][A-Z_]{2,}\b"));
    let mut out: Vec<String> = Vec::new();
    for m in NAME.find_iter(text) {
        if !out.iter().any(|o| o == m.as_str()) {
            out.push(m.as_str().to_owned());
        }
    }
    out
}

/// A job a queue names: where, and by uid and id.
struct Queued {
    section: Section,
    namespace: Option<String>,
    uid: String,
    job_id: i64,
}

/// The registered jobs' blocks, and the jobs the pending and active queues name. Only the
/// registered section prints `JOB #<uid>/<id>: <hash> <service>` with a body. The pending queue
/// prints `Pending #<n>: <hash> #<uid>/<id> <name>` (a `JobStatus.toShortString`), and the active
/// jobs `Slot #<n>(ID=<id>): ...` with the `JobStatus` on that line or the lines under it; Android
/// 14's queues name a job by uid and id alone, so those are matched to the registered jobs. A job in
/// a namespace has it in the `#`'s place, `<namespace>:<uid>/<id>`, and before its service, `@<namespace>@`.
fn collect_blocks(text: &str) -> (Vec<Block>, Vec<Queued>) {
    static JOB_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"\bJOB (?:#|(\S+?):)([^/\s:]+)/(-?\d+):\s+\S+\s+(\S+)"));
    static HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(Registered(?: \d+)? jobs?|Pending queue|Active jobs|Ready queue)\b"));
    static ENTRY_START: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:Pending #\d+|Slot #\d+)"));
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| re(r"(?:#|\b([^\s:#]+):)(u\d+[a-z]+\d+|\d+)/(-?\d+)\b"));
    let mut blocks: Vec<Block> = Vec::new();
    let mut queued: Vec<Queued> = Vec::new();
    let mut section = Section::Other;
    // The block being filled, and the indent of its first line.
    let mut current: Option<(usize, usize)> = None;
    // A queue entry whose job hasn't been named yet, and the indent of its first line.
    let mut waiting: Option<usize> = None;
    for line in text.lines() {
        let at = indent(line);
        if let Some((_, base)) = current
            && !line.trim().is_empty()
            && at <= base
        {
            current = None;
        }
        if let Some((i, _)) = current {
            blocks[i].body.push(line.to_owned());
            continue;
        }
        if let Some(base) = waiting
            && !line.trim().is_empty()
            && at <= base
            && !ENTRY_START.is_match(line)
        {
            waiting = None;
        }
        if let Some(m) = JOB_LINE.captures(line) {
            let Ok(job_id) = m[3].parse() else { continue };
            let namespace = m.get(1).map(|n| n.as_str().to_owned());
            if section == Section::Registered || section == Section::Other {
                let service = match m[4].strip_prefix('@').and_then(|s| s.split_once('@')) {
                    Some((_, service)) => service.to_owned(),
                    None => m[4].to_owned(),
                };
                blocks.push(Block { namespace, uid: m[2].to_owned(), job_id, first_line_service: service, section, body: Vec::new() });
                current = Some((blocks.len() - 1, at));
            } else {
                queued.push(Queued { section, namespace, uid: m[2].to_owned(), job_id });
            }
            continue;
        }
        if matches!(section, Section::Pending | Section::Active) {
            if ENTRY_START.is_match(line) {
                waiting = Some(at);
            }
            if waiting.is_some()
                && let Some(m) = ENTRY.captures(line)
                && let Ok(job_id) = m[3].parse()
            {
                queued.push(Queued { section, namespace: m.get(1).map(|n| n.as_str().to_owned()), uid: m[2].to_owned(), job_id });
                waiting = None;
                continue;
            }
        }
        if at <= 4
            && let Some(h) = HEADER.captures(line.trim())
        {
            let name = h[1].to_ascii_lowercase();
            section = if name.starts_with("registered") {
                Section::Registered
            } else if name.starts_with("pending") || name.starts_with("ready") {
                Section::Pending
            } else {
                Section::Active
            };
            waiting = None;
        } else if at <= 2 && line.trim_end().ends_with(':') && !line.trim().is_empty() {
            // Another section (`Job history:`): its lines aren't the queues'.
            section = Section::Other;
            waiting = None;
        }
    }
    (blocks, queued)
}

/// The network a job asks for, from the `NetworkRequest` an Android 9+ dump prints
/// (`NetworkRequest [ NONE id=0, [ Capabilities: NOT_METERED&INTERNET&...] ]`).
fn network_of_request(request: &str) -> &'static str {
    if request.contains("NOT_METERED") {
        "unmetered"
    } else if request.contains("NOT_ROAMING") {
        "not-roaming"
    } else if request.contains("CELLULAR") {
        "cellular"
    } else if request.contains("INTERNET") {
        "any"
    } else {
        "none"
    }
}

fn build_job(b: &Block) -> Job {
    static SERVICE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*Service:\s+(\S+)"));
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| re(r"Source:\s+uid=\S+\s+user=\d+\s+pkg=(\S+)"));
    static NETWORK: LazyLock<Regex> = LazyLock::new(|| re(r"Network type:\s*(\d+)"));
    static NETWORK_REQUEST: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*Network:\s*(.+)$"));
    static REQUIRED: LazyLock<Regex> = LazyLock::new(|| re(r"Required constraints:(.*)"));
    static UNSATISFIED: LazyLock<Regex> = LazyLock::new(|| re(r"Unsatisfied constraints:(.*)"));
    static LEGACY: LazyLock<Regex> = LazyLock::new(|| re(r"Requires:\s+charging=(\w+)\s+batteryNotLow=(\w+)\s+deviceIdle=(\w+)"));
    static PERIODIC: LazyLock<Regex> = LazyLock::new(|| re(r"PERIODIC:\s+interval=(\S+)\s+flex=(\S+)"));
    static RUN_TIME: LazyLock<Regex> = LazyLock::new(|| re(r"Run time:\s+earliest=(\S+?),\s+latest=(\S+?)(?:,|\s|$)"));
    static USER: LazyLock<Regex> = LazyLock::new(|| re(r"^u(\d+)"));

    let service = labeled(&b.body, &SERVICE).map_or_else(|| b.first_line_service.clone(), |m| m[1].to_owned());
    let package = labeled(&b.body, &SOURCE).map_or_else(|| service.split('/').next().unwrap_or_default().to_owned(), |m| m[1].to_owned());
    let mut required = Vec::new();
    if let Some(m) = labeled(&b.body, &LEGACY) {
        for (flag, name) in [(&m[1], "CHARGING"), (&m[2], "BATTERY_NOT_LOW"), (&m[3], "DEVICE_IDLE")] {
            if flag == "true" {
                required.push(name.to_owned());
            }
        }
    }
    if let Some(m) = labeled(&b.body, &REQUIRED) {
        for name in constraint_names(&m[1]) {
            if !required.contains(&name) {
                required.push(name);
            }
        }
    }
    let periodic = labeled(&b.body, &PERIODIC);
    let run = labeled(&b.body, &RUN_TIME);
    Job {
        job_id: b.job_id,
        namespace: b.namespace.clone(),
        worker_class: None,
        uid: b.uid.clone(),
        user_id: USER.captures(&b.uid).and_then(|m| m[1].parse().ok()).unwrap_or(0),
        package,
        work_manager: service.ends_with(&format!("/{WORK_MANAGER_JOB_SERVICE}")),
        service,
        periodic: periodic.is_some(),
        interval_ms: periodic.as_ref().and_then(|m| duration_ms(&m[1])),
        flex_ms: periodic.as_ref().and_then(|m| duration_ms(&m[2])),
        required_constraints: required,
        unsatisfied_constraints: labeled(&b.body, &UNSATISFIED).map(|m| constraint_names(&m[1])).unwrap_or_default(),
        network_type: labeled(&b.body, &NETWORK)
            .and_then(|m| ["none", "any", "unmetered", "not-roaming", "cellular"].get(m[1].parse::<usize>().ok()?).map(|s| (*s).to_owned()))
            .or_else(|| labeled(&b.body, &NETWORK_REQUEST).map(|m| network_of_request(&m[1]).to_owned())),
        earliest_run_in_ms: run.as_ref().and_then(|m| duration_ms(&m[1])),
        latest_run_in_ms: run.as_ref().and_then(|m| duration_ms(&m[2])),
        pending: false,
        running: false,
    }
}

/// The jobs in a `dumpsys jobscheduler [<package>]` capture, `package`'s only when it is given.
/// The registered section has each job's whole body; the pending and active queues only name a job
/// (by uid and id), and set its `pending` or `running`.
pub fn parse_jobs(dump: &str, package: Option<&str>) -> Vec<Job> {
    let (blocks, queued) = collect_blocks(dump);
    let mut jobs: Vec<Job> = Vec::new();
    for block in blocks {
        let job = build_job(&block);
        if package.is_some_and(|p| p != job.package) {
            continue;
        }
        match jobs.iter_mut().find(|j| (&j.uid, j.job_id, &j.package, &j.namespace) == (&job.uid, job.job_id, &job.package, &job.namespace))
        {
            Some(known) if block.section == Section::Registered => *known = job,
            Some(_) => {}
            None => jobs.push(job),
        }
    }
    for q in queued {
        for job in jobs.iter_mut().filter(|j| j.uid == q.uid && j.job_id == q.job_id && j.namespace == q.namespace) {
            match q.section {
                Section::Pending => job.pending = true,
                Section::Active => job.running = true,
                Section::Registered | Section::Other => {}
            }
        }
    }
    jobs
}

/// The alarms in a `dumpsys alarm` capture, `package`'s only when it is given (the dump has no
/// package filter). A pending alarm prints as `<TYPE> #<n>: Alarm{<hash> type <t> [origWhen|when
/// <ms>] [whenElapsed <ms>] <package>}` followed by deeper-indented `tag=`, `window=`,
/// `repeatInterval=`, `flags=`, `whenElapsed=` and `operation=` / `listener=` lines; Android 12
/// added `origWhen` and `whenElapsed` to the header. Batches can list one alarm twice; its hash
/// identifies it.
pub fn parse_alarms(dump: &str, package: Option<&str>) -> Vec<Alarm> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"\b([A-Z_]+)\s+#\d+:\s+Alarm\{([0-9a-f]+)\s+type\s+(\d+)\s+(?:(?:origWhen|when)\s+-?\d+\s+)?(?:whenElapsed\s+(-?\d+)\s+)?(\S+)\}",
        )
    });
    static NOW: LazyLock<Regex> = LazyLock::new(|| re(r"\bnowELAPSED=(\d+)"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*tag=(.+)$"));
    static WHEN: LazyLock<Regex> = LazyLock::new(|| re(r"\bwhenElapsed=(\S+)"));
    static WINDOW: LazyLock<Regex> = LazyLock::new(|| re(r"\bwindow=(\S+)"));
    static REPEAT: LazyLock<Regex> = LazyLock::new(|| re(r"\brepeatInterval=(\d+)"));
    static FLAGS: LazyLock<Regex> = LazyLock::new(|| re(r"\bflags=0x([0-9a-fA-F]+)"));
    static OPERATION: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:operation|listener)=(.+)$"));

    let lines: Vec<&str> = dump.lines().collect();
    let now: Option<i64> = NOW.captures(dump).and_then(|m| m[1].parse().ok());
    let mut alarms: Vec<(String, Alarm)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(m) = HEADER.captures(line) else { continue };
        if package.is_some_and(|p| p != &m[5]) {
            continue;
        }
        let base = indent(line);
        let body: Vec<String> =
            lines[i + 1..].iter().take_while(|l| l.trim().is_empty() || indent(l) > base).map(|l| (*l).to_owned()).collect();
        let alarm_type = ["RTC_WAKEUP", "RTC", "ELAPSED_WAKEUP", "ELAPSED"]
            .get(m[3].parse::<usize>().unwrap_or(usize::MAX))
            .map_or_else(|| m[1].to_owned(), |t| (*t).to_owned());
        let window = labeled(&body, &WINDOW).map(|w| w[1].to_owned());
        // A listener alarm prints `operation=null`, then `listener=`.
        let operation = body
            .iter()
            .filter_map(|l| OPERATION.captures(l).map(|m| m[1].trim().to_owned()))
            .find(|o| o != "null")
            .map(|o| o.chars().take(OPERATION_MAX).collect());
        let alarm = Alarm {
            package: m[5].to_owned(),
            wakeup: alarm_type.ends_with("_WAKEUP"),
            alarm_type,
            tag: labeled(&body, &TAG).map(|t| t[1].trim().to_owned()),
            trigger_in_ms: labeled(&body, &WHEN).and_then(|w| duration_ms(&w[1])).or_else(|| {
                let at: i64 = m.get(4)?.as_str().parse().ok()?;
                Some(at - now?)
            }),
            // Android 11 prints `window=0`; Android 14 a duration (`+22m30s0ms`).
            window_ms: window.and_then(|w| w.parse().ok().or_else(|| duration_ms(&w))),
            repeat_interval_ms: labeled(&body, &REPEAT).and_then(|r| r[1].parse().ok()),
            flags: labeled(&body, &FLAGS).and_then(|f| u32::from_str_radix(&f[1], 16).ok()),
            operation,
        };
        match alarms.iter_mut().find(|(hash, _)| *hash == m[2]) {
            Some(slot) => slot.1 = alarm,
            None => alarms.push((m[2].to_owned(), alarm)),
        }
    }
    alarms.into_iter().map(|(_, a)| a).collect()
}

/// `name` if it is a package name that holds no shell metacharacter: it starts with a letter and
/// has letters, digits, `_`, `-` and `.` (the system's own jobs are `android`, with no dot).
pub fn package_arg(name: &str) -> Result<&str, String> {
    let ok = name.len() <= 255
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if ok { Ok(name) } else { Err(format!("`{name}` isn't a package name (like com.example.app, or android)")) }
}

/// `namespace` if it holds only what a JobScheduler namespace is made of, so no shell metacharacter.
pub fn namespace_arg(namespace: &str) -> Result<&str, String> {
    let ok = !namespace.is_empty()
        && namespace.len() <= 255
        && !namespace.starts_with('-')
        && namespace.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ':' | '/' | '$'));
    if ok { Ok(namespace) } else { Err(format!("`{namespace}` isn't a job namespace (like androidx.work.systemjobscheduler)")) }
}

/// One job to run now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub job_id: i64,
    pub namespace: Option<String>,
    pub user_id: Option<u32>,
}

/// `cmd jobscheduler run [-f] [-u <user>] [-n <namespace>] <package> <job id>`; `package` is a
/// checked package name, so it holds no shell metacharacter.
pub fn run_command(package: &str, job: &Target, force: bool) -> Result<String, String> {
    let mut out = String::from("cmd jobscheduler run");
    if force {
        out.push_str(" -f");
    }
    if let Some(user) = job.user_id {
        out.push_str(&format!(" -u {user}"));
    }
    if let Some(ns) = &job.namespace {
        // The namespace is in single quotes, where only a quote could end it.
        out.push_str(&format!(" -n '{}'", namespace_arg(ns)?));
    }
    Ok(format!("{out} {package} {}", job.job_id))
}

/// Which of `jobs` (one app's) `job_id` names, with the namespace and user the shell must be told.
/// A job the dump doesn't have is named as asked: the device says it isn't there.
pub fn target(jobs: &[Job], job_id: i64, namespace: Option<&str>, user: Option<u32>) -> Result<Target, String> {
    let found: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.job_id == job_id)
        .filter(|j| namespace.is_none_or(|n| j.namespace.as_deref() == Some(n)) && user.is_none_or(|u| j.user_id == u))
        .collect();
    match found[..] {
        [] => Ok(Target { job_id, namespace: namespace.map(str::to_owned), user_id: user }),
        [job] => Ok(Target { job_id, namespace: job.namespace.clone(), user_id: user.or((job.user_id != 0).then_some(job.user_id)) }),
        _ => {
            let which: Vec<String> =
                found.iter().map(|j| format!("user {}, namespace {}", j.user_id, j.namespace.as_deref().unwrap_or("none"))).collect();
            Err(format!("the app has {} jobs with id {job_id} ({}): say which with `namespace` or `user`", found.len(), which.join("; ")))
        }
    }
}

/// One piece of WorkManager work, as its `DiagnosticsWorker` logs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Work {
    pub work_id: String,
    pub worker: String,
    /// The job that will run it; none for work that is done or blocked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<i64>,
    /// ENQUEUED, RUNNING, SUCCEEDED, ...
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unique_name: Option<String>,
    pub tags: Vec<String>,
    /// The uid that logged it.
    #[serde(skip)]
    pub uid: Option<u32>,
}

/// Reads WorkManager's diagnostics from the log, each line with its uid (`-v uid`); `since` is
/// [`parse_now`]'s. Without it, what the log has already.
pub fn diagnostics_command(since: Option<&str>) -> String {
    let since = since.map(|t| format!(" -T {t}")).unwrap_or_default();
    format!("logcat -d -v brief -v uid{since} -s WM-DiagnosticsWrkr:I DiagnosticsWrkr:I")
}

/// The device's clock, as `logcat -T` takes it (`1798143723.945`), from `date +%s.%N`.
pub fn parse_now(text: &str) -> Result<String, String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match text.trim().split_once('.') {
        Some((s, ns)) if digits(s) && digits(ns) && ns.len() >= 3 => Ok(format!("{s}.{}", &ns[..3])),
        _ => Err(format!("the device's clock read as `{}`", text.trim())),
    }
}

/// The work in a [`diagnostics_command`] log. A row is `<id>\t <class>\t <job id>\t <state>\t
/// <unique name>\t <tags>\t`; a later row for the same work replaces an earlier one. The work that
/// wrote the log isn't the app's, and is left out.
pub fn parse_work(log: &str) -> Vec<Work> {
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        re(r"^(?:[VDIWEF]/[^(]*\(\s*(?:(\d+):)?\s*\d+\):)?\s*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\s*\t(.*)$")
    });
    let mut out: Vec<Work> = Vec::new();
    for m in log.lines().filter_map(|l| ROW.captures(l)) {
        let mut columns = m[3].split('\t').map(str::trim);
        let mut next = || columns.next().filter(|c| !c.is_empty() && *c != "null");
        let (Some(worker), job, Some(state), unique, tags) = (next(), next(), next(), next(), next()) else { continue };
        let work = Work {
            work_id: m[2].to_owned(),
            worker: worker.to_owned(),
            job_id: job.and_then(|j| j.parse().ok()),
            state: state.to_owned(),
            unique_name: unique.map(str::to_owned),
            tags: tags.unwrap_or_default().split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect(),
            uid: m.get(1).and_then(|u| u.as_str().parse().ok()),
        };
        out.retain(|w| w.work_id != work.work_id);
        out.push(work);
    }
    out.retain(|w| w.worker != DIAGNOSTICS_WORKER);
    out
}

/// A numeric uid as the job dump prints it: 10136 is `u0a136`.
fn dump_uid(uid: u32) -> String {
    let (user, app) = (uid / 100_000, uid % 100_000);
    if (10_000..20_000).contains(&app) { format!("u{user}a{}", app - 10_000) } else { uid.to_string() }
}

/// Gives each WorkManager job the worker class the log has for it.
pub fn name_workers(jobs: &mut [Job], work: &[Work]) {
    for job in jobs.iter_mut().filter(|j| j.work_manager) {
        let logged = work.iter().rfind(|w| w.job_id == Some(job.job_id) && w.uid.is_some_and(|u| dump_uid(u) == job.uid));
        job.worker_class = logged.map(|w| w.worker.clone());
    }
}

/// The one job of the work `name` names: a worker's class, its simple name, a tag or a unique name.
pub fn worker_job<'a>(work: &'a [Work], name: &str) -> Result<(i64, &'a Work), String> {
    let simple = |class: &str| class.rsplit(['.', '$']).next() == Some(name);
    let named: Vec<&Work> = work
        .iter()
        .filter(|w| w.worker == name || simple(&w.worker) || w.unique_name.as_deref() == Some(name) || w.tags.iter().any(|t| t == name))
        .collect();
    let list = |names: Vec<&str>| if names.is_empty() { "none".to_owned() } else { names.join(", ") };
    if named.is_empty() {
        let mut known: Vec<&str> = work.iter().map(|w| w.worker.as_str()).collect();
        known.sort_unstable();
        known.dedup();
        return Err(format!("the app has no WorkManager work named `{name}`; its workers: {}", list(known)));
    }
    let mut ready: Vec<(i64, &Work)> = named.iter().filter_map(|w| Some((w.job_id?, *w))).collect();
    ready.sort_by_key(|(id, _)| *id);
    ready.dedup_by_key(|(id, _)| *id);
    match ready[..] {
        [one] => Ok(one),
        [] => Err(format!(
            "`{name}` has no job to run (its work is {}): WorkManager schedules one for enqueued work only",
            list(named.iter().map(|w| w.state.as_str()).collect())
        )),
        _ => Err(format!(
            "`{name}` names {} jobs ({}): run one by its id, or name it by a tag or unique name",
            ready.len(),
            ready.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Why `cmd jobscheduler run` didn't start the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunRefusal {
    PermissionDenied,
    /// The job's constraints aren't met; `force` runs it anyway.
    NotReady,
    PackageNotFound,
    JobNotFound,
    Other,
}

impl RunRefusal {
    pub fn name(self) -> &'static str {
        match self {
            RunRefusal::PermissionDenied => "permission_denied",
            RunRefusal::NotReady => "job_not_ready",
            RunRefusal::PackageNotFound => "package_not_found",
            RunRefusal::JobNotFound => "job_not_found",
            RunRefusal::Other => "run_failed",
        }
    }
}

/// What `cmd jobscheduler run` printed, which exits 0 either way: `Ok(forced)` once it says
/// `Running job` (`[FORCED]` after `-f`), else why not. The reasons vary by release, so refusals
/// are classified by keyword.
pub fn parse_run(output: &str) -> Result<bool, (RunRefusal, String)> {
    static RUNNING: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bRunning job(\s+\[FORCED\])?"));
    static DENIED: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)SecurityException|Permission Denial"));
    static NOT_READY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)not ready|constraint|unsatisf|not satisf|-f\b|force"));
    static MISSING: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)not found|unknown|no such|doesn't exist|does not exist|no job|can't find|cannot find|could not find|invalid")
    });
    static NO_JOB: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)could not find job"));
    let shown = output.trim();
    if let Some(m) = RUNNING.captures(output) {
        return Ok(m.get(1).is_some());
    }
    let refusal = if DENIED.is_match(output) {
        (RunRefusal::PermissionDenied, "the shell may not run this job: cmd jobscheduler refused with a permission error")
    } else if NOT_READY.is_match(output) {
        (RunRefusal::NotReady, "the job's constraints are not satisfied; run it with force: true to bypass them")
    } else if MISSING.is_match(output) && !NO_JOB.is_match(output) && output.to_ascii_lowercase().contains("package") {
        (RunRefusal::PackageNotFound, "the package is not installed for that user")
    } else if MISSING.is_match(output) {
        (RunRefusal::JobNotFound, "the app has no job with that id; list its jobs first")
    } else {
        (RunRefusal::Other, "cmd jobscheduler run did not start the job")
    };
    Err((refusal.0, format!("{}: {}", refusal.1, if shown.is_empty() { "(no output)" } else { shown })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `dumpsys jobscheduler` on API 33: a periodic app job and a WorkManager one, then the queues
    /// that repeat the first.
    const JOBS: &str = "\
JOB MANAGER (jobscheduler)
Current time: 2026-12-08 10:00:00

  Registered 2 jobs:
  Job: #u0a123/7
    JOB #u0a123/7: 1a2b3c4 com.example.app/.SyncJobService
      u0a123 tag=*job*/com.example.app/.SyncJobService
      Source: uid=u0a123 user=0 pkg=com.example.app
      JobInfo:
        Service: com.example.app/.SyncJobService
        PERIODIC: interval=+15m0s0ms flex=+5m0s0ms
        Network type: 2
        Required constraints: CHARGING BATTERY_NOT_LOW [0x6]
      Satisfied constraints: BATTERY_NOT_LOW
      Unsatisfied constraints: CHARGING
      Run time: earliest=-3m2s100ms, latest=+11m57s900ms, original latest=+11m57s900ms
    JOB #u0a123/9: 5d6e7f8 com.example.app/androidx.work.impl.background.systemjob.SystemJobService
      Source: uid=u0a123 user=0 pkg=com.example.app
      JobInfo:
        Service: com.example.app/androidx.work.impl.background.systemjob.SystemJobService
        Network type: 1
        Required constraints: TIMING_DELAY [0x80000000]
      Unsatisfied constraints: TIMING_DELAY
      Run time: earliest=+1h2m3s4ms, latest=none, original latest=none
    JOB #1000/3: 77777 android/com.android.server.pm.DynamicCodeLoggingService
      Source: uid=1000 user=0 pkg=android
      JobInfo:
        Service: android/com.android.server.pm.DynamicCodeLoggingService
        Network: NetworkRequest [ NONE id=0, [ Capabilities: NOT_METERED&INTERNET&NOT_RESTRICTED] ]
    JOB #u10a55/1: 9a8b7c6 com.other.app/.Job
      Source: uid=u10a55 user=10 pkg=com.other.app
      JobInfo:
        Service: com.other.app/.Job

  Pending queue:
    Pending #0: 5d6e7f8 #u0a123/9 com.example.app/androidx.work.impl.background.systemjob.SystemJobService
    Pending #1: 77777 #1000/3 android/com.android.server.pm.DynamicCodeLoggingService
  Active jobs:
    Slot #0(ID=14): 1a2b3c4 #u0a123/7 com.example.app/.SyncJobService
      JobStatus{1a2b3c4 #u0a123/7 com.example.app/.SyncJobService u=0 s=10123 c=u0a123 sf=0x0 ...}
  Job history:
    Slot #9(ID=1): 5d6e7f8 #u0a123/9 com.example.app/androidx.work.impl.background.systemjob.SystemJobService
";

    #[test]
    fn durations_read_as_milliseconds() {
        assert_eq!(duration_ms("+1h2m3s4ms"), Some(3_723_004));
        assert_eq!(duration_ms("-5s"), Some(-5_000));
        assert_eq!(duration_ms("+2d"), Some(172_800_000));
        assert_eq!(duration_ms("0"), Some(0));
        assert_eq!(duration_ms("none"), None);
        assert_eq!(duration_ms("unspecified"), None);
        assert_eq!(duration_ms(""), None);
        assert_eq!(duration_ms("+99999999999999999999d"), None);
    }

    #[test]
    fn an_apps_jobs_carry_their_constraints_times_and_queue_state() {
        let jobs = parse_jobs(JOBS, Some("com.example.app"));
        assert_eq!(jobs.iter().map(|j| j.job_id).collect::<Vec<_>>(), [7, 9], "queue entries add state, not rows");
        let sync = &jobs[0];
        assert_eq!((sync.service.as_str(), sync.user_id, sync.work_manager), ("com.example.app/.SyncJobService", 0, false));
        assert_eq!((sync.periodic, sync.interval_ms, sync.flex_ms), (true, Some(900_000), Some(300_000)));
        assert_eq!(sync.required_constraints, ["CHARGING", "BATTERY_NOT_LOW"]);
        assert_eq!(sync.unsatisfied_constraints, ["CHARGING"]);
        assert_eq!(sync.network_type.as_deref(), Some("unmetered"));
        assert_eq!((sync.earliest_run_in_ms, sync.latest_run_in_ms), (Some(-182_100), Some(717_900)));
        assert_eq!((sync.pending, sync.running), (false, true));
        let work = &jobs[1];
        assert!(work.work_manager && !work.periodic && (work.pending && !work.running), "{work:?}");
        assert_eq!((work.earliest_run_in_ms, work.latest_run_in_ms), (Some(3_723_004), None));
        assert_eq!(work.network_type.as_deref(), Some("any"));
    }

    #[test]
    fn jobs_of_every_app_and_user_without_a_filter() {
        let jobs = parse_jobs(JOBS, None);
        assert_eq!(jobs.len(), 4);
        let other = jobs.iter().find(|j| j.package == "com.other.app").expect("other");
        assert_eq!((other.user_id, other.job_id), (10, 1));
        assert!(parse_jobs(JOBS, Some("com.missing")).is_empty());
        assert!(parse_jobs("", None).is_empty());
        assert!(parse_jobs("Can't find service: jobscheduler", None).is_empty());
    }

    #[test]
    fn the_queues_set_state_from_their_own_format_and_the_history_doesnt() {
        let all = parse_jobs(JOBS, None);
        let state = |id: i64, pkg: &str| {
            let j = all.iter().find(|j| j.job_id == id && j.package == pkg).expect("job");
            (j.pending, j.running)
        };
        assert_eq!(state(7, "com.example.app"), (false, true), "`Slot #0(ID=14)` names it on the JobStatus line under it");
        assert_eq!(state(9, "com.example.app"), (true, false), "`Pending #0: <hash> #uid/id`; the job history isn't a queue");
        assert_eq!(state(3, "android"), (true, false), "a system uid prints as a number");
        assert_eq!(state(1, "com.other.app"), (false, false));
    }

    #[test]
    fn the_systems_own_jobs_have_a_dotless_package() {
        let system = parse_jobs(JOBS, Some("android"));
        assert_eq!(system.len(), 1);
        assert_eq!((system[0].user_id, system[0].network_type.as_deref()), (0, Some("unmetered")), "a NetworkRequest, not a number");
        assert_eq!(package_arg("android"), Ok("android"));
        assert_eq!(package_arg("com.example.app-1"), Ok("com.example.app-1"));
        for bad in ["", "1abc", "a b", "a;reboot", "a$(x)", "a'b", "-f"] {
            assert!(package_arg(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_package_comes_from_the_service_when_the_source_line_is_missing() {
        let jobs = parse_jobs("  JOB #u0a1/3: abc com.a.b/.J\n    JobInfo:\n      Service: com.a.b/.J\n", None);
        assert_eq!(jobs[0].package, "com.a.b");
    }

    #[test]
    fn the_older_requirements_line_names_its_constraints() {
        let dump = "  JOB #u0a1/3: abc com.a.b/.J\n    Source: uid=u0a1 user=0 pkg=com.a.b\n    Requires: charging=true batteryNotLow=false deviceIdle=true\n";
        assert_eq!(parse_jobs(dump, None)[0].required_constraints, ["CHARGING", "DEVICE_IDLE"]);
    }

    /// `dumpsys alarm` on API 34, and an older header, a listener alarm and another app's.
    const ALARMS: &str = "\
Current Alarm Manager state:
  nowRTC=1796724000000=2026-12-08 10:00:00.000 nowELAPSED=5000000

  Pending alarm batches: 2
  Batch{9d8c7b6 num=2 start=5120000 end=5420000 flgs=0x1}:
    RTC_WAKEUP #0: Alarm{1f2e3d4 type 0 origWhen 1796724120000 whenElapsed 5120000 com.example.app}
      tag=*walarm*:com.example.app.SYNC
      type=0 origWhen=2026-12-08 10:02:00.000 window=+5m0s0ms repeatInterval=900000 count=0 flags=0x1
      policyWhenElapsed: requester=+2m0s0ms app_standby=-5m0s0ms
      whenElapsed=+2m0s0ms maxWhenElapsed=+7m0s0ms
      operation=PendingIntent{a1b2c3d: PendingIntentRecord{e4f5a6b com.example.app broadcastIntent}}
    ELAPSED #1: Alarm{7a8b9c0 type 3 whenElapsed 5420000 com.example.app}
      tag=*alarm*:com.example.app.IDLE
      type=3 window=0 repeatInterval=0 count=0 flags=0x0
      operation=null
      listener=android.app.AlarmManager$ListenerWrapper@3c4d5e6
  Batch{1111111 num=1 start=6000000 end=6000000 flgs=0x0}:
    RTC #0: Alarm{2222222 type 1 when 1796724900000 com.other.app}
      tag=*alarm*:com.other.app.X
  Alarm stats:
    com.example.app +10ms running, 1 wakeups:
";

    #[test]
    fn an_apps_pending_alarms_with_their_timing_and_operation() {
        let alarms = parse_alarms(ALARMS, Some("com.example.app"));
        assert_eq!(alarms.len(), 2);
        let sync = &alarms[0];
        assert_eq!((sync.alarm_type.as_str(), sync.wakeup), ("RTC_WAKEUP", true));
        assert_eq!(sync.tag.as_deref(), Some("*walarm*:com.example.app.SYNC"));
        assert_eq!(
            (sync.trigger_in_ms, sync.window_ms, sync.repeat_interval_ms, sync.flags),
            (Some(120_000), Some(300_000), Some(900_000), Some(1))
        );
        assert!(sync.operation.as_deref().is_some_and(|o| o.starts_with("PendingIntent{a1b2c3d")), "{sync:?}");
        let idle = &alarms[1];
        assert_eq!((idle.alarm_type.as_str(), idle.wakeup), ("ELAPSED", false));
        assert_eq!(idle.trigger_in_ms, Some(420_000), "no whenElapsed line: the header's less nowELAPSED");
        assert_eq!((idle.window_ms, idle.repeat_interval_ms), (Some(0), Some(0)));
        assert_eq!(idle.operation.as_deref(), Some("android.app.AlarmManager$ListenerWrapper@3c4d5e6"), "the listener, not operation=null");
    }

    #[test]
    fn alarms_of_every_app_and_the_pre_android_12_header() {
        let all = parse_alarms(ALARMS, None);
        assert_eq!(all.len(), 3);
        let old = all.iter().find(|a| a.package == "com.other.app").expect("other");
        assert_eq!(old.alarm_type, "RTC");
        assert_eq!(old.trigger_in_ms, None, "`when` is wall time: no elapsed time to read");
        assert!(parse_alarms("Current Alarm Manager state:\n", None).is_empty());
    }

    #[test]
    fn an_alarm_listed_in_two_batches_is_one_alarm() {
        let twice = format!("{ALARMS}{ALARMS}");
        assert_eq!(parse_alarms(&twice, Some("com.example.app")).len(), 2);
    }

    #[test]
    fn the_run_command_forces_only_when_asked() {
        let job = |job_id, namespace: Option<&str>, user_id| Target { job_id, namespace: namespace.map(str::to_owned), user_id };
        let command = |j: Target, force| run_command("com.example.app", &j, force);
        assert_eq!(command(job(7, None, None), false).as_deref(), Ok("cmd jobscheduler run com.example.app 7"));
        assert_eq!(command(job(-3, None, None), true).as_deref(), Ok("cmd jobscheduler run -f com.example.app -3"));
        assert_eq!(
            command(job(5, Some("androidx.work.systemjobscheduler"), Some(10)), false).as_deref(),
            Ok("cmd jobscheduler run -u 10 -n 'androidx.work.systemjobscheduler' com.example.app 5")
        );
        for bad in ["", "a b", "a'; reboot", "-f", "a$(x)"] {
            assert!(command(job(5, Some(bad), None), false).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_started_job_says_whether_it_was_forced() {
        assert_eq!(parse_run("Running job\n"), Ok(false));
        assert_eq!(parse_run("Running job [FORCED]\n"), Ok(true));
    }

    #[test]
    fn a_refused_run_is_classified_from_its_text() {
        let why = |out: &str| parse_run(out).expect_err("refused");
        assert_eq!(why("Error: java.lang.SecurityException: Permission Denial").0, RunRefusal::PermissionDenied);
        assert_eq!(why("Job 7 not ready (constraints unsatisfied); use -f to force").0, RunRefusal::NotReady);
        assert_eq!(why("Package com.nope not found").0, RunRefusal::PackageNotFound);
        assert_eq!(why("Job not found").0, RunRefusal::JobNotFound);
        assert_eq!(why("Could not find job 21 in package com.a.b / user 0").0, RunRefusal::JobNotFound, "API 36's words");
        let other = why("");
        assert_eq!(other.0, RunRefusal::Other);
        assert!(other.1.contains("(no output)"), "{}", other.1);
        assert_eq!(RunRefusal::NotReady.name(), "job_not_ready");
    }

    /// API 36 (measured): WorkManager's jobs are in a namespace, which stands where the `#` did.
    const NAMESPACED: &str = "\
  Registered 2 jobs:
  JOB androidx.work.systemjobscheduler:u0a136/5: 9404f21 @androidx.work.systemjobscheduler@com.google.android.apps.safetyhub/androidx.work.impl.background.systemjob.SystemJobService
    u0a136 tag=*job*r/@androidx.work.systemjobscheduler@com.google.android.apps.safetyhub/androidx.work.impl.background.systemjob.SystemJobService
    Source: uid=u0a136 user=0 pkg=com.google.android.apps.safetyhub
    JobInfo:
      Service: com.google.android.apps.safetyhub/androidx.work.impl.background.systemjob.SystemJobService
  JOB #u0a136/5: c342337 com.google.android.apps.safetyhub/.ScheduledTaskService
    Source: uid=u0a136 user=0 pkg=com.google.android.apps.safetyhub
Pending queue:
  Pending #0: 9404f21 androidx.work.systemjobscheduler:u0a136/5 @androidx.work.systemjobscheduler@com.google.android.apps.safetyhub/x
Active jobs:
  Slot #0(ID=1590176): c342337 #u0a136/5 com.google.android.apps.safetyhub/.ScheduledTaskService
";

    /// WorkManager's diagnostics in the log on API 36, with uids (`-v brief -v uid`).
    const LOG: &str = "--------- beginning of main\n\
I/WM-DiagnosticsWrkr(10136: 7009): Recently completed work:\n\
I/WM-DiagnosticsWrkr(10136: 7009): \n\
I/WM-DiagnosticsWrkr(10136: 7009):  Id \t Class Name\t Job Id\t State\t Unique Name\t Tags\t\n\
I/WM-DiagnosticsWrkr(10136: 7009): 1a460175-08cc-4b16-816c-fef9a6f287be\t com.a.Startup\t null\t SUCCEEDED\t once\t com.a.Startup\t\n\
I/WM-DiagnosticsWrkr(10136: 7009): 716a4778-8737-4712-ac83-9d8a05971d41\t androidx.work.impl.workers.DiagnosticsWorker\t 34\t RUNNING\t \t androidx.work.impl.workers.DiagnosticsWorker\t\n\
I/WM-DiagnosticsWrkr(10136: 7009): a6f58c17-cc65-4c13-87c1-b9dab378dca6\t com.a.Sync\t 5\t ENQUEUED\t SyncTask\t com.a.Sync,nightly\t\n\
I/WM-DiagnosticsWrkr(10136: 7009): 36c85714-bccd-48a5-a4b3-abb9226a570d\t com.a.Sync\t 22\t ENQUEUED\t SyncTask1_\t com.a.Sync,hourly\t\n";

    #[test]
    fn a_namespaced_job_is_listed_beside_the_apps_own_of_the_same_id() {
        let mut jobs = parse_jobs(NAMESPACED, Some("com.google.android.apps.safetyhub"));
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].namespace.as_deref(), Some("androidx.work.systemjobscheduler"));
        assert!(jobs[0].work_manager && jobs[0].service.starts_with("com.google"), "{jobs:?}");
        assert_eq!((jobs[0].pending, jobs[0].running, jobs[1].pending, jobs[1].running), (true, false, false, true));
        name_workers(&mut jobs, &parse_work(LOG));
        assert_eq!((jobs[0].worker_class.as_deref(), jobs[1].worker_class.as_deref()), (Some("com.a.Sync"), None));

        let e = target(&jobs, 5, None, None).expect_err("two");
        assert!(e.contains("2 jobs with id 5") && e.contains("`namespace`"), "{e}");
        let ns = "androidx.work.systemjobscheduler";
        assert_eq!(target(&jobs, 5, Some(ns), None), Ok(Target { job_id: 5, namespace: Some(ns.into()), user_id: None }));
        assert_eq!(target(&jobs[..1], 5, None, None).map(|t| t.namespace), Ok(Some(ns.into())), "found without being told");
        assert_eq!(target(&jobs, 9, None, None), Ok(Target { job_id: 9, namespace: None, user_id: None }));
    }

    #[test]
    fn work_is_read_from_the_log_and_named_by_class_tag_or_unique_name() {
        let work = parse_work(LOG);
        assert_eq!(work.iter().map(|w| w.job_id).collect::<Vec<_>>(), [None, Some(5), Some(22)], "the log's own worker isn't the app's");
        assert_eq!((work[1].tags.len(), work[1].unique_name.as_deref(), work[1].uid), (2, Some("SyncTask"), Some(10_136)));
        assert_eq!(worker_job(&work, "nightly").map(|(id, _)| id), Ok(5));
        assert_eq!(worker_job(&work, "SyncTask1_").map(|(id, _)| id), Ok(22));
        for (name, says) in [("Sync", "names 2 jobs (5, 22)"), ("Startup", "SUCCEEDED"), ("Nope", "com.a.Startup, com.a.Sync")] {
            let e = worker_job(&work, name).expect_err(name);
            assert!(e.contains(says), "{e}");
        }
        let again = "a6f58c17-cc65-4c13-87c1-b9dab378dca6\t com.a.Sync\t 5\t RUNNING\t null\t com.a.Sync\t";
        let work = parse_work(&format!("{LOG}{again}"));
        assert_eq!(work.iter().filter(|w| w.job_id == Some(5)).map(|w| w.state.as_str()).collect::<Vec<_>>(), ["RUNNING"]);
        assert_eq!(parse_now("1798143723.945709927\n").as_deref(), Ok("1798143723.945"));
        assert!(parse_now("1798143723.%N").is_err());
    }
}
