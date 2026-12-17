//! `simee storage`, `simee reclaim` and `simee storage-mark` (#1495): the `storage`, `reclaim` and
//! `storage_mark` methods (docs/api.md, docs/storage.md). `storage` is a table, largest first, with
//! totals by kind and suggestions; `reclaim` plans by default, and with `--run` (or a plan's
//! `--plan-token`) asks once and deletes what the plan selected.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use anyhow::Result;
use serde_json::{Value, json};
use sim_core::storage::{human_bytes, parse_days};

use crate::tooling_cli::Ask;

/// `simee storage`'s arguments.
#[derive(clap::Args)]
pub struct StorageArgs {
    /// Only this platform's items: android or ios.
    #[arg(long)]
    pub platform: Option<String>,
    /// Only these kinds (repeat): device, image, runtime, snapshot, recording, cache.
    #[arg(long = "kind")]
    pub kinds: Vec<String>,
    /// Show at most this many rows (the totals still count everything).
    #[arg(long)]
    pub limit: Option<usize>,
    /// List without measuring sizes: no directory is walked, so it answers at once.
    #[arg(long)]
    pub no_sizes: bool,
    /// Print the result as one JSON document.
    #[arg(long)]
    pub json: bool,
}

/// `simee reclaim`'s arguments.
#[derive(clap::Args)]
pub struct ReclaimArgs {
    /// Ids or paths of items `simee storage` lists; with no rule, exactly these.
    pub items: Vec<String>,
    /// Last used at least this long ago: `14d`, `2w` or `14` (days).
    #[arg(long)]
    pub unused: Option<String>,
    /// Images and runtimes no device uses, and devices or goldens whose image or runtime is gone.
    #[arg(long)]
    pub orphaned: bool,
    /// Broken AVD stubs: .avd directories with no config or disk, .ini files pointing at nothing.
    #[arg(long)]
    pub broken: bool,
    /// Created by this tag (`test`, `lane`): an AVD's `simee.created_by` or a `storage-mark` tag.
    #[arg(long)]
    pub created_by: Option<String>,
    /// Only these kinds (repeat): device, image, runtime, snapshot, recording, cache.
    #[arg(long = "kind")]
    pub kinds: Vec<String>,
    /// Only this platform's items: android or ios.
    #[arg(long)]
    pub platform: Option<String>,
    /// Trim instead of delete: shut-down iOS simulators lose their logs and caches (and, on slim
    /// devices, rendered wallpapers) and stay. Alone, every one of them.
    #[arg(long, conflicts_with = "dedupe")]
    pub trim: bool,
    /// Share instead of delete: files of shut-down iOS simulators identical to another's of the
    /// same runtime become APFS clones of one copy, and the devices stay. Alone, every one of them.
    #[arg(long)]
    pub dedupe: bool,
    /// Plan only (the default; says so explicitly in scripts).
    #[arg(long, conflicts_with_all = ["run", "plan_token"])]
    pub dry_run: bool,
    /// Plan, show the plan, ask once, then delete what it selected.
    #[arg(long)]
    pub run: bool,
    /// Run the plan this token came from (the same rule as the plan); asks first.
    #[arg(long)]
    pub plan_token: Option<String>,
    /// Answer the prompt: a person already agreed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Print the result as one JSON document.
    #[arg(long)]
    pub json: bool,
    /// Set by `main`: this command's `--set ''` overrides an environment that names a set, so a
    /// command printed for the next run must say it again.
    #[arg(skip)]
    pub default_set_over_env: bool,
}

/// Whether the effective device set `set` (`""`, the default one) overrides `env`, the
/// `SIMEE_IOS_DEVICE_SET` that names another.
pub fn overrides_env_set(set: Option<&str>, env: Option<&str>) -> bool {
    set == Some("") && env.is_some_and(|e| !e.is_empty())
}

/// `simee storage-mark`'s arguments.
#[derive(clap::Args)]
pub struct MarkArgs {
    /// Ids `simee storage` lists.
    #[arg(required = true)]
    pub items: Vec<String>,
    /// Keep them out of every reclaim.
    #[arg(long, conflicts_with = "unkeep")]
    pub keep: bool,
    /// Let reclaim select them again.
    #[arg(long)]
    pub unkeep: bool,
    /// Tag who created them (`test`, `lane`); an empty value clears the tag.
    #[arg(long)]
    pub created_by: Option<String>,
    /// Print the result as one JSON document.
    #[arg(long)]
    pub json: bool,
}

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

/// Where `simee storage` says what it is doing while it measures (#1546): one line, rewritten in
/// place, on a terminal's stderr. `main` passes one only when stdout and stderr are terminals and
/// the output isn't `--json`, so a script or `simee mcp` never sees it.
pub type Status = Rc<RefCell<dyn Write>>;

/// The line [`Status`] shows for a step of the call: what it does now, and how many of the items
/// it measures are done.
pub fn status_line(p: &sim_api::Progress) -> String {
    let line = match p.total {
        Some(total) => format!("simee storage: {} of {total} measured, {}", p.done, p.message),
        None => format!("simee storage: {}...", p.message),
    };
    clip(&line, 100)
}

/// Rewrites the status line: back to the line's start, cleared, then `line` (empty clears it).
fn show(status: &Status, line: &str) {
    let mut w = status.borrow_mut();
    let _ = write!(w, "\r\x1b[2K{line}");
    let _ = w.flush();
}

pub fn storage(a: StorageArgs, call: Call<'_>, out: &mut dyn Write, status: Option<Status>) -> Result<()> {
    let mut params = json!({"platform": a.platform, "kinds": (!a.kinds.is_empty()).then_some(&a.kinds)});
    if a.no_sizes {
        params["sizes"] = json!(false);
    }
    let r = match status {
        // A call that runs in this process tells each step through the hooks; one a server runs
        // shows the first line until it answers.
        Some(status) => {
            show(&status, &status_line(&sim_api::Progress { phase: "waiting".into(), done: 0, total: None, message: "reading".into() }));
            let theirs = status.clone();
            let hooks = sim_api::CallHooks {
                canceled: Box::new(|| false),
                progress: Box::new(move |p: &sim_api::Progress| show(&theirs, &status_line(p))),
            };
            let r = sim_api::with_call_hooks(hooks, || call("storage", params));
            show(&status, "");
            r?
        }
        None => call("storage", params)?,
    };
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    let now = r["now_unix"].as_u64().unwrap_or(0);
    let items = r["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    // The id is what `reclaim` and `storage-mark` take: never clipped, so the column is as wide as the longest.
    let shown = &items[..a.limit.unwrap_or(usize::MAX).min(items.len())];
    let idw = shown.iter().map(|i| text(&i["id"]).chars().count()).max().unwrap_or(0).max(2);
    writeln!(
        out,
        "{:<9} {:<8} {:<9} {:>9}  {:<10} {:<44} {:<idw$}  NOTE",
        "KIND", "PLATFORM", "SOURCE", "SIZE", "LAST USED", "NAME", "ID"
    )?;
    for i in shown {
        writeln!(
            out,
            "{:<9} {:<8} {:<9} {:>9}  {:<10} {:<44} {:<idw$}  {}",
            text(&i["kind"]),
            i["platform"].as_str().unwrap_or("-"),
            short_source(i["source"].as_str().unwrap_or("")),
            i["bytes"].as_u64().map_or_else(|| "-".to_owned(), human_bytes),
            last_used(now, i),
            clip(&name(i), 44),
            text(&i["id"]),
            clip(&note(i), 72),
        )?;
    }
    if let Some(limit) = a.limit.filter(|l| *l < items.len()) {
        writeln!(out, "... {} more (--limit {limit})", items.len() - limit)?;
    }
    writeln!(out)?;
    // Without sizes (`--no-sizes`) the totals count items only.
    let bytes = |v: &Value| v.as_u64().map_or_else(|| "-".to_owned(), human_bytes);
    for (kind, t) in r["totals"].as_object().into_iter().flatten() {
        let kind = short_source(kind);
        writeln!(
            out,
            "{kind:<9} {:>4}  {:>9}  reclaimable {}",
            t["count"].as_u64().unwrap_or(0),
            bytes(&t["bytes"]),
            bytes(&t["reclaimable_bytes"])
        )?;
    }
    // An AVD's snapshots are inside its bytes: the total leaves them out, as the byte totals do.
    let whole = items.iter().filter(|i| i["source"] != "avd_snapshot").count();
    writeln!(out, "total     {:>4}  {:>9}  reclaimable {}", whole, bytes(&r["bytes"]), bytes(&r["reclaimable_bytes"]))?;
    let suggestions = r["suggestions"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !suggestions.is_empty() {
        writeln!(out, "\nsuggestions (each a dry run first):")?;
        for s in suggestions {
            writeln!(out, "  {}: simee reclaim {}", text(&s["title"]), flags(&s["rule"]))?;
        }
    }
    let advice = r["runtime_advice"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !advice.is_empty() {
        writeln!(out, "\nruntime advice (read-only; nothing here deletes):")?;
        for a in advice {
            writeln!(out, "  {}", text(&a["title"]))?;
            writeln!(out, "    how: {}", text(&a["how"]))?;
        }
    }
    writeln!(out, "\nnote: {}", text(&r["note"]))?;
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "note: {}", text(n))?;
    }
    Ok(())
}

/// `simee reclaim`. A run always reads the plan first and shows it before asking (to `err` with
/// `--json`, so stdout stays one JSON document): a person says yes to what they saw.
pub fn reclaim(a: ReclaimArgs, call: Call<'_>, out: &mut dyn Write, err: &mut dyn Write, ask: Ask<'_>) -> Result<()> {
    let unused_days = a.unused.as_deref().map(parse_days).transpose().map_err(anyhow::Error::msg)?;
    let mut params = json!({
        "items": (!a.items.is_empty()).then_some(&a.items),
        "unused_days": unused_days,
        "orphaned": a.orphaned.then_some(true),
        "broken": a.broken.then_some(true),
        "created_by": a.created_by,
        "kinds": (!a.kinds.is_empty()).then_some(&a.kinds),
        "platform": a.platform,
        "trim": a.trim.then_some(true),
        "dedupe": a.dedupe.then_some(true),
    });
    let plan = call("reclaim", params.clone())?;
    let runs = a.run || a.plan_token.is_some();
    let empty = plan["count"].as_u64().unwrap_or(0) == 0;
    if runs && empty && !a.items.is_empty() {
        anyhow::bail!("nothing deleted: no item matches {}: `simee storage` lists the ids", a.items.join(", "));
    }
    if !runs || empty {
        if a.json {
            writeln!(out, "{}", serde_json::to_string_pretty(&plan)?)?;
        } else {
            print_plan(&plan, out)?;
            if !runs && !empty {
                let set = if a.default_set_over_env { " --set ''" } else { "" };
                writeln!(out, "run it: simee reclaim{set} {} --plan-token {}", flags(&plan["rule"]), text(&plan["plan_token"]))?;
            }
        }
        return Ok(());
    }
    // What is about to go, where a person reads it.
    print_plan(&plan, if a.json { err } else { out })?;
    let token = text(&plan["plan_token"]);
    if let Some(t) = a.plan_token.as_deref()
        && t != token
    {
        anyhow::bail!(
            "nothing deleted: the selection changed since the plan with token {t} (shown above is what it selects now); review it and run \
             it with --plan-token {token}"
        );
    }
    if !a.yes {
        let question = if a.trim {
            "Trim the devices selected above? They stay; their logs, caches and the pieces listed go."
        } else if a.dedupe {
            "Dedupe the devices selected above? They stay; their files identical to another's become clones of one copy."
        } else {
            "Delete everything selected above? Devices go with everything on them."
        };
        match ask(question)? {
            Some(true) => {}
            Some(false) => anyhow::bail!("nothing deleted"),
            None => anyhow::bail!("deleting needs a person's yes: run it in a terminal, or pass --yes"),
        }
    }
    params["dry_run"] = json!(false);
    params["plan_token"] = json!(token);
    params["confirm"] = json!(true);
    let r = call("reclaim", params)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else if r["executed"] != true {
        writeln!(out, "{}", text(&r["note"]))?;
        print_plan(&r, out)?;
    } else {
        for i in r["results"].as_array().into_iter().flatten() {
            let freed = i["freed_bytes"].as_u64().map_or(String::new(), |b| format!("  freed {}", human_bytes(b)));
            let why = i["reason"].as_str().map_or(String::new(), |w| format!("  {w}"));
            writeln!(out, "{:<9} {:<9} {}{freed}{why}", text(&i["status"]), text(&i["kind"]), text(&i["id"]))?;
        }
        let done = if a.trim {
            "trimmed"
        } else if a.dedupe {
            "deduped"
        } else {
            "deleted"
        };
        writeln!(out, "freed {} ({} {done})", human_bytes(r["freed_bytes"].as_u64().unwrap_or(0)), r["done"].as_u64().unwrap_or(0))?;
    }
    Ok(())
}

pub fn mark(a: MarkArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let keep = if a.keep {
        Some(true)
    } else if a.unkeep {
        Some(false)
    } else {
        None
    };
    let r = call("storage_mark", json!({"items": a.items, "keep": keep, "created_by": a.created_by}))?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    for (id, m) in r["marks"].as_object().into_iter().flatten() {
        let kept = if m["kept"] == true { "kept" } else { "not kept" };
        let by = m["created_by"].as_str().map_or(String::new(), |c| format!(", created by {c}"));
        writeln!(out, "{id}: {kept}{by}")?;
    }
    if r["changed"] != true {
        writeln!(out, "(nothing changed)")?;
    }
    Ok(())
}

fn print_plan(r: &Value, out: &mut dyn Write) -> Result<()> {
    let selected = r["selected"].as_array().map(Vec::as_slice).unwrap_or_default();
    if selected.is_empty() {
        writeln!(out, "nothing to reclaim")?;
    }
    for i in selected {
        // A trim (#2751) frees what its pieces hold, a dedupe (#2750) at most the files it
        // replaces: not the device.
        let bytes = if i["trim"].is_object() {
            &i["trim"]["bytes"]
        } else if i["dedupe"].is_object() {
            &i["dedupe"]["bytes"]
        } else {
            &i["bytes"]
        };
        writeln!(
            out,
            "{:<14} {:<9} {:>9}  {}",
            text(&i["action"]),
            text(&i["kind"]),
            bytes.as_u64().map_or_else(|| "-".to_owned(), human_bytes),
            name(i)
        )?;
        for p in i["trim"]["pieces"].as_array().into_iter().flatten() {
            let size = p["bytes"].as_u64().map_or_else(|| "-".to_owned(), human_bytes);
            writeln!(out, "{:<14} {:<9} {size:>9}    {} ({})", "", "", text(&p["path"]), text(&p["comes_back"]))?;
        }
        if let Some(d) = i["dedupe"].as_object() {
            let n = |k: &str| d.get(k).and_then(Value::as_u64).unwrap_or(0);
            writeln!(
                out,
                "{:<14} {:<9} {:>9}    {} files replaced by clones, {} shared with others",
                "",
                "",
                "",
                n("files"),
                n("source_of")
            )?;
        }
    }
    for k in r["kept"].as_array().into_iter().flatten() {
        writeln!(out, "{:<14} {:<9} {:>9}  {}: {}", "kept", text(&k["kind"]), "", text(&k["name"]), text(&k["why"]))?;
    }
    for u in r["unknown"].as_array().into_iter().flatten() {
        writeln!(out, "unknown: {}", text(u))?;
    }
    writeln!(out, "would free {} ({} items; {})", human_bytes(r["reclaimable_bytes"].as_u64().unwrap_or(0)), r["count"], text(&r["note"]))?;
    if let Some(n) = r["dedupe_note"].as_str() {
        writeln!(out, "note: {n}")?;
    }
    if r["count"].as_u64().unwrap_or(0) > 0 {
        writeln!(out, "plan token: {}", text(&r["plan_token"]))?;
    }
    Ok(())
}

/// A rule as `simee reclaim`'s flags.
fn flags(rule: &Value) -> String {
    let mut f: Vec<String> = Vec::new();
    for item in rule["items"].as_array().into_iter().flatten() {
        f.push(text(item));
    }
    if let Some(d) = rule["unused_days"].as_u64() {
        f.push(format!("--unused {d}d"));
    }
    for (key, flag) in [("orphaned", "--orphaned"), ("broken", "--broken"), ("trim", "--trim"), ("dedupe", "--dedupe")] {
        if rule[key] == true {
            f.push(flag.into());
        }
    }
    if let Some(c) = rule["created_by"].as_str() {
        f.push(format!("--created-by {c}"));
    }
    for k in rule["kinds"].as_array().into_iter().flatten() {
        f.push(format!("--kind {}", text(k)));
    }
    if let Some(p) = rule["platform"].as_str() {
        f.push(format!("--platform {p}"));
    }
    f.join(" ")
}

fn name(i: &Value) -> String {
    // A simulator's name is a person's, its id a UDID: both. Elsewhere the name says it.
    let (n, id) = (text(&i["name"]), text(&i["id"]));
    if n.is_empty() {
        id
    } else if i["source"] == "sim_device" && n != id {
        format!("{n} ({id})")
    } else {
        n
    }
}

fn note(i: &Value) -> String {
    if let Some(b) = i["broken"].as_str() {
        return format!("broken: {b}");
    }
    i["protected"].as_str().map(str::to_owned).unwrap_or_default()
}

fn short_source(s: &str) -> &str {
    match s {
        "orphan_avd_dir" => "orphan",
        "dangling_ini" => "ini",
        "avd_snapshot" => "avd snap",
        "system_image" => "image",
        "sim_device" => "simulator",
        "sim_runtime" => "runtime",
        other => other,
    }
}

/// What a row's LAST USED column says: a running device or a held image is in use now, whatever its
/// files' dates are.
fn last_used(now: u64, i: &Value) -> String {
    if i["in_use"] == true { "in use".into() } else { ago(now, i["last_used_unix"].as_u64()) }
}

fn ago(now: u64, t: Option<u64>) -> String {
    match t {
        None => "never".into(),
        Some(t) if now <= t => "now".into(),
        Some(t) => match now - t {
            s if s < 3600 => format!("{}m ago", s / 60),
            s if s < 86_400 => format!("{}h ago", s / 3600),
            s => format!("{}d ago", s / 86_400),
        },
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_owned() } else { s.chars().take(n - 1).collect::<String>() + "…" }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| if v.is_null() { String::new() } else { v.to_string() }, str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reclaim_args() -> ReclaimArgs {
        ReclaimArgs {
            items: vec![],
            unused: Some("2w".into()),
            orphaned: false,
            broken: false,
            created_by: None,
            kinds: vec!["device".into()],
            platform: None,
            trim: false,
            dedupe: false,
            dry_run: false,
            run: false,
            plan_token: None,
            yes: false,
            json: false,
            default_set_over_env: false,
        }
    }

    fn plan() -> Value {
        json!({"dry_run": true, "rule": {"unused_days": 14, "kinds": ["device"]}, "plan_token": "0123456789abcdef", "count": 1,
            "reclaimable_bytes": 3_000_000_000u64, "note": "upper bound",
            "selected": [{"action": "delete", "kind": "device", "bytes": 3_000_000_000u64, "id": "lane-1", "name": "lane-1"}],
            "kept": [{"kind": "device", "name": "pixel", "why": "kept: marked"}]})
    }

    #[test]
    fn a_plan_prints_what_goes_what_stays_and_how_to_run_it() {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        reclaim(
            reclaim_args(),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(plan())
            },
            &mut out,
            &mut Vec::new(),
            &mut |_| panic!("a plan asks nothing"),
        )
        .expect("plan");
        let out = String::from_utf8(out).expect("utf8");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["unused_days"], 14);
        assert!(calls[0].1.get("dry_run").is_none(), "a plan is the method's default");
        assert!(out.contains("delete") && out.contains("lane-1") && out.contains("3.0 GB"), "{out}");
        assert!(out.contains("kept") && out.contains("pixel: kept: marked"), "{out}");
        assert!(out.contains("simee reclaim --unused 14d --kind device --plan-token 0123456789abcdef"), "{out}");
    }

    /// A trim's plan (#2751) shows what each device's trim frees and its pieces, and the run asks
    /// about a trim, not a deletion.
    #[test]
    fn a_trim_plan_shows_its_pieces_and_asks_about_a_trim() {
        let trim_plan = json!({"rule": {"trim": true}, "plan_token": "0123456789abcdef", "count": 1, "reclaimable_bytes": 400_000_000u64,
            "note": "upper bound", "selected": [{"action": "trim", "kind": "device", "bytes": 3_000_000_000u64, "id": "U", "name": "U",
            "trim": {"bytes": 400_000_000u64, "pieces": [{"path": "Library/Caches", "bytes": 400_000_000u64, "comes_back": "on demand"}]}}]});
        let mut calls: Vec<Value> = Vec::new();
        let mut out = Vec::new();
        let mut question = String::new();
        reclaim(
            ReclaimArgs { trim: true, unused: None, kinds: vec![], run: true, ..reclaim_args() },
            &mut |_, p| {
                calls.push(p.clone());
                Ok(if p["dry_run"] == false {
                    json!({"executed": true, "done": 1, "freed_bytes": 1, "results": []})
                } else {
                    trim_plan.clone()
                })
            },
            &mut out,
            &mut Vec::new(),
            &mut |q| {
                question = q.to_owned();
                Ok(Some(true))
            },
        )
        .expect("run");
        let out = String::from_utf8(out).expect("utf8");
        assert_eq!(calls[0]["trim"], true);
        assert!(out.contains("400.0 MB") && !out.contains("3.0 GB"), "the trim's bytes, not the device's: {out}");
        assert!(out.contains("Library/Caches (on demand)"), "{out}");
        assert!(question.starts_with("Trim") && question.contains("stay"), "{question}");
        assert!(out.contains("(1 trimmed)"), "{out}");
        assert_eq!(flags(&json!({"trim": true, "items": ["U"]})), "U --trim");
    }

    /// A dedupe's plan (#2750) shows the bytes each device's replaced files hold and how many
    /// files it shares, and the run asks about a dedupe, not a deletion.
    #[test]
    fn a_dedupe_plan_shows_its_files_and_asks_about_a_dedupe() {
        let dedupe_plan = json!({"rule": {"dedupe": true}, "plan_token": "0123456789abcdef", "count": 1, "reclaimable_bytes": 200_000_000u64,
            "note": "upper bound", "dedupe_note": "copies already sharing blocks free nothing", "selected": [{"action": "dedupe",
            "kind": "device", "bytes": 3_000_000_000u64, "id": "U", "name": "U",
            "dedupe": {"runtime": "iOS-27-2", "files": 12, "bytes": 200_000_000u64, "source_of": 3}}]});
        let mut calls: Vec<Value> = Vec::new();
        let mut out = Vec::new();
        let mut question = String::new();
        reclaim(
            ReclaimArgs { dedupe: true, unused: None, kinds: vec![], run: true, ..reclaim_args() },
            &mut |_, p| {
                calls.push(p.clone());
                Ok(if p["dry_run"] == false {
                    json!({"executed": true, "done": 1, "freed_bytes": 1, "results": []})
                } else {
                    dedupe_plan.clone()
                })
            },
            &mut out,
            &mut Vec::new(),
            &mut |q| {
                question = q.to_owned();
                Ok(Some(true))
            },
        )
        .expect("run");
        let out = String::from_utf8(out).expect("utf8");
        assert_eq!((calls[0]["dedupe"].as_bool(), calls[0]["trim"].as_bool()), (Some(true), None));
        assert!(out.contains("200.0 MB") && !out.contains("3.0 GB"), "the replaced files' bytes, not the device's: {out}");
        assert!(out.contains("12 files replaced by clones, 3 shared with others"), "{out}");
        assert!(out.contains("note: copies already sharing blocks free nothing"), "{out}");
        assert!(question.starts_with("Dedupe") && question.contains("stay"), "{question}");
        assert!(out.contains("(1 deduped)"), "{out}");
        assert_eq!(flags(&json!({"dedupe": true})), "--dedupe");
    }

    #[test]
    fn run_asks_once_then_sends_the_plans_token_with_confirm() {
        let mut calls: Vec<Value> = Vec::new();
        let mut out = Vec::new();
        let mut asked = 0;
        reclaim(
            ReclaimArgs { run: true, ..reclaim_args() },
            &mut |_, p| {
                calls.push(p.clone());
                Ok(if p["dry_run"] == false {
                    json!({"executed": true, "done": 1, "freed_bytes": 3_000_000_000u64,
                        "results": [{"status": "deleted", "kind": "device", "id": "lane-1", "freed_bytes": 3_000_000_000u64}]})
                } else {
                    plan()
                })
            },
            &mut out,
            &mut Vec::new(),
            &mut |_| {
                asked += 1;
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked, 1);
        assert_eq!(calls[1]["plan_token"], "0123456789abcdef");
        assert_eq!((calls[1]["dry_run"].as_bool(), calls[1]["confirm"].as_bool()), (Some(false), Some(true)));
        assert!(String::from_utf8(out).expect("utf8").contains("freed 3.0 GB (1 deleted)"));
    }

    #[test]
    fn no_yes_deletes_nothing() {
        let mut calls = 0;
        let mut out = Vec::new();
        let r = reclaim(
            ReclaimArgs { plan_token: Some("0123456789abcdef".into()), ..reclaim_args() },
            &mut |_, _| {
                calls += 1;
                Ok(plan())
            },
            &mut out,
            &mut Vec::new(),
            &mut |_| Ok(None),
        );
        assert!(r.expect_err("no yes").to_string().contains("--yes"));
        assert_eq!(calls, 1, "only the plan was read");
        assert!(String::from_utf8(out).expect("utf8").contains("lane-1"), "the plan is shown before the question");
        assert!(
            reclaim(
                ReclaimArgs { unused: Some("soon".into()), ..reclaim_args() },
                &mut |_, _| Ok(json!({})),
                &mut Vec::new(),
                &mut Vec::new(),
                &mut |_| Ok(None)
            )
            .is_err()
        );
    }

    #[test]
    fn a_stale_token_asks_nothing_and_shows_the_new_plan() {
        let mut out = Vec::new();
        let r = reclaim(
            ReclaimArgs { plan_token: Some("ffffffffffffffff".into()), ..reclaim_args() },
            &mut |_, p| {
                assert!(p.get("dry_run").is_none(), "only the plan is read: {p}");
                Ok(plan())
            },
            &mut out,
            &mut Vec::new(),
            &mut |_| panic!("a stale token asks nothing"),
        );
        let e = r.expect_err("stale").to_string();
        assert!(e.contains("--plan-token 0123456789abcdef") && e.contains("nothing deleted"), "{e}");
        assert!(String::from_utf8(out).expect("utf8").contains("lane-1"));
    }

    #[test]
    fn a_json_run_shows_the_plan_on_stderr_before_asking() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut shown_before_asking = false;
        reclaim(
            ReclaimArgs { run: true, json: true, ..reclaim_args() },
            &mut |_, p| {
                Ok(if p["dry_run"] == false { json!({"executed": true, "done": 1, "freed_bytes": 1, "results": []}) } else { plan() })
            },
            &mut out,
            &mut err,
            &mut |q| {
                shown_before_asking = q.contains("selected above");
                Ok(Some(true))
            },
        )
        .expect("run");
        assert!(shown_before_asking);
        let err = String::from_utf8(err).expect("utf8");
        assert!(err.contains("lane-1") && err.contains("would free 3.0 GB"), "{err}");
        let out: Value = serde_json::from_slice(&out).expect("stdout is one JSON document");
        assert_eq!(out["executed"], true);
    }

    #[test]
    fn storage_prints_a_sorted_table_totals_and_suggestions() {
        let reply = json!({"now_unix": 1_800_000_000u64, "bytes": 12_000_000_000u64, "reclaimable_bytes": 8_000_000_000u64, "note": "upper bound",
            "notes": [], "items": [
                {"kind": "runtime", "platform": "ios", "source": "sim_runtime", "id": "iOS-26", "name": "iOS-26", "bytes": 8_000_000_000u64,
                    "last_used_unix": 1_800_000_000u64 - 100 * 86_400, "reclaimable": true},
                {"kind": "device", "platform": "android", "source": "orphan_avd_dir", "id": "stub.avd", "name": "stub.avd", "bytes": 4096,
                    "broken": "no config", "reclaimable": true}],
            "totals": {"device": {"count": 1, "bytes": 4096, "reclaimable_bytes": 4096},
                "runtime": {"count": 1, "bytes": 8_000_000_000u64, "reclaimable_bytes": 8_000_000_000u64}},
            "suggestions": [{"title": "Remove 1 broken AVD stubs (4.1 kB)", "rule": {"broken": true}, "count": 1, "bytes": 4096}],
            "runtime_advice": [{"kind": "unlisted_mount", "title": "1 mounted runtime image `simctl runtime list` doesn't show (5.9 GB mounted)",
                "estimate": false, "ids": ["/x"], "how": "outside `simctl runtime delete`"}]});
        let mut out = Vec::new();
        storage(storage_args(), &mut |_, _| Ok(reply.clone()), &mut out, None).expect("storage");
        let out = String::from_utf8(out).expect("utf8");
        let runtime = out.lines().find(|l| l.contains("iOS-26")).expect("runtime row");
        assert!(runtime.contains("8.0 GB") && runtime.contains("100d ago"), "{runtime}");
        assert!(out.contains("broken: no config") && out.contains("never"), "{out}");
        assert!(out.contains("total        2    12.0 GB  reclaimable 8.0 GB"), "{out}");
        assert!(out.contains("Remove 1 broken AVD stubs (4.1 kB): simee reclaim --broken"), "{out}");
        assert!(out.contains("runtime advice (read-only"), "{out}");
        assert!(out.contains("  1 mounted runtime image `simctl runtime list` doesn't show (5.9 GB mounted)\n    how: outside"), "{out}");
    }

    #[test]
    fn reclaim_says_the_default_set_again_in_the_command_it_prints() {
        let plan = json!({"count": 1, "bytes": 1, "plan_token": "tok", "rule": {"items": ["a"]}, "items": []});
        let printed = |a: ReclaimArgs| {
            let mut out = Vec::new();
            reclaim(a, &mut |_, _| Ok(plan.clone()), &mut out, &mut Vec::new(), &mut |_| Ok(Some(true))).expect("plan");
            String::from_utf8(out).expect("utf8")
        };
        assert!(
            printed(ReclaimArgs { default_set_over_env: true, ..reclaim_args() })
                .contains("run it: simee reclaim --set '' a --plan-token tok")
        );
        assert!(printed(reclaim_args()).contains("run it: simee reclaim a --plan-token tok"));
        assert!(
            overrides_env_set(Some(""), Some("/farm"))
                && !overrides_env_set(Some(""), None)
                && !overrides_env_set(Some("/x"), Some("/farm"))
        );
    }

    #[test]
    fn running_an_item_nothing_matches_is_an_error() {
        let plan = json!({"count": 0, "bytes": 0, "plan_token": "tok", "rule": {"items": ["nope"]}, "items": []});
        let args = ReclaimArgs { items: vec!["nope".into()], run: true, ..reclaim_args() };
        let r = reclaim(args, &mut |_, _| Ok(plan.clone()), &mut Vec::new(), &mut Vec::new(), &mut |_| panic!("nobody to ask"));
        assert!(r.expect_err("refused").to_string().contains("no item matches nope"));
    }

    #[test]
    fn storage_marks_what_is_in_use_and_shows_the_id_reclaim_takes() {
        let reply = json!({"now_unix": 1_800_000_000u64, "bytes": 0, "reclaimable_bytes": 0, "note": "n", "notes": [], "totals": {}, "items": [
            {"kind": "image", "platform": "android", "source": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a",
                "name": "android-36 google_apis", "in_use": true, "last_used_unix": 1_800_000_000u64 - 143 * 86_400}]});
        let mut out = Vec::new();
        storage(storage_args(), &mut |_, _| Ok(reply.clone()), &mut out, None).expect("storage");
        let out = String::from_utf8(out).expect("utf8");
        let row = out.lines().find(|l| l.contains("android-36 google_apis")).expect("row");
        assert!(row.contains("in use") && !row.contains("143d"), "{row}");
        assert!(row.contains("system-images;android-36;google_apis;arm64-v8a"), "{row}");
        assert!(out.lines().next().is_some_and(|h| h.contains(" ID ")), "{out}");
    }

    fn storage_args() -> StorageArgs {
        StorageArgs { platform: None, kinds: vec![], limit: None, no_sizes: false, json: false }
    }

    #[test]
    fn storage_shows_each_step_on_the_status_line_and_clears_it() {
        let status: Rc<RefCell<Vec<u8>>> = Rc::default();
        let mut out = Vec::new();
        let reply = json!({"now_unix": 0, "items": [], "totals": {}, "bytes": 0, "reclaimable_bytes": 0, "note": "n", "notes": []});
        storage(
            storage_args(),
            &mut |_, _| {
                // What the method says while it runs in this process.
                sim_api::call_progress("listing devices, images, runtimes and caches");
                sim_api::call_step("sizing", 1, 2, "measured /a");
                sim_api::call_step("sizing", 2, 2, "measured /b");
                Ok(reply.clone())
            },
            &mut out,
            Some(status.clone() as Status),
        )
        .expect("storage");
        let shown = String::from_utf8(status.borrow().clone()).expect("utf8");
        let lines: Vec<&str> = shown.split("\r\x1b[2K").filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines,
            [
                "simee storage: reading...",
                "simee storage: listing devices, images, runtimes and caches...",
                "simee storage: 1 of 2 measured, measured /a",
                "simee storage: 2 of 2 measured, measured /b"
            ]
        );
        assert!(shown.ends_with("\r\x1b[2K"), "the line is cleared before the table: {shown:?}");
        let out = String::from_utf8(out).expect("utf8");
        assert!(out.starts_with("KIND") && !out.contains('\r'), "the table alone on stdout: {out:?}");
    }

    #[test]
    fn storage_without_a_status_line_prints_nothing_but_the_table() {
        let mut out = Vec::new();
        let mut sent = Value::Null;
        storage(
            StorageArgs { no_sizes: true, json: true, ..storage_args() },
            &mut |_, p| {
                sim_api::call_step("sizing", 1, 1, "measured /a");
                sent = p;
                Ok(json!({"items": [], "sizes": false}))
            },
            &mut out,
            None,
        )
        .expect("storage");
        assert_eq!(sent["sizes"], false, "--no-sizes asks for no sizes");
        let doc: Value = serde_json::from_slice(&out).expect("one JSON document");
        assert_eq!(doc["sizes"], false);
    }

    #[test]
    fn a_listing_without_sizes_shows_dashes_not_zero_bytes() {
        let reply = json!({"now_unix": 0, "sizes": false, "note": "sizes weren't measured", "notes": [],
            "items": [{"kind": "device", "platform": "android", "source": "avd", "id": "pixel", "name": "pixel", "reclaimable": true}],
            "totals": {"device": {"count": 1}}, "suggestions": []});
        let mut out = Vec::new();
        storage(StorageArgs { no_sizes: true, ..storage_args() }, &mut |_, _| Ok(reply.clone()), &mut out, None).expect("storage");
        let out = String::from_utf8(out).expect("utf8");
        assert!(out.contains("device       1          -  reclaimable -"), "{out}");
        assert!(out.contains("total        1          -  reclaimable -"), "{out}");
        assert!(!out.contains("0 B"), "{out}");
    }

    /// The rule `simee reclaim` sends for a command line, read back as `reclaim` reads it.
    fn rule_sent(command: &str) -> sim_core::storage::Rule {
        #[derive(clap::Parser)]
        struct Reclaim {
            #[command(flatten)]
            args: ReclaimArgs,
        }
        let words = std::iter::once("reclaim").chain(command.split_whitespace());
        let args = <Reclaim as clap::Parser>::try_parse_from(words).expect("the printed command parses").args;
        let mut sent = Value::Null;
        reclaim(
            args,
            &mut |_, p| {
                sent = p;
                Ok(json!({"count": 0}))
            },
            &mut Vec::new(),
            &mut Vec::new(),
            &mut |_| Ok(None),
        )
        .expect("plan");
        let rule: serde_json::Map<String, Value> =
            sent.as_object().expect("object").iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
        serde_json::from_value(Value::Object(rule)).expect("the CLI sends only rule keys")
    }

    #[test]
    fn a_suggestions_printed_command_sends_its_rule_exactly() {
        use sim_core::platform::Platform;
        use sim_core::storage::{Kind, Rule};
        // The rules `storage` suggests, and one with every key.
        let rules = [
            Rule { broken: true, ..Rule::default() },
            Rule { unused_days: Some(14), kinds: vec![Kind::Device], ..Rule::default() },
            Rule { orphaned: true, kinds: vec![Kind::Image, Kind::Runtime], ..Rule::default() },
            Rule { orphaned: true, kinds: vec![Kind::Device], ..Rule::default() },
            Rule {
                items: vec!["pixel".into(), "/a/stub.avd".into()],
                unused_days: Some(3),
                orphaned: true,
                broken: true,
                created_by: Some("lane".into()),
                kinds: vec![Kind::Snapshot],
                platform: Some(Platform::Android),
                trim: true,
                dedupe: false,
            },
            Rule { dedupe: true, unused_days: Some(7), ..Rule::default() },
        ];
        for rule in rules {
            let command = flags(&serde_json::to_value(&rule).expect("json"));
            assert_eq!(rule_sent(&command), rule, "{command}");
        }
        assert_eq!(flags(&json!({"unused_days": 14, "kinds": ["device"]})), "--unused 14d --kind device");
    }

    #[test]
    fn mark_sends_keep_and_tags() {
        let mut sent = Value::Null;
        let mut out = Vec::new();
        mark(
            MarkArgs { items: vec!["pixel".into()], keep: true, unkeep: false, created_by: Some("lane".into()), json: false },
            &mut |_, p| {
                sent = p;
                Ok(json!({"changed": true, "marks": {"pixel": {"kept": true, "created_by": "lane"}}}))
            },
            &mut out,
        )
        .expect("mark");
        assert_eq!(sent, json!({"items": ["pixel"], "keep": true, "created_by": "lane"}));
        assert_eq!(String::from_utf8(out).expect("utf8"), "pixel: kept, created by lane\n");
    }
}
