//! `host_app`'s program (#4487): an APK's activity on host ART, for the steps of one call.
//!
//! Two parts. The Kotlin one is a checked-in dex like the runner's ([`DEX`], built from `app/src` by `app/build.sh`;
//! a test fails while they disagree). The native one, `app/native/hostapp.c`, is built on this host the first time it
//! is needed and kept by the hash of its source, as `sim-netshape` does with its shaper: one small C file, with the
//! host's own C compiler. So is that shaper, for a run whose network is shaped (#6177). Beside them goes `emu-elfload`'s library, which loads the app's own ([`LOADER`]). [`run`] starts both through [`crate::launch`], over the runner, which sets the framework up
//! as it does for tests and then calls the program in place of them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};
use sim_core::host_app::{Shape, Step};
use sim_core::host_art::Framework;
use sim_core::host_test::Ending;
use sim_core::spans;

use crate::launch::{self, Confined, Leftovers};
use crate::runtime::Runtime;
use crate::sandbox::Sandbox;
use crate::{Error, Result, lock, mapped, stubs};

/// The program.
pub const DEX: &[u8] = include_bytes!("../app/HostApp.dex");
/// The native half's source.
pub const NATIVE: &str = include_str!("../app/native/hostapp.c");
/// The network shaper in the program's process, when a run shapes its network.
const SHAPER: [&str; 2] = [sim_netshape::SOURCE, sim_netshape::HOST_SOURCE];
/// What loads an APK's own libraries in the program's process, on a host that can: an Apple silicon Mac (arm64) or an x86-64 Linux one.
pub const LOADER: Option<&[u8]> = emu_elfload::LIBRARY;
/// Its file beside the native half, where the program looks.
const LOADER_FILE: &str = if cfg!(target_os = "macos") { "libsimee_loader.dylib" } else { "libsimee_loader.so" };
/// The folder of an APK's libraries that this host runs, by Android's name for its ABI.
pub const ABI: &str = if cfg!(target_os = "macos") { "arm64-v8a" } else { "x86_64" };
/// Its main class.
const MAIN: &str = "simee.host.HostApp";

const EXTENSION: &str = if cfg!(target_os = "macos") { "dylib" } else { "so" };
/// Small libraries of their own that framework classes load by name. Their natives are answered like the others, so
/// what is loaded only has to be a library: they are copies of the native half.
const LOADED_BY_NAME: [&str; 4] = ["stats_jni", "framework-connectivity-jni", "framework-connectivity-tiramisu-jni", "media_jni"];

/// How long the compiler gets: it takes about a second.
const COMPILE: Duration = Duration::from_secs(120);

/// The native half, built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    /// Holds [`Native::library`] and the ones loaded by name.
    pub dir: PathBuf,
    pub library: PathBuf,
    /// Inserted before the program's libraries for a run whose network is shaped.
    pub shaper: PathBuf,
}

/// The host's C compiler.
pub fn find_compiler() -> Result<PathBuf> {
    ["cc", "clang", "gcc"].iter().find_map(|c| sim_core::exe::find(c)).ok_or_else(|| {
        let get = if cfg!(target_os = "macos") { "xcode-select --install" } else { "install gcc or clang with the libc headers" };
        Error::Setup(format!("host_app builds a small C library on this host the first time and found no C compiler: {get}"))
    })
}

/// The native half for this host under `cache`, built with `compiler` unless it is there.
pub fn native(cache: &Path, compiler: &dyn Fn() -> Result<PathBuf>, canceled: &(dyn Fn() -> bool + Sync)) -> Result<Native> {
    let sources = Sha256::new()
        .chain_update(NATIVE)
        .chain_update(SHAPER[0])
        .chain_update(SHAPER[1])
        .chain_update(LOADER.unwrap_or_default())
        .finalize();
    let sha: String = sources.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let dir = cache.join(format!("native-{sha}"));
    let file = |dir: &Path, name: &str| dir.join(format!("lib{name}.{EXTENSION}"));
    let made = Native { library: file(&dir, "hostapp"), shaper: file(&dir, "netshape"), dir };
    if made.library.is_file() {
        return Ok(made);
    }
    let _lock = lock::take(&cache.join(".native.lock"), COMPILE, &|| {}, canceled)?;
    if made.library.is_file() {
        return Ok(made);
    }
    let tmp = cache.join(".native");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let source = tmp.join("hostapp.c");
    std::fs::write(&source, NATIVE).map_err(Error::io(&source))?;
    let library = file(&tmp, "hostapp");
    let compiler = compiler()?;
    compile(&compiler, &source, &library, &[], canceled)?;
    let [shaper, host] = ["netshape.c", "netshape_host.c"].map(|name| tmp.join(name));
    std::fs::write(&shaper, SHAPER[0]).map_err(Error::io(&shaper))?;
    std::fs::write(&host, SHAPER[1]).map_err(Error::io(&host))?;
    compile(&compiler, &host, &file(&tmp, "netshape"), &["-pthread", "-ldl"], canceled)?;
    for name in LOADED_BY_NAME {
        let copy = file(&tmp, name);
        std::fs::copy(&library, &copy).map_err(Error::io(&copy))?;
    }
    if let Some(loader) = LOADER {
        let path = tmp.join(LOADER_FILE);
        std::fs::write(&path, loader).map_err(Error::io(&path))?;
    }
    let _ = std::fs::remove_dir_all(&made.dir);
    std::fs::rename(&tmp, &made.dir).map_err(Error::io(&made.dir))?;
    Ok(made)
}

fn compile(compiler: &Path, source: &Path, library: &Path, links: &[&str], canceled: &(dyn Fn() -> bool + Sync)) -> Result<()> {
    let mut command = Command::new(compiler);
    command.args(["-shared", "-fPIC", "-O1", "-fvisibility=hidden", "-o"]).arg(library).arg(source).args(links);
    let seen = launch::supervise(&mut command, Leftovers::Kill, COMPILE, 16 << 10, &|_| {}, canceled)?;
    if seen.ending != Ending::Completed || !library.is_file() {
        let said = String::from_utf8_lossy(&seen.output);
        return Err(Error::Setup(format!("{} couldn't build host_app's C library: {}", compiler.display(), said.trim())));
    }
    Ok(())
}

/// Who decodes, and what.
#[derive(Clone, Copy, Debug)]
pub struct Codecs<'a> {
    /// A program that with `args` answers `sim_camera::codec`'s requests from its input to its output.
    pub program: &'a Path,
    pub args: &'a [&'a str],
    /// The formats it decodes, as Android names them.
    pub formats: &'a [&'a str],
}

/// What a run and [`stubs()`] have in common.
#[derive(Clone, Copy)]
pub struct Host<'a> {
    pub runtime: &'a Runtime,
    pub framework: &'a Framework,
    /// The image's `framework-res.apk`, with what [`crate::framework::beside`] names next to it ([`crate::framework::resources`]).
    pub resources: &'a Path,
    pub native: &'a Native,
    /// The folder with ANGLE's libraries and a renderer in software ([`OPENGL`]), for the app's own OpenGL.
    pub opengl: Option<&'a Path>,
    /// What decodes video for the app; without it, its list of codecs is empty.
    pub codecs: Option<Codecs<'a>>,
    /// The boot image a run starts from ([`crate::image`]); without one it starts from the jars.
    pub image: Option<&'a Path>,
    /// What confines the app's code to the run's folder; without one it runs as this user.
    pub sandbox: Option<&'a Sandbox>,
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// The library that answers the natives this framework lacks here, beside the native half, with the list it was made
/// of as its `.txt`. The first call for a framework asks a run with no app in it, in `work`, and builds it.
pub fn stubs(host: &Host<'_>, work: &Path, compiler: &dyn Fn() -> Result<PathBuf>) -> Result<PathBuf> {
    let key: String = framework_key(host)?.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let library = host.native.dir.join(format!("missing-{key}.{EXTENSION}"));
    if library.is_file() {
        return Ok(library);
    }
    let _lock = lock::take(&host.native.dir.join(".missing.lock"), LIST + COMPILE, &|| {}, host.canceled)?;
    if library.is_file() {
        return Ok(library);
    }
    std::fs::create_dir_all(work).map_err(Error::io(work))?;
    let list = work.join("missing.txt");
    let text = |p: &Path| p.display().to_string();
    let args = [text(&host.native.library), text(host.resources), "--missing-natives".into(), text(&list)];
    let out = start(host, work, &args, &Extra::default(), &Limits { timeout: LIST, output: 16 << 10, on_start: &|_| {} })?;
    let failed = |why: &str| {
        let said = String::from_utf8_lossy(&out.output);
        Error::Setup(format!("host_app couldn't list the framework's missing natives: {why}: {}{}", out.results.trim(), said.trim()))
    };
    if out.canceled || out.ending != Ending::Completed {
        return Err(failed(&format!("{:?}", out.ending)));
    }
    let found = std::fs::read_to_string(&list).map_err(|e| failed(&e.to_string()))?;
    let source = work.join("missing.c");
    std::fs::write(&source, stubs::source(&stubs::parse(&found).map_err(|e| failed(&e))?)).map_err(Error::io(&source))?;
    // The list first, and each under its name only when it is whole: with the library there, both are.
    let part = |extension: &str| host.native.dir.join(format!(".missing.{extension}"));
    compile(&compiler()?, &source, &part(EXTENSION), &[], host.canceled)?;
    std::fs::write(part("txt"), found).map_err(Error::io(&list))?;
    for extension in ["txt", EXTENSION] {
        std::fs::rename(part(extension), library.with_extension(extension)).map_err(Error::io(&library))?;
    }
    Ok(library)
}

/// How long the list gets: it takes about 2 s.
const LIST: Duration = Duration::from_secs(120);

/// What names a boot image: the runtime and the framework's files, and the programs it was recorded with.
#[cfg(unix)]
pub(crate) fn image_key(host: &Host<'_>) -> Result<String> {
    // The fonts are beside the framework's native library, by whose path the table with theirs is known too.
    let key = Sha256::new().chain_update(framework_key(host)?).chain_update(crate::runner::DEX).finalize();
    Ok(key.iter().take(16).map(|b| format!("{b:02x}")).collect())
}

/// What a list of missing natives depends on, besides the native half it is kept beside: the program, the runtime and
/// the framework's files.
fn framework_key(host: &Host<'_>) -> Result<Vec<u8>> {
    let mut key = Sha256::new().chain_update(DEX).chain_update(host.runtime.root().as_os_str().as_encoded_bytes());
    for path in host.framework.boot_jars.iter().map(|(_, jar)| jar).chain([&host.framework.native_lib]) {
        let meta = std::fs::metadata(path).map_err(Error::io(path))?;
        let at = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        key.update(path.as_os_str().as_encoded_bytes());
        key.update([0]);
        key.update(meta.len().to_le_bytes());
        key.update(at.as_nanos().to_le_bytes());
    }
    Ok(key.finalize().to_vec())
}

/// `apk`, or a copy of it that ART maps its code from: from one whose dex files are compressed, as release builds'
/// are, ART unpacks all of them into its memory at each start. A copy is kept by the hash of its APK, the last few. Of a
/// bundle, a directory with the APKs in it that this host wants.
pub fn mappable(apk: &Path, cache: &Path, canceled: &(dyn Fn() -> bool + Sync)) -> Result<PathBuf> {
    mapped::app(apk, &cache.join("apks"), canceled)
}

/// The native libraries an app ([`mappable`]'s file or directory) carries that won't load here, by file name: all of them where there is no [`LOADER`],
/// and those it has no build of for this host's ABI (arm64-v8a on a Mac, x86_64 on Linux) where there is.
pub fn not_loaded(app: &Path) -> Result<Vec<String>> {
    not_loaded_with(LOADER.is_some(), app)
}

fn not_loaded_with(loader: bool, app: &Path) -> Result<Vec<String>> {
    let named = |n: &str| {
        let mut parts = n.split('/');
        let (lib, abi, file, end) = (parts.next(), parts.next()?, parts.next()?, parts.next());
        (lib == Some("lib") && end.is_none() && file.ends_with(".so")).then(|| (file.to_owned(), abi == ABI))
    };
    let mut all: Vec<(String, bool)> = Vec::new();
    for apk in mapped::apks(app)? {
        all.extend(mapped::open(&apk)?.file_names().filter_map(|n| named(&n.ok()?)));
    }
    let loads = |file: &str| loader && all.iter().any(|(f, ours)| *ours && f == file);
    let mut found: Vec<String> = all.iter().filter(|(f, _)| !loads(f)).map(|(f, _)| f.clone()).collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// One run.
pub struct Request<'a> {
    pub host: Host<'a>,
    /// What answers the framework's missing natives ([`stubs()`]).
    pub stubs: &'a Path,
    /// A scratch directory: the app's files and the screenshots land here too ([`screenshot`]).
    pub work: &'a Path,
    pub apk: &'a Path,
    /// The activity's class, or the launcher's.
    pub activity: Option<&'a str>,
    pub steps: &'a [Step],
    /// Permissions the app starts with. One its manifest doesn't ask for ends the run.
    pub grant: &'a [String],
    /// Whether the app's animations take their time; else each is at its end at once.
    pub animations: bool,
    /// The phone is on Wi-Fi, and the app's connections are this host's, with the certificates in this folder trusted
    /// ([`crate::framework::certificates`]); else it is in flight mode. Only without a sandbox, which allows none.
    pub online: Option<&'a Path>,
    /// The network the run starts with, when the call shapes it ([`Step::Network`] changes it). Only with `online`.
    pub shape: Option<&'a Shape>,
    /// The run's own names and name servers, in the lines the loader reads (`emu-elfload`'s `names.rs`). Only with `online`.
    pub dns: Option<&'a str>,
    /// Ends the run at the first stand-in that isn't on this list (`sim_core::host_app::reviewed`).
    pub strict: Option<&'a str>,
    /// Has the app stay after its steps, to take changes until the other end of the socket is gone (`app/src/Live.kt`).
    pub live: Option<Live<'a>>,
    /// Has the app stay after its steps, to do those that come through this pipe until its other end is closed
    /// ([`crate::feed`], `app/src/Fed.kt`). Not with `live`, which takes the same standard input.
    pub fed: Option<&'a std::fs::File>,
    /// The app's own compiled code ([`crate::app_code`]), a directory with `<isa>/base.odex` in it.
    pub code: Option<&'a Path>,
    pub limits: Limits<'a>,
}

/// The way to an app that stays.
#[derive(Clone, Copy)]
pub struct Live<'a> {
    /// One end of a pair of connected sockets, which the process gets as its standard input.
    pub socket: &'a std::fs::File,
    /// What the other end greets the app's agent with.
    pub token: &'a str,
}

/// How long a run may take and how much it may say.
pub struct Limits<'a> {
    pub timeout: Duration,
    pub output: usize,
    pub on_start: &'a (dyn Fn(u32) + Sync),
}

/// In a run's folder, what the program tells of each thing it did.
pub fn results(work: &Path) -> PathBuf {
    work.join("results.jsonl")
}

/// Step `i` of a run in `work`, as the program reads it.
pub fn step_line(work: &Path, i: usize, step: &Step) -> String {
    step.to_json(&screenshot(work, i).to_string_lossy()).to_string()
}

/// Where step `i` puts its picture.
pub fn screenshot(work: &Path, i: usize) -> PathBuf {
    work.join(format!("step-{i}.png"))
}

/// Removes step `i`'s picture, once it was read.
pub fn forget_screenshot(work: &Path, i: usize) {
    let _ = std::fs::remove_file(screenshot(work, i));
}

/// A picture a step left in `work`.
pub fn read_screenshot(work: &Path, i: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let path = screenshot(work, i);
    let mut png = Vec::new();
    launch::open_plain(&path).and_then(|f| f.take(MAX_SCREENSHOT).read_to_end(&mut png)).map_err(Error::io(&path))?;
    Ok(png)
}

/// What [`Host::opengl`] holds: ANGLE, and SwiftShader's Vulkan under it.
#[cfg(target_os = "macos")]
pub const OPENGL: [&str; 3] = ["libEGL.dylib", "libGLESv2.dylib", "libvk_swiftshader.dylib"];
/// What [`Host::opengl`] holds: ANGLE, and SwiftShader's Vulkan under it.
#[cfg(not(target_os = "macos"))]
pub const OPENGL: [&str; 3] = ["libEGL.so", "libGLESv2.so", "libvk_swiftshader.so"];

/// The most of a picture read: its pixels, uncompressed, are under it.
const MAX_SCREENSHOT: u64 = 32 << 20;

/// What a run reads outside its folder: the runtime, the framework, layoutlib, and the program's native half. The app
/// comes on top.
pub(crate) fn reads(host: &Host<'_>) -> Vec<PathBuf> {
    let f = host.framework;
    let mut paths = vec![host.runtime.root().to_owned(), host.native.dir.clone()];
    paths.extend(host.runtime.boot_dir().map(Path::to_owned));
    paths.extend(host.image.and_then(Path::parent).map(Path::to_owned));
    paths.extend(f.boot_jars.iter().map(|(_, jar)| jar.clone()));
    paths.extend(f.native_lib.parent().map(Path::to_owned));
    paths.extend([f.icu_data.clone(), f.keyboard.clone(), f.build_prop.clone(), f.fonts.clone()]);
    paths.push(host.resources.to_owned());
    paths.extend(crate::framework::beside(host.resources));
    paths.extend(shared_libraries(host.resources));
    paths.extend(host.opengl.map(Path::to_owned));
    paths
}

/// The JARs beside `resources` an app's manifest can name with `uses-library`: a dot in the name tells them from the
/// system's own, as in the program's `App.kt`.
fn shared_libraries(resources: &Path) -> Vec<PathBuf> {
    let files = resources.parent().and_then(|dir| std::fs::read_dir(dir).ok()).into_iter().flatten().flatten().map(|f| f.path());
    let mut jars: Vec<_> = files
        .filter(|p| p.extension().is_some_and(|e| e == "jar") && p.file_stem().is_some_and(|s| s.to_string_lossy().contains('.')))
        .collect();
    jars.sort();
    jars
}

/// Runs the app. Its results are `sim_core::host_app`'s to read.
pub fn run(req: &Request<'_>) -> Result<launch::Outcome> {
    run_with(req, &More::default())
}

/// The app's APK in its run's folder, where ART finds `code` beside it: compiled code goes by the name of its APK, and the
/// copy of an APK is named for its hash.
fn beside_code(work: &Path, apk: &Path, code: &Path) -> Result<PathBuf> {
    let dir = work.join("app");
    std::fs::create_dir_all(&dir).map_err(Error::io(&dir))?;
    let base = dir.join(BASE);
    link(apk, &base)?;
    link(code, &dir.join("oat"))?;
    Ok(base)
}

/// What an installed app's APK is called on a device.
pub(crate) const BASE: &str = "base.apk";

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> Result<()> {
    std::os::unix::fs::symlink(to, at).map_err(Error::io(at))
}

#[cfg(not(unix))]
fn link(_: &Path, at: &Path) -> Result<()> {
    Err(Error::io(at)(std::io::ErrorKind::Unsupported.into()))
}

/// What only a run that records has.
#[derive(Clone, Copy, Default)]
pub(crate) struct More<'a> {
    /// More of the runtime's own options.
    pub options: &'a [OsString],
    /// Whether the app's code is recorded too.
    pub record_app: bool,
    /// Where the runner writes the system's fonts ([`crate::image::FONTS`]).
    pub fonts_to: Option<&'a Path>,
}

/// [`run`], with more of the runtime's own options. With `record_app`, the app's APK is also on the runtime's class path,
/// whose code is what ART records ([`sim_core::host_art::record_app_profile`]).
pub(crate) fn run_with(req: &Request<'_>, more: &More<'_>) -> Result<launch::Outcome> {
    let put = |name: &str, bytes: &[u8]| {
        let path = req.work.join(name);
        std::fs::write(&path, bytes).map_err(Error::io(&path)).map(|()| path)
    };
    std::fs::create_dir_all(req.work).map_err(Error::io(req.work))?;
    let steps: String = req.steps.iter().enumerate().map(|(i, s)| step_line(req.work, i, s) + "\n").collect();
    let steps = put("steps.jsonl", steps.as_bytes())?;
    // Where no native library loads, an app without a build for this host of its own runs as any other: `not_loaded` names
    // them. On a Mac an app with none is refused, which a Linux host did not do before it loaded libraries either.
    if LOADER.is_some() && cfg!(target_os = "macos") {
        mapped::for_arm64(req.apk)?;
    }
    // Who signed the app, and the system: a line of hex for each certificate.
    for (name, signers) in [("signers.txt", mapped::signers(req.apk)?), ("platform-signers.txt", mapped::signers_in(req.host.resources)?)] {
        let lines: Vec<String> = signers.iter().map(|c| c.iter().map(|b| format!("{b:02x}")).collect()).collect();
        put(name, lines.join("\n").as_bytes())?;
    }
    if !req.grant.is_empty() {
        put("grants.txt", req.grant.join("\n").as_bytes())?;
    }
    if !req.animations {
        put("no-animations", b"")?;
    }
    if let Some(certificates) = req.online {
        put("online", certificates.as_os_str().as_encoded_bytes())?;
        if let Some(shape) = req.shape {
            put("shape.json", &serde_json::to_vec(shape).map_err(|e| Error::Setup(e.to_string()))?)?;
        }
        if let Some(dns) = req.dns {
            put("dns.txt", dns.as_bytes())?;
        }
    }
    let text = |p: &Path| p.display().to_string();
    put("fonts.txt", text(&req.host.framework.fonts).as_bytes())?;
    if let Some(folder) = req.host.opengl {
        put("opengl.txt", text(folder).as_bytes())?;
    }
    let shown = req.code.map(|code| beside_code(req.work, req.apk, code)).transpose()?;
    let mut args = vec![text(&req.host.native.library), text(req.host.resources), text(shown.as_deref().unwrap_or(req.apk))];
    args.extend([req.activity.unwrap_or_default().to_owned(), text(req.work), text(&steps), text(req.stubs)]);
    if let Some(reviewed) = req.strict {
        args.push(text(&put("reviewed.txt", reviewed.as_bytes())?));
    }
    if let Some(live) = &req.live {
        if req.strict.is_none() {
            args.push(String::new());
        }
        args.push(live.token.to_owned());
    }
    if req.fed.is_some() {
        put("fed", b"")?;
    }
    if spans::on() {
        put(SPANS_ASKED, std::env::var(SPANS_TEXT).unwrap_or_default().as_bytes())?;
    }
    let runtime = req.host.runtime.build().release;
    let copies = mapped::only_true_notes(req.apk, runtime)?;
    // A run that stays may be asked for a network step later, and the shaper goes in at a process's start only.
    let shaped =
        req.online.is_some() && (req.shape.is_some() || req.fed.is_some() || req.steps.iter().any(|s| matches!(s, Step::Network { .. })));
    let env = if shaped { shaper_env(&req.host.native.shaper, &req.work.join(PROFILE)) } else { Vec::new() };
    let with = Extra { app: Some(req.apk), code: req.code, stdin: req.live.map(|l| l.socket).or(req.fed), env: &env, more: *more };
    let go = || start(&req.host, req.work, &args, &with, &req.limits);
    #[cfg(unix)]
    let out = crate::codecs::beside(req.host.codecs.as_ref(), req.host.sandbox, req.work, go)?;
    #[cfg(not(unix))]
    let out = go()?;
    if spans::on() {
        spans::add(spans::parse(&launch::read_text(&req.work.join(SPANS_TAKEN), MAX_SPANS)?, "app"));
    }
    // The app's process can write in that folder too. All it can claim is that an APK of its own was checked, never another
    // file, and the note is simee's to write, where the app can't.
    if let Err(e) = launch::read_text(&req.work.join(OPENED), MAX_OPENED).and_then(|opened| mapped::checked(&copies, &opened, runtime)) {
        eprintln!("simee: the app's code will be checked again at its next start: {e}");
    }
    Ok(out)
}

/// In a run's folder, the shaper's profile file, which the program writes (`app/src/Online.kt`).
const PROFILE: &str = "netshape.conf";

/// What has a process start with the shaper in it, reading `profile`.
fn shaper_env(shaper: &Path, profile: &Path) -> Vec<(OsString, OsString)> {
    let insert = if cfg!(target_os = "macos") { "DYLD_INSERT_LIBRARIES" } else { "LD_PRELOAD" };
    vec![(insert.into(), shaper.into()), ("SIMEE_NETSHAPE".into(), profile.into())]
}

/// In a run's folder, has the program write where its time goes (`app/src/Spans.kt`) to [`SPANS_TAKEN`]. It holds texts
/// of the app's, a line each, and the program notes and renders the first frame that shows one; empty for none.
const SPANS_ASKED: &str = "spans.txt";
const SPANS_TAKEN: &str = "spans.jsonl";
/// The most of it that is read: the app's process writes it.
const MAX_SPANS: u64 = 64 << 20;
/// The variable the texts are taken from.
const SPANS_TEXT: &str = "SIMEE_CALL_SPANS_TEXT";

/// In a run's folder, the APKs whose code ART opened, a line each; missing when the app didn't get that far.
const OPENED: &str = "opened.txt";
const MAX_OPENED: u64 = 1 << 20;

/// In a run's folder, there once the sandbox was seen to hold. The program opens nothing of the app's before
/// (`app/src/HostApp.kt`), and waits for it whether or not there is a test, so a mistake here stops a run.
const TESTED: &str = "sandbox-tested";

/// What a start may have besides its arguments.
#[derive(Default)]
struct Extra<'a> {
    app: Option<&'a Path>,
    code: Option<&'a Path>,
    stdin: Option<&'a std::fs::File>,
    env: &'a [(OsString, OsString)],
    more: More<'a>,
}

/// Where the runner gets the system's fonts from, the image's folder if there is one, and where it writes them.
fn fonts(image: Option<&Path>, isa: &str, to: Option<&Path>) -> Vec<String> {
    let mut args = Vec::new();
    #[cfg(unix)]
    if let Some(folder) = image.and_then(Path::parent) {
        args.extend(["--font-table".to_owned(), folder.join(crate::image::under(isa, crate::image::FONTS)).display().to_string()]);
    }
    #[cfg(not(unix))]
    let _ = (image, isa);
    if let Some(to) = to {
        args.extend(["--write-font-table".to_owned(), to.display().to_string()]);
    }
    args
}

/// Starts the program in `work`, over the runner.
fn start(host: &Host<'_>, work: &Path, args: &[String], with: &Extra<'_>, limits: &Limits<'_>) -> Result<launch::Outcome> {
    let dex = work.join("HostApp.dex");
    std::fs::write(&dex, DEX).map_err(Error::io(&dex))?;
    let mut runner = fonts(host.image, host.runtime.build().isa, with.more.fonts_to);
    runner.extend(["--main".to_owned(), MAIN.to_owned()]);
    runner.extend_from_slice(args);
    let mut classpath = vec![dex];
    classpath.extend(with.app.filter(|_| with.more.record_app).map(Path::to_owned));
    let tested = &work.join(TESTED);
    match std::fs::remove_file(tested) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::io(tested)(e)),
        _ => {}
    }
    let say_tested = move || std::fs::write(tested, b"").map_err(Error::io(tested));
    let confine = |command: &Command| match host.sandbox {
        Some(sandbox) => {
            let mut paths = reads(host);
            paths.extend(with.app.into_iter().chain(with.code).map(Path::to_owned));
            paths.extend(with.app.map(|a| a.with_extension(mapped::NOTE)).filter(|note| note.is_file()));
            // ART itself opens an app on its class path, before the program could wait.
            if with.more.record_app {
                let command = sandbox.confine(command, work, &paths, host.canceled)?;
                say_tested()?;
                return Ok(Confined { command, test: None });
            }
            let (command, test) = sandbox.confine_untried(command, work, &paths, host.canceled)?;
            let Some(test) = test else {
                say_tested()?;
                return Ok(Confined { command, test: None });
            };
            Ok(Confined { command, test: Some(Box::new(move |canceled| test.passes(canceled).and_then(|()| say_tested()))) })
        }
        None => Err(Error::Setup("no sandbox".into())),
    };
    if host.sandbox.is_none() {
        say_tested()?;
    }
    launch::run(&launch::Request {
        runtime: host.runtime,
        work,
        classpath: &classpath,
        framework: Some(host.framework),
        runner_args: &runner,
        libraries: Some(&host.native.dir),
        image: host.image,
        options: with.more.options,
        env: with.env,
        cwd: Some(work),
        confine: if host.sandbox.is_some() { Some(&confine) } else { None },
        stdin: with.stdin,
        timeout: limits.timeout,
        output_limit: limits.output,
        on_start: limits.on_start,
        canceled: host.canceled,
    })
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
