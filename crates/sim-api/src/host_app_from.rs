//! `host_app {from_device}` (#6467): the app is taken from a running emulator or simulator. It is checked against this
//! host before anything is copied, copied into a cache under the app's identity, and then run as a file is. Nothing is
//! installed or changed on the device. `dry_run` stops after the checks. The pure half is `sim_core::host_app_from`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_core::apple_runtime::Runtime;
use sim_core::host_app_from::{self as pure, AndroidApp, Kept};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{opt_bool, str_param};

/// What the cache may take before the longest unused copies go.
const CACHE_LIMIT: u64 = 4 << 30;

/// What this host and its runs are, so that tests stand in for them.
pub(crate) struct Hosts<'a> {
    /// The CPU ABI and the API level host ART runs here, or why it runs none.
    android: &'a dyn Fn() -> Result<(&'static str, u32), String>,
    /// Why iOS apps don't run here, if they don't.
    ios: &'a dyn Fn() -> Result<(), String>,
    runtimes: &'a dyn Fn() -> Result<Vec<Runtime>, String>,
    cache: Cache,
    /// `host_app` of a file.
    launch: &'a dyn Fn(&Value) -> Result<Value, String>,
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let hosts = Hosts {
        android: &|| {
            let build = crate::host_test::Host::real().support()?;
            Ok((emu_hostart::app::ABI, build.profile.api))
        },
        ios: &|| sim_hostapp::support().map_err(|e| e.to_string()),
        runtimes: &|| sim_hostapp::runtime::installed().map_err(|e| e.to_string()),
        cache: Cache { root: sim_core::dirs::cache_subdir("host-app-from"), limit: CACHE_LIMIT },
        launch: &crate::host_app::call,
    };
    run_with(s, &hosts, p)
}

/// What the call asked for.
struct Request {
    from: String,
    bundle_id: Option<String>,
    dry_run: bool,
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let from = str_param(p, "from_device").filter(|d| !d.is_empty()).ok_or("`from_device` names a running emulator or simulator")?;
        if !p["apk"].is_null() || !p["app"].is_null() {
            return Err("give one of `from_device`, `apk` and `app`: `from_device` takes the app from the device".into());
        }
        Ok(Request {
            from: from.to_owned(),
            bundle_id: str_param(p, "bundle_id").filter(|b| !b.is_empty()).map(str::to_owned),
            dry_run: opt_bool(p, "dry_run")?.unwrap_or(false),
        })
    }
}

/// What was read of the app, and why it can't run here if it can't.
struct Look {
    version: Option<String>,
    refusal: Option<String>,
}

/// A device an app is taken from.
trait Source {
    /// The app in front; none when nothing is.
    fn front(&mut self) -> Result<Option<String>, String>;
    /// Why none can be taken when [`Source::front`] has none.
    fn nothing_in_front(&mut self) -> Result<String, String>;
    /// Reads the app. An error is a read that failed, not a refusal.
    fn look(&mut self, id: &str) -> Result<Look, String>;
    /// The kept copy of the app [`Source::look`] read, made if there is none; and whether it was made now.
    fn fetch(&mut self, id: &str, cache: &Cache) -> Result<(PathBuf, bool), String>;
    /// What `host_app` of the copy takes beside the call's own parameters.
    fn run_params(&self, p: &mut Value, copy: &Path);
}

fn run_with(s: &mut Session, hosts: &Hosts<'_>, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    let mut ask = json!({"device": req.from});
    for key in ["set", "platform"] {
        if !p[key].is_null() {
            ask[key] = p[key].clone();
        }
    }
    let (platform, device) = crate::methods::resolve(s, &ask)?;
    // The call's other parameters are checked before the device is read, as for a file.
    let mut of_file = p.clone();
    if let Some(map) = of_file.as_object_mut() {
        for key in ["from_device", "bundle_id", "dry_run", "set", "platform"] {
            map.remove(key);
        }
    }
    let mut check = of_file.clone();
    match platform {
        Platform::Android => {
            check["apk"] = json!("/app.apk");
            crate::host_app::check_params(&check)?;
            let android = s.android.backend();
            let adb = android.device(&device)?.adb(android)?;
            let mut source = AndroidSource { adb, device: &device, host: (hosts.android)(), read: None };
            take(&mut source, hosts, &req, &device, of_file)
        }
        Platform::Ios => {
            check["app"] = json!("/x.app");
            crate::host_app_ios::check_params(&check)?;
            ask["device"] = json!(device);
            if let Some(map) = ask.as_object_mut() {
                map.remove("platform");
            }
            let info = crate::ios::call(&mut s.ios, "info", &ask)?;
            let path = |name: &str| info[name].as_str().map(PathBuf::from);
            let mut source = IosSource {
                device: &device,
                data: path("data_path").ok_or("the simulator service didn't say where this device's data is")?,
                runtime_root: path("runtime_root"),
                runtime_id: info["device"]["runtime_id"].as_str().unwrap_or_default().to_owned(),
                front: Box::new(|| {
                    let front = crate::methods::call(s, "foreground", &ask)?;
                    Ok(front["bundle_id"].as_str().map(str::to_owned))
                }),
                hosts,
                wanted: str_param(p, "runtime").map(str::to_owned),
                force: opt_bool(p, "force")?.unwrap_or(false),
                read: None,
            };
            take(&mut source, hosts, &req, &device, of_file)
        }
    }
}

fn take(source: &mut dyn Source, hosts: &Hosts<'_>, req: &Request, device: &str, mut of_file: Value) -> Result<Value, String> {
    let id = match &req.bundle_id {
        Some(id) => Some(id.clone()),
        None => source.front()?,
    };
    let mut from = json!({"device": device});
    let (id, refusal) = match id {
        None => (None, Some(source.nothing_in_front()?)),
        Some(id) => {
            from["bundle_id"] = json!(id);
            let look = source.look(&id)?;
            if let Some(version) = look.version {
                from["version"] = json!(version);
            }
            (Some(id), look.refusal)
        }
    };
    if req.dry_run {
        let mut answer = json!({"supported": refusal.is_none(), "from": from});
        if let Some(why) = refusal {
            answer["reason"] = json!(why);
        }
        return Ok(answer);
    }
    let (id, None) = (id, &refusal) else { return Err(refusal.unwrap_or_default()) };
    let id = id.ok_or("no app to take")?;
    let (copy, copied) = source.fetch(&id, &hosts.cache)?;
    source.run_params(&mut of_file, &copy);
    let mut answer = (hosts.launch)(&of_file)?;
    from["copied"] = json!(copied);
    from["path"] = json!(copy);
    answer["from"] = from;
    Ok(answer)
}

fn canceled() -> Result<(), String> {
    if crate::progress::call_canceled() {
        return Err("canceled: host_app was canceled while it copied the app".into());
    }
    Ok(())
}

struct AndroidSource<'a> {
    adb: Adb,
    device: &'a str,
    host: Result<(&'static str, u32), String>,
    read: Option<AndroidApp>,
}

impl AndroidSource<'_> {
    /// The apps the user installed, for a refusal to name.
    fn users(&self) -> Result<Vec<String>, String> {
        self.adb.apps(false)
    }

    fn refusal(&self, id: &str, app: &AndroidApp) -> Result<Option<String>, String> {
        if app.home.as_deref() == Some(id) {
            return Ok(Some(pure::launcher(id, &self.users()?)));
        }
        if app.apks.is_empty() {
            return Ok(Some(format!("{id} isn't installed on {} (`apps` lists what is)", self.device)));
        }
        if app.system {
            return Ok(Some(pure::system(id, &self.users()?)));
        }
        let (abi, api) = match &self.host {
            Ok(host) => *host,
            Err(why) => return Ok(Some(why.clone())),
        };
        if let Some(why) = pure::sdk_refusal(id, app.min_sdk, api) {
            return Ok(Some(why));
        }
        // What the device runs its libraries as; only when that isn't this host's are its APKs asked what else they have.
        match app.abi.as_deref() {
            Some(ran) if ran != abi => {
                let mut abis = pure::lib_abis(&self.adb.apk_libraries(&app.apks)?);
                if abis.is_empty() {
                    abis.insert(ran.to_owned());
                }
                Ok(pure::cpu_refusal(id, &abis, abi))
            }
            _ => Ok(None),
        }
    }
}

impl Source for AndroidSource<'_> {
    fn front(&mut self) -> Result<Option<String>, String> {
        Ok(self.adb.foreground()?.bundle_id)
    }

    fn nothing_in_front(&mut self) -> Result<String, String> {
        Ok(pure::nothing_in_front(&self.users()?))
    }

    fn look(&mut self, id: &str) -> Result<Look, String> {
        let app = self.adb.app_look(id)?;
        let look = Look { version: app.version.clone(), refusal: self.refusal(id, &app)? };
        self.read = Some(app);
        Ok(look)
    }

    fn fetch(&mut self, id: &str, cache: &Cache) -> Result<(PathBuf, bool), String> {
        let app = self.read.as_ref().ok_or("the app wasn't read")?;
        let files = self.adb.apk_hashes(&app.apks)?;
        let key = pure::key("android", id, app.version.as_deref(), &files);
        let total: u64 = files.iter().map(|f| f.bytes).sum();
        let whole = |dir: &Path| files.iter().all(|f| std::fs::metadata(dir.join(&f.name)).is_ok_and(|m| m.len() == f.bytes));
        let (dir, made) = cache.entry(&key, &whole, &|to| {
            let mut done = 0;
            for (path, file) in app.apks.iter().zip(&files) {
                canceled()?;
                // The names are the device's: one with a separator or a leading dot goes nowhere.
                if !file.name.ends_with(".apk") || file.name.starts_with('.') || file.name.contains(['/', '\\']) {
                    return Err(format!("{id} has an APK named `{}`", file.name));
                }
                let local = to.join(&file.name);
                let failed = |e: std::io::Error| format!("{}: {e}", local.display());
                let mut out = std::fs::File::create(&local).map_err(failed)?;
                self.adb.read_apk(path, file.bytes, &mut out, &mut |piece| {
                    done += piece;
                    crate::progress::call_step("copy", done, total, format!("copying {id} from {}", self.device));
                    canceled()
                })?;
                drop(out);
                if pure::sha256(std::fs::File::open(&local).map_err(failed)?).map_err(failed)? != file.sha256 {
                    return Err(format!("{id}: the copy of {} isn't the device's: did the app change? Try again", file.name));
                }
            }
            Ok(())
        })?;
        let one = (files.len() == 1).then(|| dir.join(&files[0].name));
        Ok((one.unwrap_or(dir), made))
    }

    fn run_params(&self, p: &mut Value, copy: &Path) {
        p["apk"] = json!(copy);
    }
}

/// What was read of an installed iOS app.
struct IosApp {
    bundle: PathBuf,
    version: Option<String>,
    runtime: Option<String>,
}

struct IosSource<'a> {
    device: &'a str,
    /// The device's data directory on this disk.
    data: PathBuf,
    runtime_root: Option<PathBuf>,
    runtime_id: String,
    front: Box<dyn FnMut() -> Result<Option<String>, String> + 'a>,
    hosts: &'a Hosts<'a>,
    wanted: Option<String>,
    force: bool,
    read: Option<IosApp>,
}

impl IosSource<'_> {
    fn users(&self) -> Vec<String> {
        crate::device_reset::ios_user_apps(&self.data).into_iter().collect()
    }

    /// The runtime the run takes: the one asked for, else the simulator's own version.
    fn runtime(&self, installed: &[Runtime]) -> Result<Runtime, String> {
        let of_device = installed.iter().rfind(|r| r.runtime_id == self.runtime_id).map(|r| r.version.clone());
        let wanted = self.wanted.clone().or(of_device);
        let Some(wanted) = wanted else {
            return Err(format!(
                "the runtime of {} ({}) isn't among the installed ones: name one with `runtime`",
                self.device, self.runtime_id
            ));
        };
        sim_core::host_app_ios::choose(installed, Some(&wanted), self.force).cloned()
    }
}

impl Source for IosSource<'_> {
    fn front(&mut self) -> Result<Option<String>, String> {
        (self.front)()
    }

    fn nothing_in_front(&mut self) -> Result<String, String> {
        Ok(pure::nothing_in_front(&self.users()))
    }

    fn look(&mut self, id: &str) -> Result<Look, String> {
        let refused = |why: String| Ok(Look { version: None, refusal: Some(why) });
        if sim_core::foreground::is_shell(id) {
            return refused(pure::launcher(id, &self.users()));
        }
        let Ok(bundle) = crate::app_info::ios_native_find(&self.data, &json!({"bundle_id": id})) else {
            let system = self.runtime_root.as_deref().and_then(|root| crate::app_info::ios_system_find(root, id));
            return refused(match system {
                Some(_) => pure::system(id, &self.users()),
                None => format!("{id} isn't installed on {} (`apps` lists what is)", self.device),
            });
        };
        let info = std::fs::read(bundle.join("Info.plist")).map_err(|e| format!("{}/Info.plist: {e}", bundle.display()))?;
        let info = crate::app_info::info_plist(&info).map_err(|e| format!("{}/Info.plist: {e}", bundle.display()))?;
        let version = info["CFBundleShortVersionString"].as_str().or_else(|| info["CFBundleVersion"].as_str()).map(str::to_owned);
        let mut runtime = None;
        let mut refusal = (self.hosts.ios)().err();
        if refusal.is_none() {
            match self.runtime(&(self.hosts.runtimes)()?) {
                Ok(chosen) => {
                    refusal = sim_hostapp::run::check_app(&bundle, &chosen.version).err().map(|e| e.to_string());
                    runtime = Some(chosen.build);
                }
                Err(why) => refusal = Some(why),
            }
        }
        self.read = Some(IosApp { bundle, version: version.clone(), runtime });
        Ok(Look { version, refusal })
    }

    fn fetch(&mut self, id: &str, cache: &Cache) -> Result<(PathBuf, bool), String> {
        let app = self.read.as_ref().ok_or("the app wasn't read")?;
        let (_, digest) = crate::install_check::ios_build(&app.bundle)?;
        let name = app.bundle.file_name().ok_or("the app's bundle has no name")?.to_owned();
        let total = size(&app.bundle);
        let files = [pure::File { name: name.to_string_lossy().into_owned(), bytes: total, sha256: digest.clone() }];
        let key = pure::key("ios", id, app.version.as_deref(), &files);
        let whole = |dir: &Path| size(&dir.join(&name)) == total;
        let (dir, made) = cache.entry(&key, &whole, &|to| {
            let copy = to.join(&name);
            let mut done = 0;
            clone_tree(&app.bundle, &copy, "", &mut |bytes| {
                done += bytes;
                crate::progress::call_step("copy", done, total, format!("copying {id} from {}", self.device));
                canceled()
            })?;
            if crate::install_check::ios_build(&copy)?.1 != digest {
                return Err(format!("{id} changed while it was copied: try again"));
            }
            Ok(())
        })?;
        Ok((dir.join(name), made))
    }

    fn run_params(&self, p: &mut Value, copy: &Path) {
        p["app"] = json!(copy);
        // The runtime the app was checked against.
        if let Some(runtime) = self.read.as_ref().and_then(|a| a.runtime.as_deref()) {
            p["runtime"] = json!(runtime);
        }
    }
}

/// The bytes of the files under `path`; links aren't followed.
fn size(path: &Path) -> u64 {
    let Ok(of) = std::fs::symlink_metadata(path) else { return 0 };
    if of.is_dir() {
        std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| size(&e.path())).sum()
    } else if of.is_file() {
        of.len()
    } else {
        0
    }
}

/// `from` as `to`, its files cloned where the file system can. A link is kept only if it stays inside the bundle.
fn clone_tree(from: &Path, to: &Path, at: &str, took: &mut dyn FnMut(u64) -> Result<(), String>) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", from.display());
    std::fs::create_dir(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let (source, copy) = (entry.path(), to.join(entry.file_name()));
        let name = format!("{at}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().map_err(failed)?;
        if kind.is_dir() {
            clone_tree(&source, &copy, &format!("{name}/"), took)?;
        } else if kind.is_symlink() {
            let target = std::fs::read_link(&source).map_err(failed)?;
            if !sim_bundle::app::link_stays_inside(&name, &target.to_string_lossy()) {
                return Err(format!("{}: a link that leaves the app's bundle", source.display()));
            }
            link(&target, &copy)?;
        } else {
            emu_avd::clone::clone_file(&source, &copy).map_err(|e| e.to_string())?;
            took(size(&copy))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, at).map_err(|e| format!("{}: {e}", at.display()))
}

/// No simulator's files are on such a host.
#[cfg(not(unix))]
fn link(_: &Path, at: &Path) -> Result<(), String> {
    Err(format!("{}: links aren't made on this host", at.display()))
}

/// The copies taken from devices: `<root>/<key>/app` is a whole copy, and `<root>/<key>/used` says when it was last taken.
pub(crate) struct Cache {
    root: PathBuf,
    limit: u64,
}

impl Cache {
    /// The directory of `key`'s copy, made by `fill` when there is none that is `whole`; and whether it was made now.
    fn entry(
        &self,
        key: &str,
        whole: &dyn Fn(&Path) -> bool,
        fill: &dyn Fn(&Path) -> Result<(), String>,
    ) -> Result<(PathBuf, bool), String> {
        let entry = self.root.join(key);
        let app = entry.join("app");
        let failed = |e: std::io::Error| format!("{}: {e}", entry.display());
        let mut made = false;
        if !(app.is_dir() && whole(&app)) {
            std::fs::create_dir_all(&self.root).map_err(failed)?;
            // Filled under another name: an entry is there only once it is whole.
            let part = Part(self.root.join(format!(".part-{key}-{}-{:?}", std::process::id(), std::thread::current().id())));
            let _ = std::fs::remove_dir_all(&part.0);
            std::fs::create_dir_all(part.0.join("app")).map_err(failed)?;
            fill(&part.0.join("app"))?;
            let _ = std::fs::remove_dir_all(&entry);
            // Another call may have put the same copy there since.
            if let Err(e) = std::fs::rename(&part.0, &entry)
                && !(app.is_dir() && whole(&app))
            {
                return Err(failed(e));
            }
            made = true;
        }
        std::fs::write(entry.join("used"), []).map_err(failed)?;
        self.forget(key);
        Ok((app, made))
    }

    /// Deletes the longest unused copies past the limit, and what a stopped copy left.
    fn forget(&self, keep: &str) {
        let seconds = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
        let now = seconds(SystemTime::now());
        let mut kept = Vec::new();
        for entry in std::fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            let used = std::fs::metadata(path.join("used")).or_else(|_| entry.metadata()).and_then(|m| m.modified());
            let used = used.map_or(now, seconds);
            if !name.starts_with(".part-") {
                kept.push(Kept { key: name, bytes: size(&path), used });
            } else if now.saturating_sub(used) > 24 * 3600 {
                let _ = std::fs::remove_dir_all(path);
            }
        }
        for key in pure::evict(&kept, keep, self.limit, now) {
            let _ = std::fs::remove_dir_all(self.root.join(key));
        }
    }
}

/// A copy being filled, removed unless it was renamed into place.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(all(test, unix))]
#[path = "host_app_from_tests.rs"]
mod tests;
