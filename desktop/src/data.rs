//! The sidebar's app-data panes (#662): Preferences, Memory, Database and Certificates.
//!
//! - **Preferences** lives in [`crate::prefs_pane`] (#180).
//! - **Memory:** both platforms run the host's memory tools on a process (`mem_leaks`, `mem_heap`,
//!   `mem_vmmap`), show their summary and list the dumps and reports kept for the device
//!   (`mem_artifacts`).
//! - **Certificates** (#685): the device's trusted CAs on both platforms (`certs`): whether it
//!   trusts this host's simee inspection CA, the CAs added to it (each with Remove, which asks
//!   first: `cert_remove`), then the system's own. Install takes a PEM or DER file's path
//!   (`cert_install`; on Android, into the system store or the user store).
//! - **Database** lives in [`crate::database`] (#185, #1852).

use rune::tok::{self, Theme, radius, type_};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::State;
use crate::debug::{Debug, DebugAction, act, bytes};
use crate::sidebar::PaneId;

fn section(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

// ----- Memory -----------------------------------------------------------------------------------

/// A memory tool the pane runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Leaks,
    Heap,
    Regions,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Leaks, Tool::Heap, Tool::Regions];

    pub fn method(self) -> &'static str {
        match self {
            Tool::Leaks => "mem_leaks",
            Tool::Heap => "mem_heap",
            Tool::Regions => "mem_vmmap",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Leaks => "Leaks",
            Tool::Heap => "Heap",
            Tool::Regions => "Regions",
        }
    }
}

/// The Memory pane's state: the last tool run and its answer.
#[derive(Default)]
pub struct Memory {
    /// The app measured: the one the panes follow ([`crate::app_follow`]).
    pub app: Option<String>,
    /// The tool and process running now.
    pub running: Option<(Tool, i32)>,
    /// The last answer, with its tool and process.
    pub result: Option<(Tool, i32, Value)>,
    pub error: Option<String>,
    /// The dumps and reports kept for the device, newest first as `mem_artifacts` lists them.
    pub artifacts: Vec<Artifact>,
    /// Why the last `mem_artifacts` listing failed, shown in place of the list.
    pub artifacts_error: Option<String>,
}

/// One kept memory artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub id: String,
    pub kind: String,
    pub app: String,
    pub bytes: u64,
}

/// A `mem_artifacts` answer's rows, in its order.
pub fn artifact_rows(v: &Value) -> Vec<Artifact> {
    let s = |a: &Value, k: &str| a[k].as_str().unwrap_or_default().to_owned();
    v["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| Artifact { id: s(a, "id"), kind: s(a, "kind"), app: s(a, "app"), bytes: a["bytes"].as_u64().unwrap_or(0) })
        .collect()
}

/// The lines a tool's answer sums up as: label and value.
pub fn summary(tool: Tool, v: &Value) -> Vec<(String, String)> {
    let b = |k: &str| v[k].as_u64().map(bytes);
    let mut out = Vec::new();
    if let Some(f) = b("physical_footprint_bytes") {
        out.push(("Footprint".into(), f));
    }
    if let Some(f) = b("physical_footprint_peak_bytes") {
        out.push(("Peak".into(), f));
    }
    match tool {
        Tool::Leaks => {
            out.push(("Leaks".into(), v["leak_count"].as_u64().unwrap_or(0).to_string()));
            if let Some(l) = b("leaked_bytes") {
                out.push(("Leaked".into(), l));
            }
            if let Some(m) = b("malloced_bytes") {
                out.push(("Malloced".into(), m));
            }
            for l in v["leaks"].as_array().into_iter().flatten().take(12) {
                let name = ["type", "kind", "class", "binary"].iter().find_map(|k| l[*k].as_str()).unwrap_or("leak");
                let size = l["bytes"].as_u64().map(bytes).unwrap_or_default();
                out.push((format!("{}×", l["count"].as_u64().unwrap_or(1)), format!("{name} {size}").trim().to_owned()));
            }
        }
        Tool::Heap => {
            if let Some(n) = v["nodes"].as_u64() {
                out.push(("Nodes".into(), n.to_string()));
            }
            if let Some(t) = b("bytes") {
                out.push(("Bytes".into(), t));
            }
            for c in v["classes"].as_array().into_iter().flatten().take(12) {
                let name = c["class"].as_str().unwrap_or("?");
                out.push((
                    format!("{}×", c["count"].as_u64().unwrap_or(0)),
                    format!("{name} {}", c["bytes"].as_u64().map(bytes).unwrap_or_default()),
                ));
            }
        }
        Tool::Regions => {
            for k in ["virtual_bytes", "resident_bytes", "dirty_bytes", "swapped_bytes"] {
                if let Some(n) = v["total"][k].as_u64() {
                    out.push((k.trim_end_matches("_bytes").replace('_', " "), bytes(n)));
                }
            }
            for r in v["regions"].as_array().into_iter().flatten().take(12) {
                let name = r["type"].as_str().or(r["region"].as_str()).unwrap_or("?");
                out.push((name.to_owned(), r["resident_bytes"].as_u64().map(bytes).unwrap_or_default()));
            }
        }
    }
    out
}

/// The log a follow read adds to: `old` with the lines of `fresh` (a window that reaches back past
/// the newest of `old`) that `old` doesn't end with, the newest `cap` of them. The longest tail of
/// `old` that opens `fresh` is the overlap; none means the window skipped past it, so all of
/// `fresh` is new.
pub fn follow_log(old: &[String], fresh: Vec<String>, cap: usize) -> Vec<String> {
    let most = old.len().min(fresh.len());
    let shared = (1..=most).rev().find(|&k| old[old.len() - k..] == fresh[..k]).unwrap_or(0);
    let mut lines = old.to_vec();
    lines.extend(fresh.into_iter().skip(shared));
    let skip = lines.len().saturating_sub(cap);
    lines.drain(..skip);
    lines
}

/// The process list after another read: the rows still running keep their place (with their new
/// figures), the ended ones leave and the new ones go last, so a list read every few seconds doesn't
/// reorder under the pointer.
pub fn follow_processes(old: &[sim_debug::process::Process], fresh: Vec<sim_debug::process::Process>) -> Vec<sim_debug::process::Process> {
    let mut fresh: Vec<Option<_>> = fresh.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(fresh.len());
    for o in old {
        if let Some(p) = fresh.iter_mut().find(|p| p.as_ref().is_some_and(|p| p.pid == o.pid)).and_then(Option::take) {
            out.push(p);
        }
    }
    out.extend(fresh.into_iter().flatten());
    out
}

/// The Memory pane on iOS: the processes (largest first), each with the tools to run on it, the
/// last answer's summary, and the artifacts kept for the device.
pub fn memory(d: &Debug, t: Theme) -> El {
    let m = &d.mem;
    let mut c = col().key("panel-memory").w_full().gap(4.0);
    c = c.child(crate::app_follow::picker_row(d, crate::app_follow::Pane::Mem, m.app.as_deref(), "mem-apps", t));
    if let Some((tool, pid)) = m.running {
        c = c.child(
            text(format!("Running {} on pid {pid}…", tool.label().to_lowercase())).key("mem-running").font(type_::LABEL).color(t.text),
        );
    }
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("mem-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some((tool, pid, v)) = &m.result {
        let name = d.processes.iter().find(|p| p.pid == *pid).map_or_else(|| format!("pid {pid}"), |p| p.name.clone());
        let mut card = col()
            .key("mem-result")
            .w_full()
            .padding(8.0)
            .gap(2.0)
            .radius(radius::MD)
            .fill(t.control_off)
            .child(section(&format!("{} · {name}", tool.label().to_uppercase()), t));
        for (i, (label, value)) in summary(*tool, v).into_iter().enumerate() {
            card = card.child(
                row()
                    .key(format!("mem-line-{i}"))
                    .w_full()
                    .gap(8.0)
                    .child(text(label).font(type_::MONO_CAPTION).color(t.text_secondary).w(90.0).min_w(90.0).truncate())
                    .child(text(value).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).truncate()),
            );
        }
        c = c.child(card);
    }
    c = c.child(section(&format!("KEPT ({})", m.artifacts.len()), t));
    if let Some(e) = &m.artifacts_error {
        c = c.child(
            text(format!("Couldn't list the kept dumps: {e}"))
                .key("mem-artifacts-error")
                .font(type_::LABEL)
                .color(tok::accent(2, true))
                .wrap(),
        );
    } else if m.artifacts.is_empty() {
        c = c.child(note("mem-artifacts", "Heap dumps and reports the tools keep are listed here.", t));
    }
    for (i, a) in m.artifacts.iter().take(20).enumerate() {
        let what = if a.app.is_empty() { a.kind.clone() } else { format!("{} · {}", a.kind, a.app) };
        c = c.child(
            row()
                .key(format!("mem-artifact-{i}"))
                .w_full()
                .gap(8.0)
                .child(text(what).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).truncate())
                .child(text(bytes(a.bytes)).font(type_::MONO_CAPTION).color(t.text_secondary).w(60.0).min_w(60.0)),
        );
    }
    let mut procs: Vec<_> = d.processes.iter().collect();
    procs.sort_by_key(|p| std::cmp::Reverse(p.rss_kb));
    c = c.child(section(&format!("PROCESSES ({})", procs.len()), t));
    for (i, p) in procs.into_iter().take(40).enumerate() {
        let mut r = row()
            .key(format!("mem-process-{i}"))
            .w_full()
            .h(28.0)
            .gap(4.0)
            .center_y()
            .child(text(p.name.clone()).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).truncate())
            .child(text(bytes(p.rss_kb * 1024)).font(type_::MONO_CAPTION).color(t.text_secondary).w(60.0).min_w(60.0));
        for tool in Tool::ALL {
            let pid = p.pid;
            r = r.child(
                row()
                    .key(format!("mem-{}-{i}", tool.label().to_lowercase()))
                    .role("button")
                    .label(format!("{} of {}", tool.label(), p.name))
                    .h(22.0)
                    .px(6.0)
                    .center_y()
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .hover(t.hover)
                    .on_press(act::<State>(DebugAction::Mem(tool, pid)))
                    .child(text(tool.label()).font(type_::LABEL).color(t.text)),
            );
        }
        c = c.child(r);
    }
    c
}

// ----- Certificates -----------------------------------------------------------------------------

/// One CA as `certs` lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CertRow {
    pub sha256: String,
    pub label: String,
    pub subject: String,
    /// `system` or `user`.
    pub store: String,
    pub expires: String,
    pub expired: bool,
    /// Added to the device (cert_install, Settings, HTTPS inspection): Remove takes it away.
    pub removable: bool,
    /// A simee inspection CA.
    pub simee: bool,
    /// An Android system CA turned off in Settings.
    pub disabled: bool,
}

/// A `certs` answer's rows, in its order (user first, then what was added, then the system's).
pub fn cert_rows(v: &Value) -> Vec<CertRow> {
    let s = |c: &Value, k: &str| c[k].as_str().unwrap_or_default().to_owned();
    v["certs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| CertRow {
            sha256: s(c, "sha256"),
            label: s(c, "label"),
            subject: s(c, "subject"),
            store: s(c, "store"),
            expires: s(c, "expires"),
            expired: c["expired"] == true,
            removable: c["removable"] == true,
            simee: c["simee"] == true,
            disabled: c["disabled"] == true,
        })
        .collect()
}

/// The Certificates pane's state, for the device the window shows.
#[derive(Default)]
pub struct Certs {
    /// Whether a listing has come back for this device.
    pub listed: bool,
    pub rows: Vec<CertRow>,
    /// Whether the device trusts this host's simee inspection CA (Android's stores are trust).
    pub inspection_trusted: bool,
    /// Whether that CA is in the device's stores: on iOS, whose per-root trust settings the API
    /// doesn't read, this is all it says.
    pub inspection_present: bool,
    /// That CA's name, if this host made one.
    pub inspection_name: Option<String>,
    pub notes: Vec<String>,
    /// The file Install reads.
    pub path: TextEdit,
    /// Android: Install puts the CA in the user store, not the system store.
    pub user_scope: bool,
    /// The CA whose Remove was pressed once: the second press removes it.
    pub confirm: Option<String>,
    /// What the last install or removal did.
    pub status: Option<String>,
    pub error: Option<String>,
}

impl Certs {
    /// Applies a `certs` answer.
    pub fn listed(&mut self, v: &Value) {
        self.listed = true;
        self.rows = cert_rows(v);
        self.inspection_trusted = v["inspection_ca"]["trusted"] == true;
        self.inspection_present = v["inspection_ca"]["present"] == true || self.inspection_trusted;
        self.inspection_name = v["inspection_ca"]["subject"].as_str().map(str::to_owned);
        self.notes = v["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
    }

    /// Clears what was shown, keeping the typed path and scope.
    pub fn clear(&mut self) {
        let (path, user_scope) = (std::mem::take(&mut self.path), self.user_scope);
        *self = Certs { path, user_scope, ..Certs::default() };
    }
}

/// `cert_install`'s parameters for the file at `path`: its certificate as PEM, read here (so a
/// server elsewhere reads nothing of this host's), and the scope on Android.
pub fn install_params(path: &str, android: bool, user_scope: bool) -> Result<Value, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("type the path of a PEM or DER certificate file first".into());
    }
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => std::env::var("HOME").map(|h| format!("{h}/{rest}")).unwrap_or_else(|_| path.to_owned()),
        None => path.to_owned(),
    };
    let bytes = std::fs::read(&expanded).map_err(|e| format!("{path}: {e}"))?;
    let cert = sim_core::cert::Cert::parse(&bytes).map_err(|e| format!("{path}: {e}"))?;
    let mut p = json!({"pem": cert.pem()});
    if android {
        p["scope"] = json!(if user_scope { "user" } else { "system" });
    }
    Ok(p)
}

fn badge(word: &str, color: rune::Color, t: Theme) -> El {
    text(word.to_owned()).font(type_::MONO_CAPTION).color(color).px(4.0).radius(radius::SM).fill(t.control_off)
}

fn cert_row(c: &CertRow, i: usize, confirm: bool, t: Theme) -> El {
    let key = format!("cert-{i}");
    let mut r = row().key(key.clone()).w_full().h(26.0).gap(6.0).center_y().help(format!("{}\nSHA-256 {}", c.subject, c.sha256)).child(
        text(c.label.clone()).font(type_::LABEL).color(if c.disabled { t.text_secondary } else { t.text }).grow(1.0).min_w(0.0).truncate(),
    );
    if c.simee {
        r = r.child(badge("simee", tok::accent(0, true), t));
    }
    if c.store == "system" && c.removable {
        r = r.child(badge("added", t.text_secondary, t));
    }
    if c.disabled {
        r = r.child(badge("off", t.text_secondary, t));
    }
    let expiry = if c.expired { format!("expired {}", c.expires) } else { c.expires.clone() };
    r = r.child(
        text(expiry).font(type_::MONO_CAPTION).color(if c.expired { tok::accent(2, true) } else { t.text_secondary }).w(118.0).min_w(118.0),
    );
    // Every row keeps the action's width, so the expiry dates line up.
    let mut action = row().w(76.0).min_w(76.0).child(el().grow(1.0));
    if c.removable {
        let sha = c.sha256.clone();
        let label = if confirm { "Confirm" } else { "Remove" };
        action = action.child(
            row()
                .key(format!("{key}-remove"))
                .role("button")
                .label(format!("{label} {}", c.label))
                .help(if confirm { "Press again to stop trusting it" } else { "Stop trusting this CA (asks first)" })
                .h(22.0)
                .px(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if confirm { tok::accent(2, true) } else { t.control_off })
                .hover(t.hover)
                .on_press(move |s: &mut State| {
                    if s.debug.certs.confirm.as_deref() == Some(sha.as_str()) {
                        s.actions.push(crate::Action::Debug(DebugAction::CertRemove(sha.clone())));
                    } else {
                        s.debug.certs.confirm = Some(sha.clone());
                    }
                })
                .child(text(label).font(type_::LABEL).color(if confirm { rune::Color::WHITE } else { t.text })),
        );
    }
    r.child(action)
}

fn install_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    if k.key == Key::Enter {
        s.actions.push(crate::Action::Debug(DebugAction::CertInstall));
        return true;
    }
    false
}

fn chip(key: &str, label: &str, on: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .checked(on)
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// The Certificates pane: whether simee's inspection CA is trusted, Install, then the device's
/// CAs (added first, each with Remove) and the notes the listing carries.
pub fn certificates(d: &Debug, t: Theme) -> El {
    let c = &d.certs;
    let mut col_ = col().key("panel-certificates").w_full().gap(6.0);
    let (dot, line) = match (&c.inspection_name, c.inspection_trusted, c.inspection_present) {
        (_, true, _) => (tok::accent(4, true), "simee's inspection CA is trusted on this device".to_owned()),
        (_, false, true) => (tok::accent(4, true), "simee's inspection CA is in this device's trust store".to_owned()),
        (Some(_), false, false) => {
            (t.text_secondary.alpha(0.5), "simee's inspection CA isn't trusted here (Inspect HTTPS adds it)".to_owned())
        }
        (None, false, false) => {
            (t.text_secondary.alpha(0.5), "No simee inspection CA on this host yet (Inspect HTTPS makes one)".to_owned())
        }
    };
    col_ = col_.child(
        row()
            .key("certs-inspection")
            .w_full()
            .gap(6.0)
            .center_y()
            .child(el().size(7.0, 7.0).radius(3.5).fill(dot))
            .child(text(line).font(type_::LABEL).color(t.text_secondary).grow(1.0).min_w(0.0).wrap())
            // The CA itself is the host's, not this device's: Settings' Network page (#1372).
            .child(
                row()
                    .key("certs-ca-settings")
                    .role("button")
                    .label("simee's inspection CA in Settings")
                    .help("The host's inspection CA and every device given it: Settings, Network")
                    .h(18.0)
                    .px(6.0)
                    .center_y()
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .hover(t.hover)
                    .on_press(|s: &mut State, tx: &mut rune::Tx| {
                        crate::settings_window::open_on(s, tx, crate::settings_window::Page::Network);
                    })
                    .child(text("CA in Settings").font(type_::LABEL).color(t.text)),
            ),
    );
    // Install: a file's path, the scope on Android, and the button.
    let mut install = row().key("certs-install").w_full().gap(6.0).center_y().child(
        rune::text_input(&c.path, type_::MONO_CAPTION)
            .key("certs-path")
            .label("Certificate file (PEM or DER)")
            .placeholder("Path to a .pem, .crt or .cer file", t.text_secondary)
            .single_line()
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .h(24.0)
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .on_edit(|s: &mut State| &mut s.debug.certs.path)
            .on_input_key(install_key),
    );
    if d.android {
        install = install
            .child(chip("certs-scope-system", "System", !c.user_scope, t, |s: &mut State| s.debug.certs.user_scope = false))
            .child(chip("certs-scope-user", "User", c.user_scope, t, |s: &mut State| s.debug.certs.user_scope = true));
    }
    install = install.child(
        row()
            .key("certs-install-button")
            .role("button")
            .label("Install the certificate")
            .help(if d.android {
                "System: every app trusts it until the device reboots. User: only apps whose network security config trusts user CAs"
            } else {
                "A root in the device's trust store"
            })
            .h(24.0)
            .px(8.0)
            .center_y()
            .radius(radius::SM)
            .fill(tok::accent(0, true))
            .hover(t.hover)
            .on_press(act::<State>(DebugAction::CertInstall))
            .child(text("Install").font(type_::LABEL).color(rune::Color::WHITE)),
    );
    col_ = col_.child(install);
    if let Some(e) = &c.error {
        col_ = col_.child(text(e.clone()).key("certs-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(st) = &c.status {
        col_ = col_.child(text(st.clone()).key("certs-status").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if !c.listed {
        // A listing that failed says so above, with Reload in the header: nothing is being read.
        if c.error.is_none() {
            col_ = col_.child(note("certs-loading", "Reading the device's trust stores…", t));
        }
        return col_;
    }
    let (added, system): (Vec<_>, Vec<_>) = c.rows.iter().enumerate().partition(|(_, r)| r.removable);
    col_ = col_.child(section(&format!("ADDED ({})", added.len()), t).key("certs-added"));
    if added.is_empty() {
        col_ = col_.child(note("certs-none-added", "No CAs added to this device", t));
    }
    for (i, r) in &added {
        col_ = col_.child(cert_row(r, *i, c.confirm.as_deref() == Some(r.sha256.as_str()), t));
    }
    col_ = col_.child(section(&format!("SYSTEM ({})", system.len()), t).key("certs-system"));
    for (i, r) in system.iter().take(400) {
        col_ = col_.child(cert_row(r, *i, false, t));
    }
    for (i, n) in c.notes.iter().enumerate() {
        col_ = col_.child(note(&format!("certs-note-{i}"), n, t));
    }
    col_
}

// ----- scenes -----------------------------------------------------------------------------------

/// Made-up data for `pane`'s headless scene on iOS or Android.
pub fn demo(d: &mut Debug, pane: PaneId, android: bool) {
    use sim_debug::process::Process;
    let process = |pid: i32, name: &str, cpu: f64, rss_kb: u64| Process {
        pid,
        ppid: 1,
        cpu,
        rss_kb,
        elapsed: "12:04".into(),
        path: format!("/usr/bin/{name}"),
        name: name.into(),
    };
    let app = if android { "com.example.shop" } else { "com.example.Shop" };
    match pane {
        PaneId::Network => {
            crate::requests::demo(&mut d.requests, android);
            d.requests.selected =
                d.requests.rows.iter().find(|r| r.host == "api.example.com" || r.category == crate::requests::Category::Dns).map(|r| r.id);
            d.net_state = if android {
                json!({"profile": {"latency_ms": 400, "down_kbps": 780, "up_kbps": 330}})
            } else {
                json!({"profile": {"latency_ms": 400, "down_kbps": 780, "up_kbps": 330}, "proxy_port": 50123})
            };
            d.traffic = serde_json::from_value(json!([
                {"pid": 812, "process": if android { "com.example.shop" } else { "Shop" }, "bytes_in": 4_812_000, "bytes_out": 310_000},
                {"pid": 90, "process": if android { "com.google.android.gms" } else { "nsurlsessiond" }, "bytes_in": 1_200_000, "bytes_out": 48_000}
            ]))
            .unwrap_or_default();
        }
        PaneId::Logs => {
            d.log_view.logs = (0..24)
                .map(|i| {
                    format!(
                        "2026-11-28 10:41:{:02}.{:03} Shop[812:{}] <Notice> request {} finished in {} ms",
                        i * 2,
                        i * 37 % 1000,
                        4000 + i,
                        i,
                        40 + i * 7
                    )
                })
                .collect();
        }
        PaneId::Storage => {
            d.containers = serde_json::from_value(json!([
                {"bundle_id": app, "data": "Data/Shop", "bundle": "Bundle/Shop", "data_bytes": 48_000_000, "bundle_bytes": 92_000_000},
                {"bundle_id": "com.example.notes", "data": "Data/Notes", "bundle": "Bundle/Notes", "data_bytes": 2_400_000, "bundle_bytes": 18_000_000}
            ]))
            .unwrap_or_default();
        }
        PaneId::Processes | PaneId::Memory => {
            d.processes = vec![
                process(812, if android { "com.example.shop" } else { "Shop" }, 12.5, 182_000),
                process(90, if android { "system_server" } else { "SpringBoard" }, 3.1, 96_000),
                process(141, if android { "surfaceflinger" } else { "backboardd" }, 1.4, 41_000),
                process(77, if android { "logd" } else { "cfprefsd" }, 0.2, 9_800),
            ];
            if pane == PaneId::Memory {
                d.mem.result = Some((
                    Tool::Heap,
                    812,
                    json!({"physical_footprint_bytes": 186_000_000u64, "nodes": 13031, "bytes": 1_870_800, "classes": [
                        {"class": "NSMutableDictionary", "count": 2276, "bytes": 105_440},
                        {"class": "UIImage", "count": 412, "bytes": 921_600},
                        {"class": "Shop.CartItem", "count": 188, "bytes": 30_080}
                    ]}),
                ));
                d.mem.artifacts = artifact_rows(&json!({"artifacts": [
                    {"id": "hprof-1", "kind": if android { "hprof" } else { "memgraph" }, "app": "com.example.shop", "bytes": 4_200_000u64}
                ]}));
            }
        }
        PaneId::Certificates => {
            let row = |label: &str, store: &str, expires: &str, removable: bool, simee: bool| {
                json!({"sha256": format!("{:064x}", label.len()), "label": label, "subject": format!("CN={label}"), "store": store,
                    "expires": expires, "expired": false, "removable": removable, "simee": simee})
            };
            d.certs.listed(&json!({
                "certs": [
                    row("simee inspection CA 1a2b3c4d", if android { "system" } else { "user" }, "2027-12-31", true, true),
                    row("Example Corp Root CA", "user", "2031-06-30", true, false),
                    row("DigiCert Global Root G2", "system", "2038-01-15", false, false),
                    row("GlobalSign Root CA - R3", "system", "2029-03-18", false, false),
                    row("ISRG Root X1", "system", "2035-06-04", false, false),
                ],
                "inspection_ca": {"present": true, "trusted": if android { json!(true) } else { Value::Null },
                    "subject": "CN=simee inspection CA 1a2b3c4d, O=simee"},
                "notes": if android {
                    json!([r#"apps targeting API 24 and later trust user CAs only when their network security config says <certificates src="user"/>; use scope system for every app"#])
                } else {
                    json!([])
                },
            }));
        }
        PaneId::Preferences => crate::prefs_pane::demo(d, android),
        PaneId::Database => crate::database::demo(d, android),
        PaneId::Camera | PaneId::CameraSources => crate::camera_tool::demo(&mut d.camera),
        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_follow_read_adds_only_the_lines_after_the_overlap() {
        let old = lines(&["a", "b", "c"]);
        assert_eq!(follow_log(&old, lines(&["b", "c", "d"]), 10), lines(&["a", "b", "c", "d"]));
        assert_eq!(follow_log(&old, lines(&["b", "c"]), 10), old, "a quiet device adds nothing");
        assert_eq!(follow_log(&old, lines(&[]), 10), old);
        assert_eq!(follow_log(&old, lines(&["x", "y"]), 10), lines(&["a", "b", "c", "x", "y"]), "a window past the old tail is all new");
        assert_eq!(follow_log(&[], lines(&["x"]), 10), lines(&["x"]));
        assert_eq!(follow_log(&old, lines(&["c", "d", "e"]), 3), lines(&["c", "d", "e"]), "the newest cap lines");
        let same = lines(&["tick", "tick"]);
        assert_eq!(follow_log(&same, lines(&["tick", "tick", "tock"]), 10), lines(&["tick", "tick", "tock"]));
    }

    #[test]
    fn a_follow_read_keeps_the_processes_in_place() {
        let p = |pid: i32, cpu: f64| sim_debug::process::Process {
            pid,
            ppid: 1,
            cpu,
            rss_kb: 1,
            elapsed: String::new(),
            name: format!("p{pid}"),
            path: String::new(),
        };
        let out = follow_processes(&[p(1, 1.0), p(2, 2.0), p(3, 3.0)], vec![p(9, 0.0), p(3, 5.0), p(1, 6.0)]);
        assert_eq!(out.iter().map(|x| (x.pid, x.cpu)).collect::<Vec<_>>(), [(1, 6.0), (3, 5.0), (9, 0.0)]);
    }

    use super::*;

    /// A CA certificate (`CN=Example Root CA, O=Example Org, C=US`).
    pub(crate) const ROOT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";

    #[test]
    fn cert_listings_and_install_params() {
        let v = json!({"certs": [{"sha256": "ab", "label": "Root", "store": "user", "expires": "2030-01-01", "removable": true, "simee": true},
            {"sha256": "cd", "label": "Sys", "store": "system", "disabled": true, "expired": true}],
            "inspection_ca": {"trusted": true, "subject": "CN=simee"}, "notes": ["n"]});
        let mut c = Certs { path: TextEdit::new("x.pem"), user_scope: true, ..Certs::default() };
        c.listed(&v);
        assert!(c.listed && c.inspection_trusted && c.inspection_present && c.notes == ["n"]);
        let mut ios = Certs::default();
        ios.listed(&json!({"certs": [], "inspection_ca": {"present": true, "trusted": null}}));
        assert!(ios.inspection_present && !ios.inspection_trusted, "iOS says only that it is there");
        assert_eq!(c.rows.len(), 2);
        assert!(c.rows[0].removable && c.rows[0].simee && c.rows[1].disabled && c.rows[1].expired);
        c.clear();
        assert!(!c.listed && c.rows.is_empty() && c.user_scope && c.path.text == "x.pem", "the typed path and scope stay");

        assert!(install_params(" ", true, false).expect_err("empty").contains("path"));
        assert!(install_params("/nonexistent/ca.pem", true, false).is_err());
        let dir = std::env::temp_dir().join(format!("simee-desktop-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let junk = dir.join("junk.pem");
        std::fs::write(&junk, "hello").expect("junk");
        assert!(install_params(junk.to_str().expect("path"), false, false).expect_err("junk").contains("not a certificate"));
        let pem = dir.join("root.pem");
        std::fs::write(&pem, ROOT_PEM).expect("pem");
        let ios = install_params(pem.to_str().expect("path"), false, true).expect("ios");
        assert!(ios.get("scope").is_none(), "iOS takes no scope");
        assert_eq!(install_params(pem.to_str().expect("path"), true, false).expect("android")["scope"], json!("system"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn memory_summaries() {
        let leaks =
            summary(Tool::Leaks, &json!({"leak_count": 2, "leaked_bytes": 2048, "leaks": [{"type": "Leaky", "count": 2, "bytes": 2048}]}));
        assert_eq!(leaks[0], ("Leaks".to_owned(), "2".to_owned()));
        assert!(leaks.iter().any(|(l, v)| l == "2×" && v.starts_with("Leaky")));
        let heap = summary(
            Tool::Heap,
            &json!({"physical_footprint_bytes": 1048576, "classes": [{"class": "UIImage", "count": 3, "bytes": 3072}]}),
        );
        assert_eq!(heap[0], ("Footprint".to_owned(), "1.0 MB".to_owned()));
        assert!(heap.iter().any(|(l, v)| l == "3×" && v == "UIImage 3 KB"));
        assert!(summary(Tool::Regions, &json!({"total": {"resident_bytes": 4096}})).contains(&("resident".to_owned(), "4 KB".to_owned())));
    }
}
