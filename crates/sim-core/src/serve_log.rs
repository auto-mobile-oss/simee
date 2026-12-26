//! Logs of the long-running servers, `simee serve` and `simee mcp` (#4242): a format (`text` or
//! `json`), a sink (`stderr`, `file` or `both`), a level filter in `RUST_LOG` directive syntax and a
//! log directory, from flags or `SIMEE_LOG_*` environment variables.
//!
//! The pure half is the settings ([`Settings::resolve`]), the filter ([`Filter`]) and the line
//! ([`render`]). The process's logger ([`init`], [`emit`]) is the thin half: before `init` a line
//! goes to stderr as text at `info`, which is what the servers did before they had settings.
//! Nothing here writes to stdout: in `simee mcp` stdout is the protocol.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value};

pub const FORMAT_ENV: &str = "SIMEE_LOG_FORMAT";
pub const SINK_ENV: &str = "SIMEE_LOG_SINK";
pub const LEVEL_ENV: &str = "SIMEE_LOG_LEVEL";
pub const DIR_ENV: &str = "SIMEE_LOG_DIR";

/// A line's severity, most severe first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Trace => "trace",
        }
    }

    /// `None` for `off`.
    fn parse(text: &str) -> Result<Option<Level>, String> {
        Ok(Some(match text.trim().to_ascii_lowercase().as_str() {
            "error" => Level::Error,
            "warn" | "warning" => Level::Warn,
            "info" => Level::Info,
            "debug" => Level::Debug,
            "trace" => Level::Trace,
            "off" | "none" => return Ok(None),
            other => return Err(format!("`{other}` is not a log level (error, warn, info, debug, trace or off)")),
        }))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sink {
    #[default]
    Stderr,
    File,
    Both,
}

impl Sink {
    fn stderr(self) -> bool {
        self != Sink::File
    }
    fn file(self) -> bool {
        self != Sink::Stderr
    }
}

/// `RUST_LOG`-style directives: `info`, `warn,sim_mcp=debug`, `off,sim_api::farm=trace`. A bare
/// level sets the default (`info` when none is given); `target=level` sets a target and what is
/// under it (`::`-separated, `-` and `_` alike). The longest matching target wins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    default: Option<Level>,
    targets: Vec<(String, Option<Level>)>,
}

impl Default for Filter {
    fn default() -> Filter {
        Filter { default: Some(Level::Info), targets: Vec::new() }
    }
}

fn norm(target: &str) -> String {
    target.trim().replace('-', "_")
}

impl Filter {
    pub fn parse(text: &str) -> Result<Filter, String> {
        let mut filter = Filter::default();
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((target, level)) if !target.trim().is_empty() => {
                    filter.targets.push((norm(target), Level::parse(level)?));
                }
                Some(_) => return Err(format!("`{part}` names no target before `=`")),
                None => filter.default = Level::parse(part)?,
            }
        }
        Ok(filter)
    }

    pub fn allows(&self, level: Level, target: &str) -> bool {
        let target = norm(target);
        let under = |prefix: &str| target == prefix || target.strip_prefix(prefix).is_some_and(|rest| rest.starts_with("::"));
        let cap = self.targets.iter().filter(|(t, _)| under(t)).max_by_key(|(t, _)| t.len()).map_or(self.default, |(_, l)| *l);
        cap.is_some_and(|max| level <= max)
    }
}

/// What was asked on the command line; each `None` falls back to the environment, then the default.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub format: Option<String>,
    pub sink: Option<String>,
    pub level: Option<String>,
    pub dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub format: Format,
    pub sink: Sink,
    pub filter: Filter,
    /// The directory of the log file; the caller's default when `None` and the sink needs one.
    pub dir: Option<PathBuf>,
    /// Whether a flag or variable gave any of them: somebody keeps this log.
    pub chosen: bool,
}

impl Settings {
    /// Flags over `SIMEE_LOG_*` over the defaults (text, stderr, `info`). A value that doesn't
    /// parse is an error naming where it came from, never a silent default.
    pub fn resolve(flags: &Flags, env: impl Fn(&str) -> Option<String>) -> Result<Settings, String> {
        let pick = |flag: &Option<String>, var: &'static str, flag_name: &str| {
            flag.clone().map(|v| (v, format!("--{flag_name}"))).or_else(|| env(var).filter(|v| !v.is_empty()).map(|v| (v, var.to_owned())))
        };
        let mut s = Settings::default();
        if let Some((v, from)) = pick(&flags.format, FORMAT_ENV, "log-format") {
            s.format = match v.trim().to_ascii_lowercase().as_str() {
                "text" => Format::Text,
                "json" => Format::Json,
                other => return Err(format!("{from}: `{other}` is not a log format (text or json)")),
            };
        }
        if let Some((v, from)) = pick(&flags.sink, SINK_ENV, "log-sink") {
            s.sink = match v.trim().to_ascii_lowercase().as_str() {
                "stderr" => Sink::Stderr,
                "file" => Sink::File,
                "both" => Sink::Both,
                other => return Err(format!("{from}: `{other}` is not a log sink (stderr, file or both)")),
            };
        }
        if let Some((v, from)) = pick(&flags.level, LEVEL_ENV, "log-level") {
            s.filter = Filter::parse(&v).map_err(|e| format!("{from}: {e}"))?;
        }
        s.dir = flags.dir.clone().or_else(|| env(DIR_ENV).filter(|v| !v.is_empty()).map(PathBuf::from));
        let given = |flag: &Option<String>, var: &str| flag.is_some() || env(var).is_some_and(|v| !v.is_empty());
        s.chosen = s.dir.is_some() || given(&flags.format, FORMAT_ENV) || given(&flags.sink, SINK_ENV) || given(&flags.level, LEVEL_ENV);
        Ok(s)
    }
}

/// One line to write.
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub unix_ms: u64,
    pub level: Level,
    pub target: &'a str,
    pub message: &'a str,
    /// `device`, `method`, `session`, `lease` and the like; a JSON line carries those given.
    pub fields: &'a [(&'a str, Value)],
}

/// The line, without its newline. Text is the message as the servers always printed it, then the
/// fields as `key=value` (a `debug` or `trace` line is marked); JSON is one object with `time`,
/// `level`, `target`, `message` and the fields.
pub fn render(format: Format, e: &Entry) -> String {
    match format {
        Format::Text => {
            let mut line = match e.level {
                Level::Debug | Level::Trace => format!("{}: {}", e.level.name(), e.message),
                _ => e.message.to_owned(),
            };
            for (k, v) in e.fields {
                let _ = match v.as_str() {
                    // A name that would break the line, or run into the next field, is quoted.
                    Some(s) if !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control() || c == '"') => {
                        write!(line, " {k}={s}")
                    }
                    _ => write!(line, " {k}={v}"),
                };
            }
            line
        }
        Format::Json => {
            let mut o = Map::new();
            o.insert("time".into(), Value::from(crate::clock::iso8601(e.unix_ms)));
            o.insert("level".into(), Value::from(e.level.name()));
            o.insert("target".into(), Value::from(e.target));
            o.insert("message".into(), Value::from(e.message));
            for (k, v) in e.fields {
                // The fixed keys stay what they say.
                if !matches!(*k, "time" | "level" | "target" | "message") {
                    o.insert((*k).to_owned(), v.clone());
                }
            }
            Value::Object(o).to_string()
        }
    }
}

/// The file a server's log goes to, in `dir`.
pub fn file_in(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

struct Logger {
    settings: Settings,
    file: Mutex<Option<std::fs::File>>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Makes `settings` the process's, writing the file (when the sink has one) to `file`, created
/// with its directory. An error leaves the logger unset, so lines keep going to stderr as text.
pub fn init(settings: Settings, file: Option<&Path>) -> std::io::Result<()> {
    let handle = match file.filter(|_| settings.sink.file()) {
        Some(path) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            Some(std::fs::OpenOptions::new().create(true).append(true).open(path)?)
        }
        None if settings.sink.file() => return Err(std::io::Error::other("the log sink needs a file")),
        None => None,
    };
    LOGGER.set(Logger { settings, file: Mutex::new(handle) }).map_err(|_| std::io::Error::other("the logger is already set"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether this process set a logger up (a server) and it keeps `target`'s lines of `level`: for a
/// line only servers write, or one that costs something to make.
pub fn on(level: Level, target: &str) -> bool {
    LOGGER.get().is_some_and(|l| l.settings.filter.allows(level, target))
}

/// Whether this process's log settings were chosen, not all left at their defaults.
pub fn chosen() -> bool {
    LOGGER.get().is_some_and(|l| l.settings.chosen)
}

/// Whether the process's logger writes JSON lines, so nothing else may go to stderr.
pub fn is_json() -> bool {
    LOGGER.get().is_some_and(|l| l.settings.format == Format::Json)
}

/// Logs a panic, for the process's panic hook. False when the default hook should print it: no
/// logger, or one that writes text to stderr, where the default's text is as good.
pub fn log_panic(info: &std::panic::PanicHookInfo) -> bool {
    if !LOGGER.get().is_some_and(|l| l.settings.format == Format::Json || l.settings.sink == Sink::File) {
        return false;
    }
    let payload = info.payload();
    let said = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    let thread = std::thread::current();
    let mut fields = vec![("thread", Value::from(thread.name().unwrap_or("<unnamed>")))];
    if let Some(at) = info.location() {
        fields.push(("location", Value::from(at.to_string())));
    }
    // Only with `RUST_BACKTRACE` set, as the default hook does.
    let trace = std::backtrace::Backtrace::capture();
    if trace.status() == std::backtrace::BacktraceStatus::Captured {
        fields.push(("backtrace", Value::from(trace.to_string())));
    }
    emit(Level::Error, "panic", &format!("panicked: {}", said.unwrap_or("Box<dyn Any>")), &fields);
    true
}

/// Writes one line if the filter lets it through. Never panics and never touches stdout.
pub fn emit(level: Level, target: &str, message: &str, fields: &[(&str, Value)]) {
    let fallback;
    let logger = match LOGGER.get() {
        Some(l) => l,
        None => {
            fallback = Logger { settings: Settings::default(), file: Mutex::new(None) };
            &fallback
        }
    };
    if !logger.settings.filter.allows(level, target) {
        return;
    }
    let mut line = render(logger.settings.format, &Entry { unix_ms: now_ms(), level, target, message, fields });
    line.push('\n');
    if logger.settings.sink.stderr() {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
    if let Some(file) = logger.file.lock().ok().as_mut().and_then(|f| f.as_mut()) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn error(target: &str, message: &str) {
    emit(Level::Error, target, message, &[]);
}
pub fn warn(target: &str, message: &str) {
    emit(Level::Warn, target, message, &[]);
}
pub fn info(target: &str, message: &str) {
    emit(Level::Info, target, message, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn defaults_are_todays_text_on_stderr_at_info() {
        let s = Settings::resolve(&Flags::default(), env(&[])).expect("ok");
        assert_eq!((s.format, s.sink, s.dir, s.chosen), (Format::Text, Sink::Stderr, None, false));
        assert!(s.filter.allows(Level::Info, "x") && !s.filter.allows(Level::Debug, "x"));
    }

    #[test]
    fn flags_beat_the_environment_and_errors_name_their_source() {
        let flags = Flags { format: Some("json".into()), ..Flags::default() };
        let s = Settings::resolve(&flags, env(&[(FORMAT_ENV, "text"), (SINK_ENV, "both"), (DIR_ENV, "/var/log/simee")])).expect("ok");
        assert_eq!((s.format, s.sink, s.dir), (Format::Json, Sink::Both, Some("/var/log/simee".into())));
        let err = Settings::resolve(&Flags::default(), env(&[(SINK_ENV, "syslog")])).expect_err("refused");
        assert!(err.contains(SINK_ENV) && err.contains("syslog"), "{err}");
        let err = Settings::resolve(&Flags { level: Some("loud".into()), ..Flags::default() }, env(&[])).expect_err("refused");
        assert!(err.contains("--log-level"), "{err}");
    }

    #[test]
    fn any_setting_given_is_a_choice_even_the_default_one() {
        for var in [FORMAT_ENV, SINK_ENV, LEVEL_ENV, DIR_ENV] {
            let value = if var == FORMAT_ENV {
                "text"
            } else if var == SINK_ENV {
                "stderr"
            } else {
                "info"
            };
            assert!(Settings::resolve(&Flags::default(), |k| (k == var).then(|| value.to_owned())).expect("ok").chosen, "{var}");
            assert!(!Settings::resolve(&Flags::default(), |k| (k == var).then(String::new)).expect("ok").chosen, "{var} empty");
        }
        assert!(Settings::resolve(&Flags { level: Some("info".into()), ..Flags::default() }, env(&[])).expect("ok").chosen);
    }

    #[test]
    fn filter_reads_rust_log_directives() {
        let f = Filter::parse("warn,sim_mcp=debug,sim-mcp::http=off").expect("ok");
        assert!(f.allows(Level::Warn, "sim_api") && !f.allows(Level::Info, "sim_api"));
        assert!(f.allows(Level::Debug, "sim_mcp::audit") && !f.allows(Level::Trace, "sim_mcp"));
        assert!(!f.allows(Level::Error, "sim_mcp::http::tls"), "the longest target wins");
        assert!(f.allows(Level::Debug, "sim_mcp") && !f.allows(Level::Debug, "sim_mcpx"), "a prefix is a path, not letters");
        assert!(!Filter::parse("off").expect("ok").allows(Level::Error, "a"));
        assert!(Filter::parse("=debug").is_err() && Filter::parse("sim=noisy").is_err());
    }

    #[test]
    fn text_is_the_message_and_json_is_one_object() {
        let fields = [
            ("device", Value::from("Pixel 9")),
            ("method", Value::from("tap")),
            ("elapsed_ms", Value::from(12)),
            ("level", Value::from("spoofed")),
        ];
        let e = Entry {
            unix_ms: 1_700_000_000_123,
            level: Level::Warn,
            target: "sim_api",
            message: "simee: it \"broke\"\nbadly",
            fields: &fields,
        };
        assert_eq!(render(Format::Text, &Entry { fields: &[], ..e }), e.message);
        assert_eq!(
            render(Format::Text, &Entry { message: "m", ..e }),
            "m device=\"Pixel 9\" method=tap elapsed_ms=12 level=spoofed",
            "a name with a space is quoted"
        );
        let v: Value = serde_json::from_str(&render(Format::Json, &e)).expect("ok");
        assert_eq!(v["time"], "2023-11-14T22:13:20.123Z");
        assert_eq!((v["level"].as_str(), v["target"].as_str(), v["message"].as_str()), (Some("warn"), Some("sim_api"), Some(e.message)));
        assert_eq!((v["device"].as_str(), v["method"].as_str(), v["elapsed_ms"].as_u64()), (Some("Pixel 9"), Some("tap"), Some(12)));
        assert!(!render(Format::Json, &e).contains('\n'), "one line");
        let d = Entry { level: Level::Debug, ..e };
        assert!(render(Format::Text, &d).starts_with("debug: "));
    }

    #[test]
    fn sink_choices() {
        assert!(Sink::Both.stderr() && Sink::Both.file() && !Sink::File.stderr() && !Sink::Stderr.file());
        assert_eq!(file_in(Path::new("/d"), "serve.log"), Path::new("/d/serve.log"));
    }
}
