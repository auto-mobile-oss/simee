//! What stands between an agent and the devices: confirmation of destructive calls, the policy's
//! device and read-only rules, host-health admission for boots, and the audit log.
//!
//! One [`Safety`] is shared by every [`Server`](crate::Server) in a process (a stdio client, or an
//! HTTP server's sessions). A tool call goes through it in three steps:
//!
//! 1. [`Safety::check`] looks at the call before it runs: which boots are subject to admission,
//!    whether it needs a confirmation (and says what to ask), and what the call will change.
//! 2. The call runs on a [`Safety::guard`]ed backend, which refuses what the policy forbids (a
//!    device the client may not touch, a change on a read-only server) and hides the devices it may not
//!    see. The guard is under the resources and subscriptions too, so they can't read around it.
//! 3. [`Safety::done`] records what a successful call changed (the devices this client created and
//!    booted), and [`Safety::record`] writes the audit entry.
//!
//! Confirmation is never granted by the server. A client that can be asked (MCP elicitation) is asked
//! for every call, whatever the arguments say: an agent can write `confirm: true` as easily as
//! anything else, so for such a client it counts for nothing. A client that can't be asked has to
//! pass `confirm: true`, which its user is told to leave to a person to agree to. The one exception is a
//! person's own, made ahead of time: whoever opened a broker session over the socket may have named tools that
//! run unasked on that session's device (`preauthorized`, #5506).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_api::ReadableFile;

use crate::audit::{self, AuditLog, Entry};
use crate::backend::Backend;
use crate::policy::{AdmissionMode, ClientPolicy, Policy};
use crate::tools::{self, VIEW_TOOL};

mod reach;

use reach::Limit;

/// The tools every client confirms: they delete a device or data that nothing replaces (a file, an
/// app and its data, a container, the keychain, a preference), kill a process, (for `shutdown`)
/// stop a device this client didn't boot, (`unlink`) unpair a watch, which CoreSimulator may shut
/// down and erase as it does, (`network_inspect`) add a root CA to a device and decrypt its
/// HTTPS, or take both away, (`cert_install`, `cert_remove`) add any root CA to a device, which
/// lets whoever holds its key read the device's TLS, or take one away, (`network_replay`) send a captured request again with the device's
/// credentials, or delete performance history nothing replaces (`perf_record_delete`
/// a record and its artifact, `mem_artifact_delete` a kept heap dump or report, `perf_retention` whatever a shorter retention drops, every record
/// at `records_gb: 0`). A policy may add tools (`confirm`).
pub const CONFIRM: &[&str] = &[
    "delete",
    "erase",
    "kill",
    "clear_container",
    "reset_keychain",
    "rm",
    "uninstall",
    "prefs_delete",
    "shutdown",
    "shutdown_all",
    "unlink",
    "network_inspect",
    "cert_install",
    "cert_remove",
    "network_replay",
    "perf_record_delete",
    "mem_artifact_delete",
    "recording_delete",
    "pool_drain",
    "pool_delete",
    "perf_retention",
    "tooling_install",
    "host_app_setup",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    // Guided Apple setup (#1357): gets an Xcode through the browser and runtimes, and accepts
    // Apple's license, under the reviewed plan's token. An agent never accepts a license alone.
    "tooling_setup",
];

/// The tools whose method asks for `confirm: true` itself (the socket API's way to say a person
/// agreed, after the policy's `ask`): once this server's confirmation was given the call runs
/// with it set, and the client's own `confirm` never reaches the method.
const CONFIRMED_BY_SERVER: &[&str] = &[
    "tooling_install",
    "host_app_setup",
    "tooling_images",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    "tooling_cleanup",
    "reclaim",
    "create",
    "pool_drain",
    "pool_delete",
];

/// The tools that confirm only for some arguments: `prefs_batch` when an op deletes a key,
/// `console` for a command that stops the emulator or deletes a snapshot, `network_flows`
/// with `reveal: true` (decrypted bodies and credential headers as sent), `recording_events`
/// with `reveal: true` (a recording's rows unredacted), `recording` with `reveal: true` (its manifest unredacted), `recording_export` with `reveal: true`
/// (the same, written to a file), `recording_files` with `reveal: true` (its `url` opens them), `network_har` with
/// `bodies: true` or `reveal: true` (the same, written to a file), and `farm_ceiling` setting the
/// host's ceiling for a client limited to some devices (it limits every device), and
/// `tooling_policy` setting a class to `auto` (updates and cleanup then run unasked), and
/// `tooling_cleanup` and `reclaim` with `dry_run: false` (the plan itself only reads), and
/// `fault` with `kind: kill` (an app's processes end, as `kill` does; so does a `kill_profile`
/// that stops, hibernates or revokes), `kind: storage_fill` filling `/data` (the device's apps
/// lose their free space; `on: false` only frees it), `kind: readonly_data` (apps can't write) or
/// `package_disable`, `package_hide` and `hibernate` (the app is taken out of use), and
/// `tooling_xcode` with `action: install` and no `xip` (it downloads from the address in `from`, opens the user's
/// browser, or runs their `xcodes` or `mas`), and
/// `keystore` with `action: reset` (an app's keys, and the data only they can decrypt) and
/// `keychain_items` with `action: delete` (an iOS app's saved passwords and tokens), and
/// `recording_track_import` with `replace: true` (the track that was there is gone).
pub const CONFIRM_SOMETIMES: &[&str] = &[
    "create",
    "install",
    "fault",
    "manufacturer_profile",
    "keystore",
    "keychain_items",
    "prefs_batch",
    "console",
    "network_flows",
    "recording",
    "recording_events",
    "recording_export",
    "recording_files",
    "recording_track_import",
    "network_har",
    "tooling_policy",
    "tooling_pin",
    "tooling_cleanup",
    "tooling_images",
    "tooling_xcode",
    "reclaim",
];

/// Whether `tool` ever asks for a confirmation of its own accord (so its input has `confirm`).
pub fn may_confirm(tool: &str) -> bool {
    CONFIRM.contains(&tool) || CONFIRM_SOMETIMES.contains(&tool)
}

/// The boots and creations that go through the host's admission (#275).
const ADMITTED: &[&str] = &["boot", "boot_many", "create", "clone"];

/// What every refusal of the policy starts with: the audit log files those as `refused`.
pub const REFUSED: &str = "refused: ";

/// The sentence a confirming tool's description carries.
pub fn confirm_sentence(tool: &str) -> String {
    let when = match tool {
        "shutdown" => "for a device this client didn't boot",
        "prefs_batch" => "when an op deletes a key",
        "keystore" => "with `action: reset` (the app's keys are deleted; data encrypted with them can't be read again)",
        "keychain_items" => "with `action: delete` (the app's saved passwords, tokens and keys are gone)",
        "console" => "for a command that stops the emulator (`kill`, `avd stop`) or deletes a snapshot, unless this client booted it",
        "network_flows" => "with `reveal: true` (decrypted bodies and credential headers as sent; a read-only client can't ask for it)",
        "recording" => "with `reveal: true` (attachments, and labels and paths as recorded; a read-only client can't ask for it)",
        "recording_events" => {
            "with `reveal: true` (typed text, tokens and credential headers as recorded; a read-only client can't ask for it)"
        }
        "recording_export" => {
            "with `reveal: true` (typed text, tokens, credential headers and secret query values as recorded, written to the file; a read-only client can't ask for it)"
        }
        "recording_files" => {
            "with `reveal: true` (over HTTP its `url` then opens typed text, tokens and credential headers as recorded; a read-only client can't ask for it)"
        }
        "recording_track_import" => "with `replace: true` (the track of that name is overwritten and can't be brought back)",
        "network_har" => "with `bodies: true` or `reveal: true` (decrypted bodies, or credential headers as sent, written to the file)",
        "tooling_policy" => {
            "unless it only tightens (classes set to `never`, the window cleared): `ask`, `auto`, a window, a lock file or a snapshot of one let tooling updates or cleanup run with less asking"
        }
        "create" => "with `install: true` (a missing Android system image is downloaded, gigabytes, into the SDK first)",
        "install" => {
            "with `allow_destructive_recovery: true`, or `existing` with `reset_data` for an app this client's own session didn't install"
        }
        "tooling_images" => {
            "when it changes the SDK (`action: install` downloads system images, gigabytes each; `action: remove` with `dry_run: false` deletes the images a reviewed plan names; listing and a dry run only read)"
        }
        "tooling_xcode" => {
            "with `action: install` and no `xip` (it downloads from the address in `from`, or opens Apple's download page in the user's browser, or with `backend: stock` runs their `xcodes` or `mas`, and installs gigabytes)"
        }
        "tooling_pin" => "when it unpins (updates and cleanup can then reach the package)",
        "tooling_cleanup" => "when it isn't a dry run (`dry_run: false` deletes what the reviewed plan names; the default plan only reads)",
        "reclaim" => {
            "when it isn't a dry run (`dry_run: false` deletes the devices, images, runtimes and stubs the reviewed plan selected, or with `trim: true` removes regenerable data (logs, caches, wallpapers) from shut-down iOS simulators and keeps them, or with `dedupe: true` replaces their files identical to another's with clones and keeps them; the default plan only reads)"
        }
        "fault" => {
            "for `kind: kill` (the app's processes are killed; also a `kind: kill_profile` whose recipe stops, hibernates or revokes), `kind: storage_fill` filling `/data` (apps lose their free space) `kind: readonly_data` (apps can't write) and `kind: package_disable`, `package_hide` and `hibernate` (the app stops running)"
        }
        "manufacturer_profile" => {
            "for `action: apply` of an oem whose battery manager stops or hibernates the app or takes its permissions"
        }
        _ => "every time",
    };
    format!(
        "Needs the user's confirmation {when}: an elicitation client asks the user; any other passes `confirm: true`, \
         only on a person's agreement."
    )
}

/// A process's safety: the policy, the audit log, and what each client has made and started.
pub struct Safety {
    /// The rules of the clients the policy names, and everyone else's.
    named: HashMap<String, Arc<ClientPolicy>>,
    fallback: Arc<ClientPolicy>,
    audit: Option<Arc<AuditLog>>,
    clients: Mutex<HashMap<String, Client>>,
    /// Keys the state of a confirmation to the call it was for.
    seal: RandomState,
    /// Devices the policy has just resolved, so a limited client's next call doesn't ask again.
    resolutions: Mutex<Resolutions>,
    /// Session ids to their devices, which never change.
    sessions: Mutex<HashMap<String, String>>,
}

/// How long the policy keeps a resolution. A device's UDID never changes and its name changes only
/// by a `rename` (or an `emu`/`simctl` rename outside this server), so this bounds how long a
/// change this server didn't see can go unseen; a call it did see forgets at once ([`LIFECYCLE`]).
const RESOLUTION_TTL: Duration = Duration::from_secs(1);

/// Tools that create, remove, rename or reset a device, or change what a query names: each forgets
/// every resolution before it runs (`check`, the guard), and after it ends (`done`, the guard).
const LIFECYCLE: &[&str] = &[
    "boot",
    "boot_many",
    "shutdown",
    "shutdown_all",
    "delete",
    "rename",
    "clone",
    "create",
    "import",
    "relocate",
    "erase",
    "reclaim",
    "tooling_cleanup",
    // Deletes and rebuilds a device under the same name; a link changes what a device is tied to.
    "golden_ensure",
    "link",
    "unlink",
    // A session or a pool makes, erases and deletes devices of its own.
    "session_open",
    "session_close",
    "pool_run",
    "pool_drain",
    "pool_delete",
];

/// The most resolutions kept: past it the expired go, and if none had, all do.
const RESOLUTION_CAP: usize = 256;

/// What a resolution is for: the query, the device set and the platform, as the call wrote them.
type ResolutionKey = (String, Option<String>, Option<String>);

#[derive(Default)]
struct Resolutions {
    /// Bumped by every forgetting: a lookup that began before one never fills the cache after it.
    generation: u64,
    entries: HashMap<ResolutionKey, (Instant, Resolved)>,
}

/// What one client has done to the devices, which its policy and shutdowns are judged by.
#[derive(Default)]
struct Client {
    /// UDIDs of the devices it created (`create`, `clone`, `import`).
    created: BTreeSet<String>,
    /// UDIDs of the devices it booted: ones that weren't running when it asked.
    booted: BTreeSet<String>,
    /// Ids of the audio captures it started: `audio_capture_stop` names one by id, and the ids are
    /// a counter, so a client with a device list may stop only its own.
    captures: BTreeSet<String>,
    /// The owners (`session:<id>`) of the broker sessions it opened and hasn't closed: the apps those
    /// installed are its own to clear (#5513).
    sessions: BTreeSet<String>,
}

impl Default for Safety {
    /// Confirmations and admission, no device limits, no audit log.
    fn default() -> Safety {
        Safety::new(Policy::default(), None)
    }
}

static SHARED: OnceLock<Arc<Safety>> = OnceLock::new();

impl Safety {
    pub fn new(policy: Policy, audit: Option<AuditLog>) -> Safety {
        let named = policy.client_names().map(|name| (name.to_owned(), Arc::new(policy.for_client(name)))).collect();
        Safety {
            named,
            fallback: Arc::new(policy.default.clone()),
            audit: audit.map(Arc::new),
            clients: Mutex::default(),
            seal: RandomState::new(),
            resolutions: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    /// Another `Safety` for one session-scoped token ([`crate::scope`]): the rules everyone not
    /// named by the policy gets, with `narrow` applied on top, and the same audit log. It starts
    /// with nothing created or booted, and has no named clients: whatever a scoped client
    /// declares as its name, it gets these rules.
    pub fn scoped(&self, narrow: impl FnOnce(&mut ClientPolicy)) -> Safety {
        self.scoped_from(&self.fallback, narrow)
    }

    /// The same from the rules of `client` instead.
    pub fn scoped_for(&self, client: &str, narrow: impl FnOnce(&mut ClientPolicy)) -> Safety {
        self.scoped_from(&self.policy_for(client), narrow)
    }

    fn scoped_from(&self, policy: &ClientPolicy, narrow: impl FnOnce(&mut ClientPolicy)) -> Safety {
        let mut policy = policy.clone();
        narrow(&mut policy);
        Safety {
            named: HashMap::new(),
            fallback: Arc::new(policy),
            audit: self.audit.clone(),
            clients: Mutex::default(),
            seal: RandomState::new(),
            resolutions: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    /// Another `Safety` with `narrow` applied to every client's rules, named ones included, and the
    /// same audit log: a server bound to one session (`crate::bind`).
    pub fn narrowed(&self, narrow: impl Fn(&mut ClientPolicy)) -> Safety {
        let named = self.named.iter().map(|(name, rules)| {
            let mut policy = (**rules).clone();
            narrow(&mut policy);
            (name.clone(), Arc::new(policy))
        });
        Safety { named: named.collect(), ..self.scoped(&narrow) }
    }

    /// The rules a client with no policy of its own gets.
    pub fn default_policy(&self) -> Arc<ClientPolicy> {
        self.fallback.clone()
    }

    /// Makes `safety` what every server made without one of its own uses, for the rest of the
    /// process: `simee mcp` calls it once, before serving, so the transports needn't pass it along.
    pub fn install(safety: Safety) -> Result<(), &'static str> {
        SHARED.set(Arc::new(safety)).map_err(|_| "the MCP safety settings are already installed")
    }

    /// What a server without its own uses: what [`Safety::install`] put there, or the defaults.
    pub fn shared() -> Arc<Safety> {
        SHARED.get().cloned().unwrap_or_else(|| Arc::new(Safety::default()))
    }

    fn clients(&self) -> std::sync::MutexGuard<'_, HashMap<String, Client>> {
        self.clients.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The device of each session a call was judged by, by the session's id.
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `client` may have a token for `device`, which `session_open` gave it (and made for
    /// it, when `created`).
    pub fn may_open(&self, backend: &dyn Backend, client: &str, device: &str, created: bool) -> Result<bool, String> {
        let policy = self.policy_for(client);
        if !policy.limited() {
            return Ok(true);
        }
        Limit { safety: self, backend, client, policy: &policy }.opened(device, created)
    }

    /// The rules of the client `name`.
    pub fn policy_for(&self, name: &str) -> Arc<ClientPolicy> {
        self.named.get(name).unwrap_or(&self.fallback).clone()
    }

    /// The path of the audit log, if there is one.
    pub fn audit_path(&self) -> Option<std::path::PathBuf> {
        self.audit.as_ref().map(|log| log.path())
    }

    /// Whether there is an audit log to write.
    pub fn audits(&self) -> bool {
        self.audit.is_some()
    }

    /// Writes one call to the audit log, if there is one.
    pub fn record(&self, entry: &Entry) {
        if let Some(log) = &self.audit {
            log.record(entry);
        }
    }

    /// A backend that does what the policy allows `client`, and no more.
    pub fn guard(self: &Arc<Safety>, backend: Arc<dyn Backend>, client: &str) -> Arc<dyn Backend> {
        let policy = self.policy_for(client);
        if !policy.read_only && policy.devices.is_none() {
            // No policy to apply, but its lifecycle calls change what a limited client's kept
            // resolutions say, whether they end well or not.
            return Arc::new(Forgetting { inner: backend, safety: self.clone(), client: client.to_owned() });
        }
        Arc::new(Guard { inner: backend, safety: self.clone(), client: client.to_owned(), policy })
    }

    fn resolutions(&self) -> std::sync::MutexGuard<'_, Resolutions> {
        self.resolutions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops every cached resolution, and any lookup in flight from filling the cache.
    fn forget_resolutions(&self) {
        let mut cache = self.resolutions();
        cache.generation += 1;
        cache.entries.clear();
    }

    /// Makes every cached resolution `by` older (a test's clock).
    #[cfg(test)]
    fn age_resolutions(&self, by: Duration) {
        for (at, _) in self.resolutions().entries.values_mut() {
            *at -= by;
        }
    }

    /// [`resolve_in`] for the policy's judgment, which needs only a device's UDID and name: the
    /// answer of under [`RESOLUTION_TTL`] ago, unless a lifecycle call has run since. `booted` is
    /// whichever device is running now, which any process starts or stops: never kept. A failure
    /// isn't kept either.
    fn resolve_for_policy(
        &self,
        backend: &dyn Backend,
        query: &str,
        set: Option<&Value>,
        platform: Option<&Value>,
    ) -> Result<Resolved, String> {
        // `booted` is whichever device runs now and `emulator-<port>` whichever AVD runs on that
        // port: any process starts or stops them.
        if query.eq_ignore_ascii_case("booted") || query.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("emulator-")) {
            return resolve_in(backend, query, set, platform);
        }
        let key = (query.to_owned(), set.map(Value::to_string), platform.map(Value::to_string));
        let generation = {
            let cache = self.resolutions();
            if let Some((at, device)) = cache.entries.get(&key)
                && at.elapsed() < RESOLUTION_TTL
            {
                return Ok(device.clone());
            }
            cache.generation
        };
        let device = resolve_in(backend, query, set, platform)?;
        let mut cache = self.resolutions();
        if cache.generation == generation {
            if cache.entries.len() >= RESOLUTION_CAP {
                cache.entries.retain(|_, (at, _)| at.elapsed() < RESOLUTION_TTL);
                if cache.entries.len() >= RESOLUTION_CAP {
                    cache.entries.clear();
                }
            }
            cache.entries.insert(key, (Instant::now(), device.clone()));
        }
        Ok(device)
    }

    /// Whether `query` is, as written, the UDID of a device `client` created: that device is its
    /// own whatever its name, and a UDID selects before any name does, so it needs no lookup.
    /// (Other sets have other UDIDs: a call naming one is looked up.)
    fn is_created_udid(&self, client: &str, query: &str, set: Option<&Value>) -> bool {
        set.is_none() && sim_core::device::is_udid(query) && self.clients().get(client).is_some_and(|c| c.created.contains(query))
    }

    fn may_touch(&self, client: &str, policy: &ClientPolicy, device: &Resolved) -> bool {
        let clients = self.clients();
        let empty = BTreeSet::new();
        let created = clients.get(client).map_or(&empty, |c| &c.created);
        policy.allows_device(&device.udid, &device.name, created)
    }

    /// Whether `client` may touch every member of the links a link method acts on beyond the
    /// devices it names ([`linked_members`]), as the refusal that says why not.
    fn permit_links(&self, backend: &dyn Backend, client: &str, policy: &ClientPolicy, method: &str, params: &Value) -> Result<(), String> {
        for (member, _) in linked_members(backend, method, params).map_err(|e| unresolved_refusal(method, &e))? {
            if !self.may_touch(client, policy, &member) {
                return Err(device_refusal(policy, method, &member.udid, Some(&member)));
            }
        }
        Ok(())
    }

    /// Whether `client` may touch the device of each recording a call names. One is named by its id, and judged by
    /// the device it records, which its manifest says. One that can't be read can't be checked, so the call is refused.
    fn permit_recording(
        &self,
        backend: &dyn Backend,
        client: &str,
        policy: &ClientPolicy,
        method: &str,
        params: &Value,
    ) -> Result<(), String> {
        let names_one = matches!(
            method,
            "record_status"
                | "record_stop"
                | "record_mark"
                | "record_track_append"
                | "recording"
                | "recording_events"
                | "recording_frame"
                | "recording_attach"
                | "recording_track_import"
                | "recording_export"
                | "recording_files"
                | "recording_hold"
                | "recording_release"
                | "recording_delete"
        );
        let keys: &[&str] = match method {
            "recording_motion" => &["before", "after"],
            _ if names_one => &["id"],
            _ => &[],
        };
        for id in keys.iter().filter_map(|k| params.get(*k)?.as_str()) {
            // Before every append a client makes: not the time to count a running track's rows.
            let manifest = backend.call("recording", &json!({"id": id, sim_api::UNCOUNTED: true}))?;
            let query = manifest["device"]["id"].as_str().unwrap_or("");
            let device = resolve_in(backend, query, call_set(params), None).map_err(|e| unresolved_refusal(method, &e))?;
            if !self.may_touch(client, policy, &device) {
                return Err(device_refusal(policy, method, query, Some(&device)));
            }
        }
        Ok(())
    }

    /// Looks at a call before it runs.
    pub fn check(&self, backend: &dyn Backend, client: &str, tool: &str, args: &Value) -> Verdict {
        if LIFECYCLE.contains(&tool) {
            self.forget_resolutions();
        }
        let policy = self.policy_for(client);
        if policy.read_only && !tools::read_only_call(tool, args) {
            return Verdict::Refuse(read_only_refusal(tool));
        }
        // One session's client acts as that session's owner and no other (its call that names none does).
        if let Some(own) = &policy.owner
            && let Some(owner) = args.get("owner").filter(|o| !o.is_null() && o.as_str() != Some(own))
        {
            return Verdict::Refuse(format!(
                "{REFUSED}`{tool}` names the owner {owner}, which this client may not act as (it acts as `{own}`, its session's): leave `owner` out (docs/mcp-safety.md)"
            ));
        }
        if tool == "console"
            && let Some(refusal) = console_refusal(args)
        {
            return Verdict::Refuse(refusal);
        }
        // `all_devices` deletes every AVD the plan lists, in homes and for devices the policy can't
        // enumerate here: a client limited to some devices can only name its own.
        if tool == "tooling_cleanup"
            && policy.devices.is_some()
            && sim_api::cleanup_executes(args)
            && args.get("all_devices") == Some(&Value::Bool(true))
        {
            return Verdict::Refuse(format!(
                "{REFUSED}`tooling_cleanup` with `all_devices` deletes every device the plan lists, which this client's device policy doesn't allow: name the devices in `devices` (docs/mcp-safety.md)"
            ));
        }
        // An iOS cleanup clears the caches of every simulator that isn't running and deletes
        // runtimes the whole host shares: it names no device a limit could be checked against.
        if tool == "tooling_cleanup"
            && policy.devices.is_some()
            && sim_api::cleanup_executes(args)
            && args.get("platform").and_then(Value::as_str) == Some("ios")
        {
            return Verdict::Refuse(format!(
                "{REFUSED}`tooling_cleanup` with `platform: ios` clears the caches of every simulator that isn't running and deletes runtimes every device shares, which this client's device policy doesn't allow (docs/mcp-safety.md)"
            ));
        }
        // A reclaim selects by rules over every device on the host (and runtimes they share): it
        // names no device a limit could be checked against.
        if tool == "reclaim" && policy.devices.is_some() && sim_api::reclaim_executes(args) {
            return Verdict::Refuse(format!(
                "{REFUSED}`reclaim` with `dry_run: false` deletes devices, images and runtimes chosen by rule across the host, which this client's device policy doesn't allow (docs/mcp-safety.md)"
            ));
        }
        let mut changed: Option<Value> = None;
        if ADMITTED.contains(&tool)
            && let Err(refusal) = self.admit(&policy, tool, args, &mut changed)
        {
            return Verdict::Refuse(refusal);
        }
        let sometimes = destructive_args(tool, args);
        // `perf_retention` with no limit named reads the settings; only a change can delete history.
        // A `tooling_install` dry run installs nothing: it reports what would run, so it asks nobody.
        let reads_only = (tool == "perf_retention"
            && ["raw_h", "mid_d", "long_d", "records_gb"].iter().all(|k| args.get(*k).is_none_or(Value::is_null)))
            || (matches!(tool, "tooling_install" | "host_app_setup") && args.get("dry_run") == Some(&Value::Bool(true)));
        let asks = (CONFIRM.contains(&tool) && !reads_only) || policy.confirm_also.contains(tool) || sometimes.is_some();
        if (asks || may_confirm(tool)) && args.get("confirm").is_some() {
            let mut stripped = changed.take().unwrap_or_else(|| args.clone());
            if let Some(fields) = stripped.as_object_mut() {
                fields.remove("confirm");
            }
            changed = Some(stripped);
        }
        if asks && CONFIRMED_BY_SERVER.contains(&tool) {
            let mut with = changed.take().unwrap_or_else(|| args.clone());
            if let Some(fields) = with.as_object_mut() {
                fields.insert("confirm".into(), Value::Bool(true));
            }
            changed = Some(with);
        }
        // Devices whose state decides what this call is (and what it leaves behind).
        let wants_state = asks || matches!(tool, "boot" | "boot_many");
        // In the call's set: a name or alias is another device (another UDID) in each set.
        let set = call_set(args);
        let resolved: Vec<(String, Result<Resolved, String>)> = if wants_state {
            device_queries(tool, args).into_iter().map(|q| (q.clone(), resolve_in(backend, &q, set, call_platform(args)))).collect()
        } else {
            Vec::new()
        };
        // Before anyone is asked to confirm, what the policy forbids is refused.
        if asks && policy.devices.is_some() {
            for (query, device) in &resolved {
                match device {
                    Ok(d) if self.may_touch(client, &policy, d) => {}
                    Ok(d) => return Verdict::Refuse(device_refusal(&policy, tool, query, Some(d))),
                    Err(e) => return Verdict::Refuse(unresolved_refusal(tool, e)),
                }
            }
            if let Err(refusal) = self.permit_links(backend, client, &policy, tool, args) {
                return Verdict::Refuse(refusal);
            }
            if policy.limited()
                && let Err(refusal) = (Limit { safety: self, backend, client, policy: &policy }).judge(tool, args)
            {
                return Verdict::Refuse(refusal);
            }
            // Before the question, which says who holds the recording.
            if policy.limited()
                && let Err(refusal) = self.permit_recording(backend, client, &policy, tool, args)
            {
                return Verdict::Refuse(refusal);
            }
        }
        let known: Vec<Resolved> = resolved.iter().filter_map(|(_, r)| r.as_ref().ok().cloned()).collect();
        let mut prepared = Prepared { args: changed, resolved: known, preauthorized: None };
        if !asks {
            return Verdict::Go(prepared);
        }
        // A device that doesn't exist can't be hurt: don't ask whether to shut down, delete or erase
        // it, let the method say there is no such device.
        if sometimes.is_none()
            && !resolved.is_empty()
            && resolved.iter().all(|(_, r)| r.as_ref().is_err_and(|e| e.starts_with("no device matches")))
        {
            return Verdict::Go(prepared);
        }
        // A shutdown of what this client started is its own to end; anything else it asks about.
        let own_to_end = tool == "shutdown" || matches!(sometimes, Some(Destructive::Console(e)) if e.ends_emulator && !e.deletes_snapshot);
        if own_to_end && !policy.confirm_also.contains(tool) {
            let clients = self.clients();
            let booted = clients.get(client).map(|c| &c.booted);
            let all_ours =
                !resolved.is_empty() && resolved.iter().all(|(_, r)| r.as_ref().is_ok_and(|d| booted.is_some_and(|b| b.contains(&d.udid))));
            if all_ours {
                return Verdict::Go(prepared);
            }
        }
        if sometimes.is_none()
            && let Some(session) = preauthorized(&policy, tool, args, &resolved)
        {
            prepared.preauthorized = Some(session.to_owned());
            return Verdict::Go(prepared);
        }
        // Clearing an app the client's own session installed, on that session's device (#5513).
        if matches!(sometimes, Some(Destructive::ClearsData))
            && !policy.confirm_also.contains(tool)
            && let Some(udid) = self.own_installed_app(backend, client, &policy, args, &resolved)
        {
            // Run on the device that was judged: a name may be another device's by then.
            let mut pinned = prepared.args.take().unwrap_or_else(|| args.clone());
            pinned["device"] = udid.into();
            prepared.args = Some(pinned);
            return Verdict::Go(prepared);
        }
        // The pair an `unlink {link}` removes, by its members' names (the id alone says nothing).
        let pair = if tool == "unlink" { linked_members(backend, tool, args).unwrap_or_default() } else { Vec::new() };
        let what = if tool == "reclaim" {
            // What the run deletes, read now as the plan it must hash to: a person says yes to
            // named items and a size, not to a token.
            let preview = reclaim_preview(backend, args);
            // A run that named items and sent no token is pinned to this plan's: if the selection
            // changes after the person answers, it replans and deletes nothing, as a rule's run does.
            if args.get("plan_token").and_then(Value::as_str).is_none()
                && let Ok(token) = preview.as_ref().map(|p| p["plan_token"].as_str().map(str::to_owned))
                && let Some(token) = token
            {
                let mut pinned = prepared.args.clone().unwrap_or_else(|| args.clone());
                if let Some(fields) = pinned.as_object_mut() {
                    fields.insert("plan_token".into(), Value::String(token));
                }
                prepared.args = Some(pinned);
            }
            reclaim_what(args, Some(preview))
        } else {
            let mut what = what_it_does(tool, args, &resolved, sometimes, &pair);
            if tool == "recording_delete" {
                what.push_str(&who_holds(backend, args));
            }
            what
        };
        let sent = prepared.args.as_ref().unwrap_or(args);
        let state = self.seal_state(client, tool, sent);
        Verdict::Confirm(Confirmation { tool: tool.to_owned(), message: format!("An agent asks to {what}."), state, what }, prepared)
    }

    /// The device's UDID when `install {existing, reset_data}` clears an app that the session the call
    /// is in put on that session's own device (#5513). `None` whenever any of it isn't certain:
    ///
    /// - the call carries the session's `owner`, and this client opened that session through this
    ///   server and hasn't closed it (or its token is scoped to it): an owner is no secret (`sessions`
    ///   lists them), so carrying one isn't enough;
    /// - the broker, asked now, has the session open on the very device the call names, and that app
    ///   in its `installed`: the apps that weren't on the device before the session.
    fn own_installed_app(
        &self,
        backend: &dyn Backend,
        client: &str,
        policy: &ClientPolicy,
        args: &Value,
        resolved: &[(String, Result<Resolved, String>)],
    ) -> Option<String> {
        let app = args.get("existing")?.as_str()?;
        let owner = args.get("owner")?.as_str()?;
        // Another set's device, or a call that asks for more than the clear.
        if ["set", "path", "paths", "user"].iter().any(|k| args.get(*k).is_some_and(|v| !v.is_null())) {
            return None;
        }
        let opened = self.clients().get(client).is_some_and(|c| c.sessions.contains(owner));
        if !opened && policy.owner.as_deref() != Some(owner) {
            return None;
        }
        let [(_, Ok(device))] = resolved else { return None };
        let listed = backend.call("sessions", &json!({})).ok()?;
        let session = listed["sessions"].as_array()?.iter().find(|s| s["lease"]["owner"] == owner)?;
        let installed = session["installed"].as_array()?.iter().any(|a| a == app);
        (session["state"] == "open" && session["device"] == device.udid && installed).then(|| device.udid.clone())
    }

    /// The admission mode a boot or creation takes: the policy's unless the agent asked for a
    /// stricter or an equal one.
    fn admit(&self, policy: &ClientPolicy, tool: &str, args: &Value, changed: &mut Option<Value>) -> Result<(), String> {
        if policy.admission == AdmissionMode::Ignore {
            return Ok(());
        }
        match args.get("admission") {
            None | Some(Value::Null) => {
                let mut with = args.clone();
                if let Some(fields) = with.as_object_mut() {
                    fields.insert("admission".into(), "refuse".into());
                }
                *changed = Some(with);
                Ok(())
            }
            Some(Value::String(mode)) if mode != "ignore" => Ok(()),
            Some(_) => Err(format!(
                "{REFUSED}`{tool}` goes through the host's admission (docs/mcp-safety.md): use `admission: \"refuse\"` to fail fast with the \
                 verdict, or `\"wait\"` (`boot`, `boot_many`) to wait for room. `ignore` is the operator's to allow (`simee mcp --admission ignore`)"
            )),
        }
    }

    fn seal_state(&self, client: &str, tool: &str, args: &Value) -> String {
        format!("{:016x}", self.seal.hash_one((client, tool, args.to_string())))
    }

    /// What a call that succeeded has changed about the client's devices.
    pub fn done(&self, client: &str, tool: &str, prepared: &Prepared, args: &Value, result: &Value) {
        if LIFECYCLE.contains(&tool) {
            self.forget_resolutions();
        }
        let mut clients = self.clients();
        let state = clients.entry(client.to_owned()).or_default();
        // A restored snapshot can bring back a person's app under an id the session installed.
        if (tool == "device_snapshot" && !tools::read_only_call(tool, args))
            || (tool == "console" && console_commands(args).iter().any(|c| c.to_ascii_lowercase().contains("snapshot")))
        {
            state.sessions.clear();
        }
        match tool {
            "session_open" => {
                // The lease's: the session's own `owner` may be a name its client picked.
                if let Some(owner) = result["lease"]["owner"].as_str() {
                    state.sessions.insert(owner.to_owned());
                }
                if result["created"] == true {
                    state.created.extend(result["device"].as_str().map(str::to_owned));
                }
            }
            "session_close" => {
                if let Some(id) = args["session"].as_str() {
                    state.sessions.remove(&format!("session:{id}"));
                }
            }
            "boot" | "boot_many" => {
                let clones = result["cloned"].as_array().into_iter().flatten().filter_map(|c| c["device"].as_str().map(str::to_owned));
                state.created.extend(clones);
                state.booted.extend(prepared.resolved.iter().filter(|d| !d.running).map(|d| d.udid.clone()));
            }
            // Devices made on the way: a pool's, clones of a golden.
            "pool_run" => {
                let made = result["passes"].as_array().into_iter().flatten().flat_map(|p| p["created"].as_array().into_iter().flatten());
                state.created.extend(made.filter_map(|id| id.as_str().map(str::to_owned)));
            }
            "golden_ensure" if result["built"] == true => {
                state.created.extend(result["golden"]["udid"].as_str().map(str::to_owned));
            }
            "create" | "clone" | "import" => {
                let device = if tool == "import" { &result["device"] } else { result };
                if let Some(udid) = device["udid"].as_str() {
                    state.created.insert(udid.to_owned());
                    // `create {boot: true}` started it too (it wasn't running: it was just made).
                    if tool == "create" && result.get("boot").is_some_and(|b| !b.is_null()) {
                        state.booted.insert(udid.to_owned());
                    }
                }
            }
            "audio_capture_start" => {
                if let Some(id) = result["capture_id"].as_str() {
                    state.captures.insert(id.to_owned());
                }
            }
            "audio_capture_stop" => {
                if let Some(id) = args["capture_id"].as_str() {
                    state.captures.remove(id);
                }
            }
            "delete" => {
                for d in &prepared.resolved {
                    state.created.remove(&d.udid);
                    state.booted.remove(&d.udid);
                }
            }
            "shutdown" => {
                for d in &prepared.resolved {
                    state.booted.remove(&d.udid);
                }
            }
            "console" if matches!(destructive_args(tool, args), Some(Destructive::Console(e)) if e.ends_emulator) => {
                for d in &prepared.resolved {
                    state.booted.remove(&d.udid);
                }
            }
            _ => {}
        }
    }
}

/// What [`Safety::check`] says about a call.
pub enum Verdict {
    /// Run it.
    Go(Prepared),
    /// Don't: the message says why and what the client can do.
    Refuse(String),
    /// Only with a confirmation: ask for it, then run the call as prepared.
    Confirm(Confirmation, Prepared),
}

/// A call as it will run.
#[derive(Default)]
pub struct Prepared {
    /// The arguments the call runs with if they aren't the client's (admission added, `confirm`
    /// removed).
    pub args: Option<Value>,
    /// The devices the call names, as they were before it ran.
    resolved: Vec<Resolved>,
    /// The session whose opener preauthorized it, for the audit log.
    pub(crate) preauthorized: Option<String>,
}

impl Prepared {
    pub fn args<'a>(&'a self, sent: &'a Value) -> &'a Value {
        self.args.as_ref().unwrap_or(sent)
    }
}

/// Whether a session's opener may preauthorize `tool`: one that always confirms, about the one device it
/// must name, and that a session's token is served.
pub fn may_preauthorize(tool: &str) -> bool {
    CONFIRM.contains(&tool) && device_param(tool) == Some(true) && !crate::scope::is_fleet(tool)
}

/// The session whose opener named `tool` ahead of time, when the call is on that session's own device: named by
/// its id as written, in the default device set, and resolved to that id. Anything else (another spelling, a
/// device of the same name on the other platform) is asked about as ever, and so is a tool the server's policy
/// asks to confirm.
fn preauthorized<'a>(
    policy: &'a ClientPolicy,
    tool: &str,
    args: &Value,
    resolved: &[(String, Result<Resolved, String>)],
) -> Option<&'a str> {
    let grant = policy.preauthorized.as_ref().filter(|g| g.tools.contains(tool))?;
    let own = policy.default_device.as_deref()?;
    let [(query, Ok(device))] = resolved else { return None };
    let on_its_own = query == own && device.udid == own && call_set(args).is_none();
    (on_its_own && may_preauthorize(tool) && !policy.confirm_also.contains(tool)).then_some(&*grant.session)
}

/// What a client is asked to agree to.
pub struct Confirmation {
    tool: String,
    /// What the user reads.
    pub message: String,
    /// What is being agreed to, as a clause (`erase iPhone 17 (UDID)`).
    what: String,
    /// Ties an answer to the call it was for (`requestState`, in the current revision).
    state: String,
}

/// The key of the confirmation in `inputRequests`, and the field in its form.
const ASK: &str = "confirm";

/// What a person said.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No(String),
}

impl Confirmation {
    /// The `elicitation/create` parameters (form mode): one yes/no, defaulting to no.
    pub fn elicit_params(&self) -> Value {
        json!({"mode": "form",
            "message": format!("{} This can't be undone, except what is only stopped. Allow it?", self.message),
            "requestedSchema": {"type": "object",
                "properties": {ASK: {"type": "boolean", "title": "Allow", "description": self.what, "default": false}},
                "required": [ASK]}})
    }

    /// The current revision's way to ask: a result that says it needs input, which the client
    /// answers by calling again with `inputResponses` and the same `requestState`.
    pub fn input_required(&self) -> Value {
        json!({"resultType": "input_required",
            "inputRequests": {ASK: {"method": "elicitation/create", "params": self.elicit_params()}},
            "requestState": self.state})
    }

    /// What the client's retry says: `None` when it doesn't answer this call's question.
    pub fn answered_in(&self, params: &Value) -> Option<Answer> {
        if params.get("requestState").and_then(Value::as_str) != Some(self.state.as_str()) {
            return None;
        }
        params.get("inputResponses").and_then(|r| r.get(ASK)).map(Confirmation::read)
    }

    /// An `ElicitResult` as an answer: yes only for an accepted form that says yes.
    pub fn read(result: &Value) -> Answer {
        match result.get("action").and_then(Value::as_str) {
            Some("accept") if result["content"][ASK] == true => Answer::Yes,
            Some("accept") => Answer::No("the user accepted the form without allowing it".into()),
            Some("decline") => Answer::No("the user declined".into()),
            Some("cancel") => Answer::No("the user dismissed the question".into()),
            _ => Answer::No("the client sent no usable answer".into()),
        }
    }

    /// The refusal for a client that wasn't asked.
    pub fn needs_argument(&self, why: &str) -> String {
        format!(
            "{REFUSED}`{tool}` needs the user's confirmation: {what}. {why} Ask the user, and only if they agree call `{tool}` again \
             with `confirm: true` (nothing was done).",
            tool = self.tool,
            what = self.what,
        )
    }

    /// The refusal for a client whose user said no.
    pub fn declined(&self, reason: &str) -> String {
        format!("{REFUSED}`{}` was not confirmed: {reason} ({}). Nothing was done.", self.tool, self.what)
    }
}

/// A device a call names, as it was when the call arrived.
#[derive(Clone, Debug, PartialEq)]
struct Resolved {
    udid: String,
    name: String,
    running: bool,
}

/// The device set a call acts in (iOS methods take `set?`); `None` is the default set.
fn call_set(params: &Value) -> Option<&Value> {
    params.get("set").filter(|s| !s.is_null())
}

/// The platform a call picks its device from (`ios` or `android`), where it says one: the same
/// name can be an iOS device and an AVD, and the API resolves `device` among the platform's own.
fn call_platform(params: &Value) -> Option<&Value> {
    params.get("platform").filter(|p| !p.is_null())
}

/// The device `query` names (a UDID, a name, `booted`) in the device set `set`, by the API's own
/// lookup (a device has a different UDID in each set); `None` is the default lookup.
///
/// Passive (`sim_api::PASSIVE`): it runs before a confirmation is asked and for every call a
/// device-limited client makes, so it never unparks a parked device (#653); `info` answers from
/// the host either way.
fn resolve_in(backend: &dyn Backend, query: &str, set: Option<&Value>, platform: Option<&Value>) -> Result<Resolved, String> {
    let mut params = json!({"device": query, sim_api::PASSIVE: true});
    if let Some(platform) = platform {
        params["platform"] = platform.clone();
    }
    if let Some(set) = set {
        params["set"] = set.clone();
    }
    let info = backend.call("info", &params)?;
    let device = &info["device"];
    let udid = device["udid"].as_str().ok_or_else(|| format!("`info` doesn't say which device `{query}` is"))?;
    let state = device["state"].as_str().unwrap_or("");
    Ok(Resolved {
        udid: udid.to_owned(),
        name: device["name"].as_str().unwrap_or(udid).to_owned(),
        running: state.eq_ignore_ascii_case("booted") || state.eq_ignore_ascii_case("booting"),
    })
}

/// Whether a tool's input has a `device` that names a device to act on, and whether the call
/// needs it. (`create`'s `device` is the hardware profile of a new AVD, not a device.)
fn device_param(tool: &str) -> Option<bool> {
    static TOOLS: OnceLock<HashMap<&'static str, bool>> = OnceLock::new();
    let tools = TOOLS.get_or_init(|| {
        sim_api::METHODS
            .iter()
            .filter(|(method, ..)| *method != "create")
            .filter_map(|(method, params, _)| {
                let first = params.split([',', ';']).map(str::trim).find(|p| p.trim_end_matches('?') == "device")?;
                Some((*method, !first.ends_with('?')))
            })
            .collect()
    });
    if tool == VIEW_TOOL { Some(false) } else { tools.get(tool).copied() }
}

/// The devices a call names, as the client wrote them. A tool that needs a `device` and gets none
/// means the booted one; one that only filters by it (`streams`) means all, which names none.
fn device_queries(tool: &str, args: &Value) -> Vec<String> {
    // The AVDs a cleanup run deletes by name: each is judged against the client's device limit.
    if tool == "tooling_cleanup" {
        return sim_api::cleanup_devices(args);
    }
    // The device an app is taken from.
    if tool == "host_app" {
        return args.get("from_device").and_then(Value::as_str).map(str::to_owned).into_iter().collect();
    }
    if matches!(tool, "boot_many" | "android_test" | "link") {
        return args.get("devices").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    }
    // The scene's device list is judged beside its `device` (the one a turn or a position is for):
    // a listed device's existence and body size are otherwise answered to a client that may not touch it.
    if tool == "scene_set" && args.get("devices").is_some_and(|d| !d.is_null()) {
        let mut named: Vec<String> = match args.get("device") {
            Some(Value::String(q)) => vec![q.clone()],
            _ => Vec::new(),
        };
        named.extend(args["devices"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)));
        return named;
    }
    let Some(required) = device_param(tool) else { return Vec::new() };
    match args.get("device") {
        None | Some(Value::Null) if tool == VIEW_TOOL || required => vec!["booted".to_owned()],
        Some(Value::String(q)) => vec![q.clone()],
        // Not a string, or a listing of everything: the method's own answer.
        _ => Vec::new(),
    }
}

/// Every device a call names for the policy to judge: its `device`s, and the devices whose screens
/// it asks to show on a camera (`camera_link`'s `source`, `boot`'s `camera_back` and
/// `camera_front`, as `device:<name>`). Linking a forbidden device's screen to an allowed device's
/// camera hands the allowed device the forbidden one's screen.
///
/// Returns the `device`s and, apart, the camera sources: sim-api resolves a source without the
/// call's `platform` (`simee_api_camera::device::describe`: a saved `android:` or `ios:` kind, else an
/// exact-case AVD id first, otherwise the simulator, `booted` included), so the policy must too (`Guard::permit_source`).
fn named_devices(tool: &str, args: &Value) -> (Vec<String>, Vec<String>) {
    let named = reach::also_named(tool, args).unwrap_or_else(|| device_queries(tool, args));
    let mut shown = Vec::new();
    let sources: &[&str] = match tool {
        "camera_link" => &["source"],
        "boot" | "boot_many" => &["camera_back", "camera_front"],
        _ => &[],
    };
    for key in sources {
        if let Some(device) = args.get(*key).and_then(Value::as_str).and_then(sim_api::source_device) {
            shown.push(device);
        }
    }
    (named, shown)
}

/// The members of the links a link method (or a `boot {companions}`) acts on that the call doesn't name: the link `link` (an
/// id) names, and for `unlink` and `link_status` by `device`, every link of that device (an `unlink`
/// removes them all, and a status shows the other member). They are read from `links` in the call's
/// set, since an id says no device. An id that isn't among them can't be checked, so it is an error.
fn linked_members(backend: &dyn Backend, method: &str, params: &Value) -> Result<Vec<(Resolved, String)>, String> {
    // `boot {companions}` starts the devices linked to its device, which the call doesn't name.
    let companions = method == "boot" && params.get("companions") == Some(&Value::Bool(true));
    if !companions && !matches!(method, "link" | "unlink" | "link_status") {
        return Ok(Vec::new());
    }
    // `boot` has no `link` (sim-api reads none): its companions are those of `device`, whatever `link` says.
    let id = params.get("link").and_then(Value::as_str).filter(|_| !companions);
    let device = params.get("device").and_then(Value::as_str).filter(|_| method != "link");
    let device = if companions { device.or(Some("booted")) } else { device };
    if id.is_none() && device.is_none() {
        return Ok(Vec::new());
    }
    let mut query = json!({});
    let set = call_set(params);
    if let Some(set) = set {
        query["set"] = set.clone();
    }
    let listed = backend.call("links", &query)?;
    let rows = listed.as_array().map(Vec::as_slice).unwrap_or_default();
    let member_ids = |row: &Value| -> Vec<String> {
        row["members"].as_array().into_iter().flatten().filter_map(|m| m["device"].as_str().map(str::to_owned)).collect()
    };
    let touched: Vec<&Value> = match (id, device) {
        (Some(id), _) => {
            let found: Vec<&Value> = rows.iter().filter(|r| r["id"].as_str().is_some_and(|i| i.eq_ignore_ascii_case(id))).collect();
            if found.is_empty() {
                return Err(format!("no link `{id}` to check its devices against"));
            }
            found
        }
        (None, Some(query)) => {
            // In the call's set, where the links were read: a device has another UDID in each set.
            let udid = resolve_in(backend, query, set, call_platform(params))?.udid;
            rows.iter().filter(|r| member_ids(r).contains(&udid)).collect()
        }
        (None, None) => Vec::new(),
    };
    Ok(touched
        .into_iter()
        .flat_map(|row| row["members"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| {
            let udid = m["device"].as_str()?.to_owned();
            let name = m["name"].as_str().map_or_else(|| udid.clone(), str::to_owned);
            let role = m["role"].as_str().unwrap_or("device").to_owned();
            Some((Resolved { udid, name, running: m["running"] == true }, role))
        })
        .collect())
}

/// Who holds the recording a `recording_delete` names to copy it, now, for its confirmation; empty when nobody does.
fn who_holds(backend: &dyn Backend, args: &Value) -> String {
    let unread = "; whether a program holds it to copy it couldn't be read";
    let Ok(status) = backend.call("record_status", &json!({"id": args["id"]})) else { return unread.to_owned() };
    if !status["holds_error"].is_null() {
        return unread.to_owned();
    }
    let holds: Vec<String> = status["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let who = h["label"].as_str().map_or_else(|| "a program that gave no label".to_owned(), |l| format!("`{l}`"));
            match h["until_unix_ms"].as_i64() {
                Some(ms) => format!("{who} until {} UTC", sim_core::cert::datetime_ms(ms)),
                None => format!("{who} until {} s after it ends", h["ttl_s"]),
            }
        })
        .collect();
    if holds.is_empty() {
        return String::new();
    }
    let refused = if args.get("force") == Some(&Value::Bool(true)) { "" } else { ", so without `force` it is refused" };
    format!("; it is held now by {}{refused}", holds.join(", "))
}

/// How many of a reclaim's items a confirmation names before "and N more".
const RECLAIM_NAMED: usize = 5;

/// The plan a reclaim run would carry out: the same call as a dry run (it only reads).
fn reclaim_preview(backend: &dyn Backend, args: &Value) -> Result<Value, String> {
    let mut plan = args.clone();
    if let Some(fields) = plan.as_object_mut() {
        fields.remove("confirm");
        fields.remove("plan_token");
        fields.insert("dry_run".into(), Value::Bool(true));
    }
    backend.call("reclaim", &plan)
}

/// What a reclaim run does, for its confirmation: the rule, the plan's token (or that it names
/// items and has none), and from `preview` (the plan read now) how many items, how many bytes, and
/// the first few by name.
fn reclaim_what(args: &Value, preview: Option<Result<Value, String>>) -> String {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let rule: Vec<String> = ["items", "unused_days", "orphaned", "broken", "created_by", "kinds", "platform", "trim", "dedupe"]
        .into_iter()
        .filter_map(|k| args.get(k).filter(|v| !v.is_null()).map(|v| format!("{k}: {}", text(v))))
        .collect();
    let rule = if rule.is_empty() { String::new() } else { format!(" ({})", rule.join(", ")) };
    let token = args.get("plan_token").and_then(Value::as_str).filter(|t| !t.is_empty());
    // A trim (#2751) keeps its devices: it removes their regenerable data.
    let trims = args.get("trim") == Some(&Value::Bool(true));
    // So does a dedupe (#2750): it replaces their identical files with clones.
    let dedupes = args.get("dedupe") == Some(&Value::Bool(true));
    let verb = if trims {
        "trim"
    } else if dedupes {
        "dedupe"
    } else {
        "delete"
    };
    let run = match token {
        Some(t) => format!("run the reclaim plan with token `{t}`{rule}"),
        None => format!("run a reclaim of the named items{rule} with no reviewed plan token"),
    };
    let what = match preview {
        None => format!("{verb} everything it selects"),
        Some(Err(e)) => format!("{verb} everything it selects (what that is couldn't be read now: {e})"),
        Some(Ok(plan)) => {
            let selected = plan["selected"].as_array().map(Vec::as_slice).unwrap_or_default();
            let bytes = plan["reclaimable_bytes"].as_u64().unwrap_or(0);
            let mut names: Vec<String> = selected
                .iter()
                .take(RECLAIM_NAMED)
                .map(|i| {
                    let (name, id) = (text(&i["name"]), text(&i["id"]));
                    let label = if name.is_empty() || name == id { format!("`{id}`") } else { format!("`{name}` ({id})") };
                    let bytes = if trims {
                        &i["trim"]["bytes"]
                    } else if dedupes {
                        &i["dedupe"]["bytes"]
                    } else {
                        &i["bytes"]
                    };
                    let size = bytes.as_u64().map_or(String::new(), |b| format!(", {}", sim_core::storage::human_bytes(b)));
                    format!("{label} ({}{size})", text(&i["kind"]))
                })
                .collect();
            if selected.len() > RECLAIM_NAMED {
                names.push(format!("and {} more", selected.len() - RECLAIM_NAMED));
            }
            let changed = match (token, plan["plan_token"].as_str()) {
                (Some(t), Some(now)) if t != now => format!(
                    ". The selection has changed since that plan (it now hashes to `{now}`), so this run deletes nothing and returns the new plan"
                ),
                _ => String::new(),
            };
            if selected.is_empty() {
                format!("{verb} nothing: the plan selects no item now{changed}")
            } else {
                format!(
                    "{verb} {} item{} ({}): {}{changed}",
                    selected.len(),
                    if selected.len() == 1 { "" } else { "s" },
                    sim_core::storage::human_bytes(bytes),
                    names.join(", ")
                )
            }
        }
    };
    let gone = if trims {
        "Trimmed devices stay with their apps and data; only their logs, caches and, on slim devices, rendered wallpapers go"
    } else if dedupes {
        "Deduped devices stay with their apps and data; files identical to another device's become clones of one copy, each checked byte for byte first"
    } else {
        "Devices go with everything on them"
    };
    format!(
        "{run}: {what}. {gone}. Running, kept and linked devices and anything in use are never selected; nothing runs if the \
         selection changed since the plan was reviewed"
    )
}

/// `tool`'s effect on its devices, as a clause the user reads: `erase iPhone 17 (UDID)`.
fn what_it_does(
    tool: &str,
    args: &Value,
    targets: &[(String, Result<Resolved, String>)],
    sometimes: Option<Destructive>,
    pair: &[(Resolved, String)],
) -> String {
    let label = |q: &str, r: &Result<Resolved, String>| match r {
        Ok(d) if d.name != d.udid => format!("`{}` ({})", d.name, d.udid),
        Ok(d) => format!("`{}`", d.udid),
        Err(_) => format!("`{q}`"),
    };
    let on = targets.iter().map(|(q, r)| label(q, r)).collect::<Vec<_>>().join(", ");
    let on = if on.is_empty() { "the device".to_owned() } else { on };
    let text = |key: &str| args.get(key).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).unwrap_or_else(|| "?".into());
    // The app: `bundle_id`, or on Android its alias `package` (#802).
    let app = || sim_api::app_param(args).map_or_else(|| text("bundle_id"), str::to_owned);
    match tool {
        "delete" => format!("delete the device {on} and everything on it"),
        "erase" => format!("erase {on}: its content and settings are deleted"),
        "kill" => match args.get("pid").filter(|v| !v.is_null()) {
            Some(_) => format!(
                "send signal {} to process {} on {on}",
                args.get("signal").map_or_else(|| "KILL".into(), |s| s.to_string()),
                text("pid")
            ),
            None => format!("stop or signal the app {} on {on}", app()),
        },
        "clear_container" => format!("empty `{}` on {on}: an app's data is deleted", text("path")),
        "reset_keychain" => format!("delete every keychain item on {on}"),
        "keystore" => {
            let keys = args.get("alias").and_then(Value::as_str).map_or_else(|| "every key".to_owned(), |a| format!("the key `{a}`"));
            format!("delete {keys} in the keystore of `{}` on {on}: data encrypted with it can't be read again", app())
        }
        "keychain_items" => {
            let named: Vec<String> =
                sim_core::keychain::Selector::FIELDS.iter().filter_map(|k| Some(format!("{k} `{}`", args.get(*k)?.as_str()?))).collect();
            let which =
                if named.is_empty() { "every keychain item".to_owned() } else { format!("the keychain items with {}", named.join(", ")) };
            format!("delete {which} of `{}` on {on}", app())
        }
        "recording_track_import" => format!(
            "replace the track `{}` of the recording `{}` with other rows: the rows it has are deleted and can't be brought back",
            text("track"),
            text("id")
        ),
        "shutdown" => format!("shut down {on}, which this client didn't boot"),
        "unlink" => match args.get("link").and_then(Value::as_str) {
            Some(id) => {
                let members = pair.iter().map(|(d, role)| format!("{role} `{}`", d.name)).collect::<Vec<_>>().join(" and ");
                let named = if members.is_empty() { format!("`{id}`") } else { format!("`{id}` ({members})") };
                if id.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("lnk-")) {
                    // A link simee keeps (headset-phone): no device is shut down or erased.
                    format!("unlink {named}: its forwards and each member's saved copy are removed")
                } else {
                    format!("unlink {named}: CoreSimulator may shut its watch down and erase it")
                }
            }
            None => format!("unlink every link of {on}: CoreSimulator may shut each watch down and erase it"),
        },
        "rm" => format!("remove `{}` from the data of {on}: files are deleted", text("path")),
        "perf_record_delete" => format!("delete the performance record `{}` and its artifact (a trace, a heap dump)", text("id")),
        "mem_artifact_delete" => format!("delete the kept memory artifact `{}` (a heap dump or a report) from this host", text("id")),
        "perf_retention" => "set how long performance history is kept: data older than the new limits is deleted at once, and \
                             `records_gb: 0` deletes every record"
            .to_owned(),
        "uninstall" => {
            let data = if args.get("keep_data") == Some(&Value::Bool(true)) { "keeping its data" } else { "with its data" };
            format!("uninstall `{}` from {on}, {data}", app())
        }
        "install" if matches!(sometimes, Some(Destructive::ClearsData)) => {
            format!("clear the data of `{}` on {on}: the app stays, signed out and as first installed", text("existing"))
        }
        "install" => format!(
            "install `{}` on {on}; if the app there is newer or signed with another key, uninstall it first, with its data",
            text("path")
        ),
        "tooling_policy" => {
            let mut changes: Vec<String> = ["download", "apply", "delete"]
                .into_iter()
                .filter(|k| args.get(*k).is_some_and(|v| !v.is_null()))
                .map(|k| format!("{k} to `{}`", text(k)))
                .collect();
            if args.get("window").is_some_and(|v| !v.is_null()) {
                changes.push(format!("the maintenance window to `{}`", text("window")));
            }
            if args.get("lock").is_some_and(|v| !v.is_null()) {
                changes.push(format!("the lock file to `{}`", text("lock")));
            }
            if args.get("snapshot_lock").is_some_and(|v| v != &Value::Bool(false) && !v.is_null()) {
                changes.push("a new lock file written from what is installed".to_owned());
            }
            format!(
                "change tooling's approval policy: {}. A class that is `auto` with a lock file naming exact revisions runs updates or \
                 cleanup without asking anyone, an apply may run inside the window, and `ask` lifts a `never`",
                changes.join(", ")
            )
        }
        "tooling_pin" => format!("unpin `{}`: updates and cleanup can then reach it", text("item")),
        "manufacturer_profile" => {
            format!(
                "do to `{}` on {on} what `{}`'s battery manager does, which ends its processes: its unsaved state is lost",
                app(),
                text("oem")
            )
        }
        "fault" if matches!(args.get("kind").and_then(Value::as_str), Some("kill" | "kill_profile")) => {
            format!("kill every process of `{}` on {on}: its unsaved state is lost", app())
        }
        "fault" if matches!(args.get("kind").and_then(Value::as_str), Some("package_disable" | "package_hide" | "hibernate")) => {
            format!("take `{}` out of use on {on} (disabled, hidden or hibernated): it stops running and can't be launched", app())
        }
        "fault" if args.get("kind").and_then(Value::as_str) == Some("readonly_data") => {
            format!("remount `/data` read-only on {on}: apps can no longer write, and may crash")
        }
        "fault" => format!(
            "fill `/data` on {on} until {} MiB stay free: apps can no longer save, and any earlier fill is replaced",
            text("free_mib")
        ),
        "reclaim" => reclaim_what(args, None),
        "tooling_cleanup" if args.get("platform").and_then(Value::as_str) == Some("ios") => {
            let only = match args.get("only").and_then(Value::as_array) {
                Some(o) if !o.is_empty() => format!("the planned items {}", text("only")),
                Some(_) => "none of the plan's items".to_owned(),
                None => "everything in that plan".to_owned(),
            };
            format!(
                "run the iOS cleanup plan with token `{}`: delete {only}: the caches (`Library/Caches` and `tmp` in each app container) of \
                 simulator devices that aren't running, and simulator runtimes no device or installed Xcode needs (`simctl runtime delete`, \
                 gigabytes each). Documents and preferences stay. Nothing runs if the plan changed since it was reviewed",
                text("plan_token")
            )
        }
        "tooling_cleanup" => {
            let devices = sim_api::cleanup_devices(args);
            let which = if args.get("all_devices") == Some(&Value::Bool(true)) {
                "; ALL the devices (AVDs) the plan lists are deleted with everything on them".to_owned()
            } else if devices.is_empty() {
                "; no device is deleted".to_owned()
            } else {
                format!(
                    "; the devices {} are deleted with everything on them",
                    devices.iter().map(|d| format!("`{d}`")).collect::<Vec<_>>().join(", ")
                )
            };
            let only = match args.get("only").and_then(Value::as_array) {
                Some(o) if !o.is_empty() => format!("the planned items {}", text("only")),
                Some(_) => "none of the plan's tool items".to_owned(),
                None => "everything in that plan except devices".to_owned(),
            };
            format!(
                "run the cleanup plan with token `{}`: delete {only} from the SDK (unused system images, old renderer revisions, rollback \
                 copies, partial downloads), or punch holes in idle images when it compacts{which}. Nothing runs if the plan changed since it \
                 was reviewed",
                text("plan_token")
            )
        }
        "tooling_images" => {
            let images =
                if args.get("images").is_some_and(|v| !v.is_null()) { text("images") } else { "the project file's images".to_owned() };
            if args.get("action").and_then(Value::as_str) == Some("remove") {
                format!(
                    "remove the system images {images} from the Android SDK, as the cleanup plan with token `{}` reviewed",
                    text("plan_token")
                )
            } else {
                format!(
                    "download and install the system images {images} into the Android SDK (gigabytes each); installed images are never replaced"
                )
            }
        }
        "tooling_install" => {
            let what = if args.get("items").is_some_and(|v| !v.is_null()) {
                text("items")
            } else if args.get("api").is_some_and(|v| !v.is_null()) {
                format!("the Android {} system image, platform-tools and the renderer (whichever the SDK lacks)", text("api"))
            } else {
                "platform-tools and the renderer (whichever the SDK lacks)".to_owned()
            };
            format!(
                "download and install {what} into the Android SDK (gigabytes for a system image); installed packages are never replaced"
            )
        }
        "host_app_setup" if args.get("platform").and_then(Value::as_str) == Some("ios") => {
            "get what an iOS app needs to run with no simulator: an iOS simulator runtime from Apple if none that fits is installed (several gigabytes)".to_owned()
        }
        "host_app_setup" => "get what an Android app needs to run with no emulator, whichever the SDK lacks: simee's Android runtime and layoutlib (about 110 MB), \
             an Android 36 system image (gigabytes) and the renderer; installed packages are never replaced"
            .to_owned(),
        "tooling_stage" if args.get("source").and_then(Value::as_str) == Some("installed") => {
            let cache = args.get("cache").and_then(Value::as_str).map(sim_core::dirs::address_shown);
            format!(
                "copy the disk images of the installed simulator runtimes {} (4 to 11 GB each) into {}, for a bucket with this Mac's AWS \
                 credentials; nothing is downloaded, and the installed runtimes stay as they are",
                text("items"),
                cache.map_or_else(|| "this Mac's shared runtime cache".to_owned(), |c| format!("the shared cache `{c}`"))
            )
        }
        "tooling_stage" => {
            let items = if args.get("items").is_some_and(|v| !v.is_null()) {
                text("items")
            } else {
                "every installed package with an update".to_owned()
            };
            let store = if args.get("cache_write") == Some(&Value::Bool(true)) {
                let cache = args.get("cache").and_then(Value::as_str).map(sim_core::dirs::address_shown);
                format!(
                    "; what is fetched is also stored in {}, for a bucket with this Mac's AWS credentials",
                    cache.map_or_else(|| "this Mac's shared runtime cache".to_owned(), |c| format!("the shared cache `{c}`"))
                )
            } else {
                String::new()
            };
            format!(
                "download and unpack updates of {items} into the SDK's download area (gigabytes for a system image); nothing installed changes{store}"
            )
        }
        "tooling_apply" => {
            let items = if args.get("items").is_some_and(|v| !v.is_null()) { text("items") } else { "every staged package".to_owned() };
            format!(
                "switch {items} to the staged revision: the installed copy is replaced (the old one is kept as a rollback copy for 7 days); \
                 refused while a running device uses it unless `when` is `idle`, which waits for it"
            )
        }
        "create" => format!(
            "download and install the Android system image `{}` (gigabytes) into the SDK if it is missing, then create `{}`; installed packages are never replaced",
            text("system_image"),
            text("name")
        ),
        "tooling_setup" => sim_api::setup_consent(args),
        "tooling_xcode" => sim_api::xcode_consent(args),
        "tooling_rollback" => format!(
            "restore `{}`'s rollback copy: the installed revision is replaced by the one before it (refused while a running device uses it unless `when` is `idle`)",
            text("item")
        ),
        "prefs_delete" => format!("delete the preference `{}` in `{}` of `{}` on {on}", text("key"), text("store"), app()),
        "prefs_batch" => format!("delete preference keys of `{}` in `{}` on {on}", app(), text("store")),
        "network_inspect" if args.get("on") == Some(&Value::Bool(true)) && args.get("trust").and_then(Value::as_str) == Some("manual") => {
            format!(
                "route {on}'s HTTPS through simee's proxy and leave its simee root CA in Download for you to install from \
                 Settings: simee adds nothing to the device's stores itself, and a CA you install stays trusted after inspection \
                 is turned off until you remove it in Settings; whoever holds that CA's key can read and change the device's TLS \
                 traffic. Requests' headers and bodies (tokens, cookies) are recorded once the device trusts it"
            )
        }
        "network_inspect" if args.get("on") == Some(&Value::Bool(true)) => format!(
            "make {on} trust this host's simee root CA and decrypt its HTTPS: requests' headers and bodies (tokens, cookies) are \
             recorded"
        ),
        "network_inspect" => format!("turn HTTPS inspection off on {on}: its simee CA and proxy setting are removed"),
        "cert_install" => {
            let scope = match args.get("scope").and_then(Value::as_str) {
                Some("user") => "its user CA store (apps that opt in trust it)",
                _ => "its trusted roots (on Android, the system store every app trusts, until reboot)",
            };
            // Name the CA from the PEM, so a person approves a certificate, not "a root CA".
            let ca = match args.get("pem").and_then(Value::as_str).map(sim_core::cert::Cert::parse_text) {
                Some(Ok(c)) => format!("the root CA `{}` (subject `{}`, SHA-256 `{}`)", c.label(), c.subject, c.sha256),
                Some(Err(e)) => format!("a root CA simee can't read ({e})"),
                None => "a root CA".to_owned(),
            };
            format!("add {ca} to {scope} on {on}: whoever holds that CA's key can read and change the device's TLS traffic")
        }
        "cert_remove" => {
            // `certs` prints only the start of a SHA-256, and the call takes that: say which it is.
            let print = text("fingerprint");
            let digits = print.chars().filter(char::is_ascii_hexdigit).count();
            let which = if digits >= 64 { format!("with SHA-256 `{print}`") } else { format!("whose SHA-256 starts `{print}`") };
            format!("remove the CA {which} from {on}: apps stop trusting it, and inspection through it stops working")
        }
        "network_replay" => format!(
            "send request {} captured on {on} again, with its headers and credentials as sent: the server may act on it twice{}",
            args.get("flow").map_or_else(|| "?".to_owned(), Value::to_string),
            if args.get("reveal") == Some(&Value::Bool(true)) {
                "; the answer's body and credentials come back unredacted (reveal: true)"
            } else {
                ""
            }
        ),
        "network_flows" => {
            format!("read the decrypted HTTPS of {on} unredacted: request and response bodies, bearer tokens, cookies and API keys")
        }
        "recording" => {
            let mut also = match args.get("keep").and_then(Value::as_bool) {
                Some(true) => ", and pin it against pruning".to_owned(),
                Some(false) => ", and let it be pruned".to_owned(),
                None => String::new(),
            };
            match args.get("label").and_then(Value::as_str).map(str::trim) {
                Some("") => also.push_str(", and clear its label"),
                Some(label) => also.push_str(&format!(", and set its label to {label:?}")),
                None => {}
            }
            format!(
                "read the manifest of recording `{}` unredacted: its attachments, and its labels, warnings and paths as they were recorded{also}",
                text("id")
            )
        }
        "recording_events" => format!(
            "read the `{}` track of recording `{}` unredacted: text typed on the device, tokens, passwords and credential headers as they were recorded",
            text("track"),
            text("id")
        ),
        "recording_export" => format!(
            "write recording `{}` to `{}` (mode 0600) unredacted: typed text, tokens, credential headers and secret query values as they were recorded",
            text("id"),
            text("path")
        ),
        "recording_files" => format!(
            "let whoever has the answer's `url` read every file of recording `{}` unredacted for up to an hour: text typed on the device, tokens, passwords, credential headers and attachments as they were recorded",
            text("id")
        ),
        "recording_delete" => {
            let held = if args.get("force") == Some(&Value::Bool(true)) { ", even if a program holds it to copy it" } else { "" };
            format!("delete recording `{}` and its files{held}", text("id"))
        }
        "network_har" => {
            let what = match (args.get("bodies") == Some(&Value::Bool(true)), args.get("reveal") == Some(&Value::Bool(true))) {
                (true, true) => "request and response bodies, bearer tokens, cookies and API keys",
                (true, false) => "request and response bodies (which may hold tokens and personal data)",
                _ => "bearer tokens, cookies and API keys",
            };
            format!("write the decrypted HTTPS of {on} to `{}` (mode 0600): {what}", text("path"))
        }
        "console" => {
            let commands = console_commands(args).join("; ").replace(['\r', '\n'], " ");
            match sometimes {
                Some(Destructive::Console(e)) if e.ends_emulator && e.deletes_snapshot => {
                    format!("send `{commands}` to the emulator console of {on}: the emulator stops and a snapshot is deleted")
                }
                Some(Destructive::Console(e)) if e.deletes_snapshot => {
                    format!("send `{commands}` to the emulator console of {on}: a snapshot is deleted")
                }
                _ => format!("send `{commands}` to the emulator console of {on}: the emulator stops"),
            }
        }
        other => format!("run `{other}` on {on}"),
    }
}

/// The longest console command, in bytes, that is certainly one line: the stock console starts a
/// new line after 4095 bytes.
const CONSOLE_LINE_LIMIT: usize = 4095;

/// Why a `console` call is refused outright: a command with a control character, or one that is a
/// whole line or longer. The stock console drops a CR instead of ending a line on it, ends a command
/// at a NUL and starts a line after 4095 bytes, and `emu`'s ends one at an LF, so `ki\rll`,
/// `kill\0x` and 4095 bytes before `kill` each run a `kill` that no reading of the text by the
/// first word, or by a split at line breaks, finds. No model of either parser decides it: a command
/// that could be read two ways isn't run.
fn console_refusal(args: &Value) -> Option<String> {
    let reason = console_commands(args).into_iter().find_map(|command| {
        if command.chars().any(char::is_control) {
            Some("has a control character (a line break, CR, NUL, tab: the console reads those differently from this check)".to_owned())
        } else if command.len() >= CONSOLE_LINE_LIMIT {
            Some(format!("is {} bytes, and the console starts a new line after {} bytes of one", command.len(), CONSOLE_LINE_LIMIT))
        } else {
            None
        }
    })?;
    Some(format!(
        "{REFUSED}a `console` command {reason}, so what it would do can't be told from here. Send one command per entry of `commands`, \
         each a single short line of plain text (nothing was sent)"
    ))
}

/// Why a call to a tool that only sometimes confirms does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destructive {
    /// What the commands of a `console` call do between them.
    Console(sim_core::console::Effects),
    /// A batch of preferences with a delete in it, a `keystore` reset, a `keychain_items` delete or a
    /// `recording_track_import` that replaces a track.
    Deletes,
    /// A `network_flows` that reveals secrets (`reveal: true`), or a `network_har` that writes
    /// them (`bodies` or `reveal`).
    Reveals,
    /// A `tooling_policy` that may loosen the policy, or a `tooling_pin` that unpins: only a person does.
    Loosens,
    /// A `tooling_cleanup` that runs a plan: it deletes.
    Cleans,
    /// A `fault` that kills an app's processes or fills the device's storage.
    Fault,
    /// A `create` with `install: true`: it downloads a system image first. A `tooling_xcode` install that gets its Xcode first.
    Installs,
    /// An `install` that may uninstall the app there, with its data (#4780).
    Replaces,
    /// An `install {existing, reset_data}`: an installed app's data cleared (#5513).
    ClearsData,
}

/// The commands a `console` call sends.
fn console_commands(args: &Value) -> Vec<&str> {
    match (args.get("command").and_then(Value::as_str), args.get("commands").and_then(Value::as_array)) {
        (Some(c), _) => vec![c],
        (None, Some(list)) => list.iter().filter_map(Value::as_str).collect(),
        (None, None) => Vec::new(),
    }
}

/// Whether this call to `tool` destroys something though the tool doesn't always: a `console`
/// that ends the emulator or deletes a snapshot does what `shutdown` and a delete do behind
/// another tool's name, and a `prefs_batch` with a delete op is a `prefs_delete`. The console runs
/// every line of every command, so each is read ([`sim_core::console`], which also holds the names
/// `emu`'s console answers to).
fn destructive_args(tool: &str, args: &Value) -> Option<Destructive> {
    match tool {
        "console" => Some(sim_core::console::effects_of(console_commands(args))).filter(|e| e.any()).map(Destructive::Console),
        "prefs_batch" => {
            let ops = args.get("ops").and_then(Value::as_array)?;
            // An op that isn't an object is the method's to refuse; one that says `delete` at all is asked about.
            ops.iter().any(|op| op.get("delete").is_some_and(|d| d != &json!(false))).then_some(Destructive::Deletes)
        }
        "keystore" => (args.get("action").and_then(Value::as_str) == Some("reset")).then_some(Destructive::Deletes),
        "keychain_items" => (args.get("action").and_then(Value::as_str) == Some("delete")).then_some(Destructive::Deletes),
        "recording_track_import" => (args.get("replace") == Some(&Value::Bool(true))).then_some(Destructive::Deletes),
        "tooling_policy" => sim_api::policy_loosens(args).then_some(Destructive::Loosens),
        "tooling_pin" => sim_api::pin_loosens(args).then_some(Destructive::Loosens),
        "tooling_xcode" => sim_api::xcode_fetches(args).then_some(Destructive::Installs),
        "tooling_images" => sim_api::images_change(args).then_some(Destructive::Cleans),
        "tooling_cleanup" | "reclaim" => {
            (if tool == "reclaim" { sim_api::reclaim_executes(args) } else { sim_api::cleanup_executes(args) })
                .then_some(Destructive::Cleans)
        }
        "fault" => fault_destroys(args).then_some(Destructive::Fault),
        "manufacturer_profile" => (args.get("action").and_then(Value::as_str) == Some("apply")
            && args.get("oem").and_then(Value::as_str).is_some_and(sim_core::manufacturer::ends_app))
        .then_some(Destructive::Fault),
        "create" => (args.get("install") == Some(&Value::Bool(true))).then_some(Destructive::Installs),
        "install" if args.get("allow_destructive_recovery") == Some(&Value::Bool(true)) => Some(Destructive::Replaces),
        "install" => (args.get("existing").is_some_and(|v| !v.is_null()) && args.get("reset_data") == Some(&Value::Bool(true)))
            .then_some(Destructive::ClearsData),
        // Whatever sim-api says reveals secrets (`network_flows {reveal}`, a `network_har` that writes bodies or
        // credential headers, and any method added later): one rule, asked of every tool.
        // (`network_har` is `Danger` for the file it replaces; only a HAR with secrets in it asks first.)
        _ => sim_api::reveals_secrets(tool, args).then_some(Destructive::Reveals),
    }
}

/// Whether a `fault` call kills an app (`kind: kill`) or fills `/data` (`kind: storage_fill`
/// unless `on: false`, which only removes the fill). A `kind` written another way is the method's
/// to refuse, so it runs nothing.
fn fault_destroys(args: &Value) -> bool {
    match args.get("kind").and_then(Value::as_str) {
        Some("kill") => true,
        Some("storage_fill" | "readonly_data" | "package_disable" | "package_hide" | "hibernate") => {
            args.get("on") != Some(&Value::Bool(false))
        }
        // A profile that ends the app's processes, as `kill` does.
        Some("kill_profile") => {
            let ends = |id: &str| sim_core::kill_profile::profile(id).is_ok_and(|p| p.ends_app());
            args.get("profile").and_then(Value::as_str).is_some_and(ends) && args.get("on") != Some(&Value::Bool(false))
        }
        _ => false,
    }
}

fn read_only_refusal(tool: &str) -> String {
    format!(
        "{REFUSED}this server is read-only for this client, and `{tool}` changes a device or the host. The operator allows changes by \
         starting `simee mcp` without `--read-only` (or with `read_only: false` for this client in the policy file)"
    )
}

fn device_refusal(policy: &ClientPolicy, tool: &str, query: &str, device: Option<&Resolved>) -> String {
    let which = device.map_or_else(|| format!("`{query}`"), |d| format!("`{}` ({})", d.name, d.udid));
    let allowed = policy.devices.as_deref().map(|d| d.join(", ")).filter(|d| !d.is_empty()).unwrap_or_else(|| "no device".into());
    format!(
        "{REFUSED}`{tool}` names {which}, which this client may not touch (its policy allows {allowed}). The operator widens it with \
         `--allow-device` or the policy file (docs/mcp-safety.md)"
    )
}

fn unresolved_refusal(tool: &str, why: &str) -> String {
    format!("{REFUSED}`{tool}` can't be checked against this client's device policy: {why}")
}

/// A client without a policy: its calls run as they are, and a lifecycle call, however it ends,
/// forgets what the policy kept of devices.
struct Forgetting {
    client: String,
    inner: Arc<dyn Backend>,
    safety: Arc<Safety>,
}

impl Backend for Forgetting {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        if method == "session_token" {
            return self.inner.call_for(&self.client, method, params);
        }
        if !LIFECYCLE.contains(&method) {
            return self.inner.call(method, params);
        }
        self.safety.forget_resolutions();
        let ran = match method {
            "session_open" => self.inner.call_for(&self.client, method, params),
            _ => self.inner.call(method, params),
        };
        self.safety.forget_resolutions();
        ran
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.inner.permits(method, params)
    }

    fn video(&self, device: &str) -> Result<Box<dyn crate::backend::Video>, String> {
        self.inner.video(device)
    }

    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        self.inner.recording_file(id, path, reveal)
    }
}

/// The backend the policy shows a client: it refuses what the client may not do and leaves out
/// the devices it may not touch.
struct Guard {
    inner: Arc<dyn Backend>,
    safety: Arc<Safety>,
    client: String,
    policy: Arc<ClientPolicy>,
}

impl Guard {
    /// Whether a listed device, whose id is under `id`, is one this client may see.
    fn visible(&self, row: &Value, id: &str) -> bool {
        let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
        self.safety.may_touch(&self.client, &self.policy, &Resolved { udid: text(id), name: text("name"), running: false })
    }
}

impl Guard {
    /// Whether this client may touch the device a camera `source` shows, judged as sim-api's
    /// `simee_api_camera::device::describe` finds it: an AVD only when `query` is exactly an AVD's id
    /// (`Env::has_avd`: its UDID, not its display name; `booted`, another case and an adb serial
    /// are not), otherwise an iOS simulator. sim-api looks a simulator up in the default device
    /// set whatever the call's `set` says, so the policy does too.
    fn permit_source(&self, method: &str, query: &str) -> Result<(), String> {
        let (kind, name) = sim_api::source_kind(query);
        // A saved kind is the one sim-api opens, whatever else answers to the name.
        let exact_avd = |name: &str| {
            !name.eq_ignore_ascii_case("booted")
                && resolve_in(&*self.inner, name, None, Some(&json!("android"))).is_ok_and(|d| d.udid == name)
        };
        let platform = match kind {
            // The link opens an AVD with exactly this id or none: a display name, a serial or another
            // case would be judged as the AVD that answers to it, and then open a later AVD of the name.
            Some(sim_api::DeviceKind::Android) if !exact_avd(name) => {
                return Err(unresolved_refusal(method, &format!("no AVD has the id `{name}`")));
            }
            Some(sim_api::DeviceKind::Android) => "android",
            Some(sim_api::DeviceKind::Ios) => "ios",
            None if exact_avd(name) => {
                // sim-api refuses a link both kinds answer to, and opens the AVD only when no
                // simulator answers: until then both are judged, so allowing the AVD alone never lets
                // the simulator's screen through.
                if resolve_in(&*self.inner, name, None, Some(&json!("ios"))).is_ok() {
                    self.permit(method, name, None, Some(&json!("ios")), false)?;
                }
                "android"
            }
            None => "ios",
        };
        self.permit(method, name, None, Some(&json!(platform)), false)
    }

    /// Whether this client may touch the device `query` names in the call's device set `set`, as
    /// the error that says why not.
    fn permit(&self, method: &str, query: &str, set: Option<&Value>, platform: Option<&Value>, cached: bool) -> Result<(), String> {
        // Allowed by the client's own say-so, which is read live, not cached.
        if cached
            && self.safety.is_created_udid(&self.client, query, set)
            && self.safety.may_touch(&self.client, &self.policy, &Resolved { udid: query.to_owned(), name: String::new(), running: false })
        {
            return Ok(());
        }
        let device = if cached {
            self.safety.resolve_for_policy(&*self.inner, query, set, platform)
        } else {
            resolve_in(&*self.inner, query, set, platform)
        }
        .map_err(|e| unresolved_refusal(method, &e))?;
        if self.safety.may_touch(&self.client, &self.policy, &device) {
            Ok(())
        } else {
            Err(device_refusal(&self.policy, method, query, Some(&device)))
        }
    }
}

impl Guard {
    fn limit(&self) -> Limit<'_> {
        Limit { safety: &self.safety, backend: &*self.inner, client: &self.client, policy: &self.policy }
    }

    /// What the policy says about a call, before it runs: the read-only rule and, for a client
    /// limited to some devices, every device the call names; `cached` lets a device be judged by a
    /// resolution under [`RESOLUTION_TTL`] old.
    fn authorize(&self, method: &str, params: &Value, cached: bool) -> Result<(), String> {
        if self.policy.read_only && !tools::read_only_call(method, params) {
            return Err(read_only_refusal(method));
        }
        // A guarded client names only arguments the tool has: one it doesn't (a `link` on `boot`)
        // is read by nobody, or by a different layer than the policy was checked against.
        if let Some(extra) = tools::unknown_arguments(method, params) {
            return Err(format!(
                "{REFUSED}`{method}` takes no argument `{extra}`; a client under a policy may send only the arguments a tool lists \
                 (docs/mcp-safety.md)"
            ));
        }
        if !self.policy.limited() {
            return Ok(());
        }
        let limit = self.limit();
        let (mut queries, mut sources) = named_devices(method, params);
        if matches!(method, "clone" | "create" | "import" | "rename") {
            // A device made here is the client's to touch only if its name allows or created counts.
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let name = if method == "rename" { name.trim() } else { name };
            if !self.policy.allows_new_name(name) {
                let made = if method == "rename" { "give a device the name" } else { "make" };
                return Err(format!(
                    "{REFUSED}`{method}` would {made} `{name}`, which this client couldn't touch afterwards (its policy allows {}). Pick a name it allows",
                    self.policy.devices.as_deref().map(|d| d.join(", ")).unwrap_or_default()
                ));
            }
        }
        queries.sort();
        queries.dedup();
        sources.sort();
        sources.dedup();
        limit.judge(method, params)?;
        let set = call_set(params);
        for query in queries {
            self.permit(method, &query, set, call_platform(params), cached)?;
        }
        for source in sources {
            self.permit_source(method, &source)?;
        }
        // A link is named by its id, and an unlink by device removes every link of it: each member
        // of each is judged.
        self.safety.permit_links(&*self.inner, &self.client, &self.policy, method, params)?;
        // A capture is named by its id, which says no device: it is the client's own to stop or not.
        if method == "audio_capture_stop" {
            let id = params.get("capture_id").and_then(Value::as_str).unwrap_or("");
            if !self.safety.clients().get(&self.client).is_some_and(|c| c.captures.contains(id)) {
                return Err(format!(
                    "{REFUSED}`{method}` names a capture this client didn't start, and a client with a device list may stop only its own"
                ));
            }
        }
        // A stream is named by its id, and the device it shows isn't in the call.
        if matches!(method, "stream_status" | "stream_stop")
            && let Some(id) = params.get("stream_id").and_then(Value::as_str)
        {
            let streams = self.inner.call("streams", &json!({}))?;
            let owner = streams.as_array().into_iter().flatten().find(|s| s["stream_id"] == id).and_then(|s| s["device"].as_str());
            if let Some(device) = owner {
                self.permit(method, device, set, None, false)?;
            }
        }
        // So is a trace. One that isn't listed has ended: its record is judged as `perf_record`'s is.
        if method == "trace_stop"
            && let Some(id) = params.get("trace_id").and_then(Value::as_str)
        {
            let traces = self.inner.call("traces", &json!({}))?;
            let live = traces["traces"].as_array().into_iter().flatten().find(|t| t["trace_id"] == id);
            match live.and_then(|t| t["device"].as_str()) {
                Some(device) => self.permit(method, device, set, None, false)?,
                None => limit.judge("perf_record", &json!({"id": id})).map_err(|e| e.replace("`perf_record`", "`trace_stop`"))?,
            }
        }
        self.safety.permit_recording(&*self.inner, &self.client, &self.policy, method, params)?;
        Ok(())
    }
}

impl Backend for Guard {
    /// Watching a device is reading its screen: the policy decides as it would for `screenshot`.
    fn video(&self, device: &str) -> Result<Box<dyn crate::backend::Video>, String> {
        self.authorize("screenshot", &json!({"device": device}), true)?;
        self.inner.video(device)
    }

    /// Reading a recording's file is asking what it holds: the policy decides as it would for `recording_files`.
    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        let params = if reveal { json!({"id": id, "reveal": true}) } else { json!({"id": id}) };
        match self.authorize("recording_files", &params, true) {
            // Deleted since the ticket: there is no device to judge it by, and nothing to read.
            Err(why) if why == sim_api::no_recording(id) => return Ok(None),
            judged => judged?,
        }
        self.inner.recording_file(id, path, reveal)
    }

    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.authorize(method, params, true)?;
        let restricted = self.policy.limited();
        let narrowed = if restricted { self.limit().narrowed(method, params)? } else { None };
        let sent = narrowed.as_ref().unwrap_or(params);
        let lifecycle = LIFECYCLE.contains(&method);
        if lifecycle {
            self.safety.forget_resolutions();
        }
        let ran = match method {
            "session_open" | "session_token" => self.inner.call_for(&self.client, method, sent),
            _ => self.inner.call(method, sent),
        };
        if lifecycle {
            self.safety.forget_resolutions();
        }
        let mut result = ran?;
        if restricted {
            self.limit().show(method, params, &mut result)?;
            match method {
                "devices" => {
                    if let Some(rows) = result.as_array_mut() {
                        rows.retain(|r| self.visible(r, "udid"));
                    }
                }
                "devices_partial" => {
                    if let Some(rows) = result.get_mut("devices").and_then(Value::as_array_mut) {
                        rows.retain(|r| self.visible(r, "udid"));
                    }
                }
                "devices_usage" => {
                    if let Some(rows) = result.get_mut("devices").and_then(Value::as_array_mut) {
                        rows.retain(|r| self.visible(r, "id"));
                    }
                }
                "memory_sample" => {
                    if let Some(rows) = result.get_mut("devices").and_then(Value::as_array_mut) {
                        rows.retain(|r| self.visible(r, "udid"));
                    }
                    // The host's note names every asked-for device that isn't running: it would tell
                    // a client whether a device it may not touch runs. Say it again for its own only.
                    if let Some(out) = result.as_object_mut() {
                        out.remove("note");
                    }
                    let shown: Vec<String> = result["devices"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r["udid"].as_str().map(str::to_uppercase))
                        .collect();
                    let missing: Vec<String> = params["devices"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_uppercase)
                        .filter(|u| !shown.contains(u) && self.visible(&json!({"udid": u}), "udid"))
                        .collect();
                    if !missing.is_empty() {
                        result["note"] = json!(format!("not running, or no such simulator: {}", missing.join(", ")));
                    }
                }
                "recordings" => {
                    if let Some(rows) = result.get_mut("recordings").and_then(Value::as_array_mut) {
                        rows.retain(|r| self.visible(r, "device"));
                    }
                }
                // The farm's devices as `devices_usage`'s, and a queued boot only when the client
                // may see every device it boots (`running` still counts them all: the ceiling does).
                "farm_status" => {
                    if let Some(rows) = result.get_mut("devices").and_then(Value::as_array_mut) {
                        rows.retain(|r| self.visible(r, "id"));
                    }
                    if let Some(rows) = result.get_mut("queue").and_then(Value::as_array_mut) {
                        rows.retain(|q| q["devices"].as_array().into_iter().flatten().all(|d| self.visible(&json!({"id": d}), "id")));
                    }
                }
                // A link shows both its members: one the client may not see hides it.
                "links" => {
                    if let Some(rows) = result.as_array_mut() {
                        rows.retain(|r| r["members"].as_array().into_iter().flatten().all(|m| self.visible(m, "device")));
                    }
                }
                _ => {}
            }
        }
        Ok(result)
    }

    /// Judges a call again for a stored authority (a cursor's next page): from the host's answer
    /// now, never from a resolution kept for the calls themselves.
    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.authorize(method, params, false)
    }
}

/// `message` without the error code it starts with.
fn after_code(message: &str) -> &str {
    sim_core::error_detail::prefix(message).map_or(message, |(_, text)| text)
}

/// How a call that ran is filed in the audit log.
pub fn outcome(ran: &Result<Value, String>) -> (&'static str, Option<String>, Option<String>) {
    match ran {
        Ok(value) => (audit::status::OK, None, value["admission"]["verdict"].as_str().map(str::to_owned)),
        Err(message) if message.starts_with(REFUSED) || after_code(message).starts_with("admission ") => {
            (audit::status::REFUSED, Some(message.clone()), None)
        }
        Err(message) => (audit::status::ERROR, Some(message.clone()), None),
    }
}

#[cfg(test)]
mod tests;
