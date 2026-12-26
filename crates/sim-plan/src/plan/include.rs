//! `include:` (#4117): a step that runs another plan's steps in its place, with parameters.
//!
//! ```yaml
//! - include: flows/login.yaml     # relative to the including plan's directory
//!   params: { user: ada }         # `${user}` in the included steps
//! ```
//!
//! [`Plan::parse`] keeps an `include` step as written (and [`Plan::map`] refuses it, naming the
//! tool); [`Plan::expand_includes`] replaces each with the included plan's steps, depth first. An
//! expanded step carries `source`, the plan file it came from (relative to the plan root), and the
//! included plan's `requires:` and the include step's `when:` as guards.
//!
//! Where files come from is a [`Loader`]: [`FsLoader`] reads a directory tree and never leaves it;
//! a test supplies a map. A path is resolved here, lexically, against the including plan's
//! directory, so a loader only sees root-relative ids with `/`. Refused: an absolute path, a `..`
//! that climbs out of the root, a cycle (the chain is in the error), and more than
//! [`MAX_INCLUDE_DEPTH`] levels. [`FsLoader`] also resolves symlinks and refuses one whose target
//! is outside the root.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::cond::Guard;
use super::{MAX_STEPS, Plan, PlanDevice, PlanError, Pos, Step, invalid};

/// The most plans an include chain may nest: the plan itself and this many below it.
pub const MAX_INCLUDE_DEPTH: usize = 8;

/// The largest plan file a loader reads.
pub const MAX_PLAN_BYTES: u64 = 1 << 20;

/// Where included plans come from. `id` is a normalized root-relative path with `/` separators.
pub trait Loader {
    fn read(&mut self, id: &str) -> Result<String, String>;
}

/// A directory tree as a [`Loader`]: nothing outside `root` is read, symlinks included.
pub struct FsLoader {
    root: PathBuf,
}

impl FsLoader {
    /// `root` must exist; it is the plan root.
    pub fn new(root: &Path) -> Result<FsLoader, String> {
        let root = root.canonicalize().map_err(|e| format!("plan root `{}`: {e}", root.display()))?;
        Ok(FsLoader { root })
    }

    /// `path` as a root-relative id: an absolute path must be inside the root.
    pub fn id_of(&self, path: &Path) -> Result<String, String> {
        let rel = if path.is_absolute() {
            let canonical = path.canonicalize().map_err(|e| format!("`{}`: {e}", path.display()))?;
            canonical
                .strip_prefix(&self.root)
                .map(Path::to_path_buf)
                .map_err(|_| format!("`{}` is outside the plan root", path.display()))?
        } else {
            path.to_path_buf()
        };
        let text = rel.to_str().ok_or("a plan path is UTF-8")?.replace('\\', "/");
        resolve("", &text)
    }
}

impl Loader for FsLoader {
    fn read(&mut self, id: &str) -> Result<String, String> {
        let real = self.root.join(id).canonicalize().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("`{id}` does not exist"),
            _ => format!("`{id}`: {e}"),
        })?;
        if !real.starts_with(&self.root) {
            return Err(format!("`{id}` is outside the plan root (a symlink leaves it)"));
        }
        let meta = std::fs::metadata(&real).map_err(|e| format!("`{id}`: {e}"))?;
        if !meta.is_file() {
            return Err(format!("`{id}` is not a file"));
        }
        if meta.len() > MAX_PLAN_BYTES {
            return Err(format!("`{id}` is {} bytes: a plan file has at most {MAX_PLAN_BYTES}", meta.len()));
        }
        std::fs::read_to_string(&real).map_err(|e| format!("`{id}`: {e}"))
    }
}

/// `rel` against the directory `dir` (root-relative, `/`-separated, `""` for the root), normalized.
/// Refuses an absolute path and a `..` above the root.
pub fn resolve(dir: &str, rel: &str) -> Result<String, String> {
    if rel.is_empty() {
        return Err("the path is empty".into());
    }
    if rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':') || rel.contains('\0') {
        return Err(format!("`{rel}` is not relative to the including plan"));
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(format!("`{rel}` climbs out of the plan root"));
                }
            }
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err(format!("`{rel}` names the plan root, not a file"));
    }
    Ok(parts.join("/"))
}

fn dir_of(id: &str) -> &str {
    id.rsplit_once('/').map_or("", |(d, _)| d)
}

impl Plan {
    /// Read the plan `file` (a path under `root`, or relative to it) and expand its includes.
    pub fn load(root: &Path, file: &Path) -> Result<Plan, PlanError> {
        let mut loader = FsLoader::new(root).map_err(|m| invalid(Pos::default(), m))?;
        let id = loader.id_of(file).map_err(|m| invalid(Pos::default(), m))?;
        let text = loader.read(&id).map_err(|m| invalid(Pos::default(), m))?;
        Plan::parse(&text).map_err(|e| in_file(&id, e))?.expand_includes(&id, &mut loader)
    }

    /// Replace every `include` step with the steps of the plan it names. `id` is this plan's
    /// root-relative path: the base its includes resolve against, and the start of a cycle chain.
    pub fn expand_includes(mut self, id: &str, loader: &mut dyn Loader) -> Result<Plan, PlanError> {
        let steps = std::mem::take(&mut self.steps);
        let mut out = Vec::with_capacity(steps.len());
        let mut secrets = self.secret_parameters.clone();
        let mut cx = Cx { host: &self.devices, loader, stack: vec![id.to_string()], secrets: &mut secrets };
        expand(steps, id, &[], &mut cx, &mut out)?;
        self.steps = out;
        self.secret_parameters = secrets;
        Ok(self)
    }
}

struct Cx<'a> {
    host: &'a [PlanDevice],
    loader: &'a mut dyn Loader,
    /// The files being expanded, outermost first.
    stack: Vec<String>,
    /// The including plan's secrets, grown by those of every included plan.
    secrets: &'a mut Vec<String>,
}

fn in_file(id: &str, mut e: PlanError) -> PlanError {
    e.message = format!("{id}: {}", e.message);
    e
}

fn expand(steps: Vec<Step>, file: &str, inherited: &[Guard], cx: &mut Cx<'_>, out: &mut Vec<Step>) -> Result<(), PlanError> {
    for mut step in steps {
        let mut guards = inherited.to_vec();
        guards.append(&mut step.guards);
        let Some(path) = step.include.clone() else {
            step.guards = guards;
            if out.len() >= MAX_STEPS {
                return Err(invalid(step.at, format!("the expanded plan has more than {MAX_STEPS} steps")));
            }
            out.push(step);
            continue;
        };
        let at = step.at;
        let place = if file == cx.stack[0] { String::new() } else { format!("{file}: ") };
        let fail = |m: String| invalid(at, format!("{place}include `{path}`: {m}"));
        let id = resolve(dir_of(file), &path).map_err(fail)?;
        if let Some(i) = cx.stack.iter().position(|f| *f == id) {
            let chain: Vec<&str> = cx.stack[i..].iter().map(String::as_str).chain([id.as_str()]).collect();
            return Err(fail(format!("a cycle: {}", chain.join(" -> "))));
        }
        if cx.stack.len() > MAX_INCLUDE_DEPTH {
            return Err(fail(format!("includes nest more than {MAX_INCLUDE_DEPTH} deep: {}", cx.stack.join(" -> "))));
        }
        let text = cx.loader.read(&id).map_err(fail)?;
        let child = Plan::parse(&text).map_err(|e| in_file(&id, e))?;
        let params = include_params(at, &step.params)?;
        for s in &child.secret_parameters {
            if !cx.secrets.contains(s) {
                cx.secrets.push(s.clone());
            }
        }
        let mut child_steps = child.steps;
        for s in &mut child_steps {
            substitute_step(s, &params);
        }
        let mut child_guards = guards;
        if let Some(requirement) = child.requires {
            child_guards.push(Guard::Requires { requirement, file: id.clone() });
        }
        let first = out.len();
        cx.stack.push(id.clone());
        expand(child_steps, &id, &child_guards, cx, out)?;
        cx.stack.pop();
        for s in &mut out[first..] {
            if s.source.is_none() {
                s.source = Some(id.clone());
            }
            check_device(s, cx.host, at, &id)?;
        }
    }
    Ok(())
}

/// An included step runs on a device the including plan declares.
fn check_device(s: &Step, host: &[PlanDevice], at: Pos, id: &str) -> Result<(), PlanError> {
    if let Some(d) = &s.device
        && !host.iter().any(|x| &x.label == d)
    {
        return Err(invalid(at, format!("`{id}` step `{}` names device `{d}`, which the including plan does not declare", s.tool)));
    }
    Ok(())
}

/// The include's `params`, as the text `${name}` becomes.
fn include_params(at: Pos, p: &serde_json::Map<String, Value>) -> Result<BTreeMap<String, String>, PlanError> {
    p.iter()
        .map(|(k, v)| match v {
            Value::String(s) => Ok((k.clone(), s.clone())),
            Value::Number(n) => Ok((k.clone(), n.to_string())),
            Value::Bool(b) => Ok((k.clone(), b.to_string())),
            _ => Err(invalid(at, format!("include parameter `{k}` is text, a number or true/false"))),
        })
        .collect()
}

/// Replace `${name}` in a step's strings with the include's parameters; an unknown name stays as
/// written for the run's own parameters.
fn substitute_step(s: &mut Step, params: &BTreeMap<String, String>) {
    if params.is_empty() {
        return;
    }
    super::typed::fill_step(s, params);
    // One given another placeholder waits for that one.
    for v in s.late.values_mut() {
        *v = fill(v, params);
    }
    s.label = s.label.take().map(|l| fill(&l, params));
    for v in s.params.values_mut() {
        substitute_value(v, params);
    }
    if let Some(e) = &mut s.expect {
        e.contains = e.contains.take().map(|t| fill(&t, params));
        e.not_contains = e.not_contains.take().map(|t| fill(&t, params));
    }
    for v in &mut s.expectations {
        substitute_value(v, params);
    }
    for g in &mut s.guards {
        if let Guard::When(w) = g {
            w.contains = w.contains.take().map(|t| fill(&t, params));
            w.not_contains = w.not_contains.take().map(|t| fill(&t, params));
        }
    }
    for n in &mut s.nested {
        substitute_step(n, params);
    }
}

fn substitute_value(v: &mut Value, params: &BTreeMap<String, String>) {
    match v {
        Value::String(s) => *s = fill(s, params),
        Value::Array(a) => a.iter_mut().for_each(|x| substitute_value(x, params)),
        Value::Object(o) => o.values_mut().for_each(|x| substitute_value(x, params)),
        _ => {}
    }
}

fn fill(s: &str, params: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        match tail.find('}') {
            Some(j) if params.contains_key(&tail[..j]) => {
                out.push_str(&params[&tail[..j]]);
                rest = &tail[j + 1..];
            }
            _ => {
                out.push_str("${");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}
