//! `host_app {from_device}` (#6467): what an Android device says of an installed app, why `host_app` can't run one
//! (each refusal names the way out), the name a copy is kept under, and which kept copies go when the cache is full.

use std::collections::BTreeSet;

use sha2::{Digest as _, Sha256};

/// Between the parts of [`android_command`]'s answer.
const PATHS: &str = "@@simee-from:paths";
const HOME: &str = "@@simee-from:home";

/// One shell for all that is asked of an Android device about `package`, which the caller has checked is a package name.
pub fn android_command(package: &str) -> String {
    format!(
        "dumpsys package {package}; echo {PATHS}; pm path {package}; echo {HOME}; \
         cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.HOME"
    )
}

/// Whether every part of [`android_command`] ran: a device that went away says nothing of the app.
pub fn android_answered(out: &str) -> bool {
    out.contains(PATHS) && out.contains(HOME)
}

/// An installed app as [`android_command`] says it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidApp {
    /// `versionName`, else `versionCode`.
    pub version: Option<String>,
    pub min_sdk: Option<u32>,
    /// `primaryCpuAbi`: the ABI the device runs its native libraries as; none for an app with no native code.
    pub abi: Option<String>,
    /// Part of the system image, updated or not.
    pub system: bool,
    /// Its APKs on the device, the base first; none when it isn't installed.
    pub apks: Vec<String>,
    /// The launcher's package.
    pub home: Option<String>,
}

/// Reads [`android_command`]'s answer.
pub fn android_app(out: &str, package: &str) -> AndroidApp {
    let (dump, rest) = out.split_once(PATHS).unwrap_or((out, ""));
    let (paths, home) = rest.split_once(HOME).unwrap_or((rest, ""));
    let mut app = AndroidApp::default();
    let mut apks: Vec<String> = paths.lines().filter_map(|l| l.trim().strip_prefix("package:")).map(str::to_owned).collect();
    apks.sort_by_key(|p| (!p.ends_with("/base.apk"), p.clone()));
    app.apks = apks;
    app.home = home.lines().rev().find_map(|l| l.trim().split_once('/').map(|(p, _)| p.to_owned())).filter(|p| p != "android");
    // The package's own block: the system image's copy of an updated app comes under a header of its own.
    let head = format!("Package [{package}]");
    let block = dump.split_once(&head).map_or("", |(_, b)| b);
    let mut code = None;
    for line in block.lines() {
        let line = line.trim();
        if line.starts_with("Package [") || line.starts_with("Hidden system packages:") {
            break;
        }
        let field = |key: &str| line.split_whitespace().find_map(|w| w.strip_prefix(key));
        if let Some(name) = line.strip_prefix("versionName=") {
            app.version = Some(name.to_owned()).filter(|n| !n.is_empty() && n != "null");
        }
        if line.starts_with("versionCode=") {
            code = field("versionCode=").map(str::to_owned);
            app.min_sdk = field("minSdk=").and_then(|v| v.parse().ok());
        }
        if let Some(abi) = line.strip_prefix("primaryCpuAbi=") {
            app.abi = Some(abi.to_owned()).filter(|a| a != "null");
        }
        if (line.starts_with("flags=[") || line.starts_with("pkgFlags=[")) && line.split_whitespace().any(|w| w == "SYSTEM") {
            app.system = true;
        }
    }
    app.version = app.version.or(code);
    app
}

/// The ABIs with libraries among what `unzip -l` lists of an app's APKs.
pub fn lib_abis(listing: &str) -> BTreeSet<String> {
    let entry = |line: &str| {
        let name = line.split_whitespace().last()?.strip_prefix("lib/")?;
        let (abi, file) = name.split_once('/')?;
        file.ends_with(".so").then(|| abi.to_owned())
    };
    listing.lines().filter_map(entry).collect()
}

/// The most of the user's apps a refusal names.
const NAMED: usize = 30;

fn users(apps: &[String]) -> String {
    if apps.is_empty() {
        return "no app of the user's is installed".into();
    }
    let more = apps.len().saturating_sub(NAMED);
    let shown = apps[..apps.len() - more].join(", ");
    if more == 0 { format!("the user's apps: {shown}") } else { format!("the user's apps: {shown} and {more} more (`apps`)") }
}

/// Why no app can be taken when none is in front.
pub fn nothing_in_front(apps: &[String]) -> String {
    format!("no app is in front: open one on the device, or name it with `bundle_id`; {}", users(apps))
}

/// The launcher is in front, or was named.
pub fn launcher(id: &str, apps: &[String]) -> String {
    format!(
        "{id} is the device's launcher, which host_app doesn't run: open an app on the device, or name it with `bundle_id`; {}",
        users(apps)
    )
}

/// A part of the system.
pub fn system(id: &str, apps: &[String]) -> String {
    format!(
        "{id} is a system app, which needs the system behind it: host_app runs apps that were installed. Open one of them on the device, \
         or name it with `bundle_id`; {}",
        users(apps)
    )
}

/// Why an app that has native libraries for `abis` alone doesn't run on a host that runs `host`'s.
pub fn cpu_refusal(id: &str, abis: &BTreeSet<String>, host: &str) -> Option<String> {
    if abis.is_empty() || abis.contains(host) {
        return None;
    }
    let has = abis.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
    Some(format!(
        "{id}'s native libraries on this device are {has}, and this host's CPU runs {host}: install a build with {host} libraries \
         (on an emulator of this host's CPU), give that build's APK as `apk`, or run it on the device"
    ))
}

/// Why an app that needs Android `min_sdk` doesn't run on host ART of API `host`.
pub fn sdk_refusal(id: &str, min_sdk: Option<u32>, host: u32) -> Option<String> {
    let least = min_sdk.filter(|m| *m > host)?;
    Some(format!(
        "{id} needs Android API {least} or newer, and host ART on this host is API {host}: build it with a minSdk of {host} or less, \
         or run it on the device"
    ))
}

/// A file of an app: its name, its size and the SHA-256 of its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Pairs `paths` with what `stat -c %s <paths>; sha256sum <paths>` printed of them.
pub fn files(out: &str, paths: &[String]) -> Result<Vec<File>, String> {
    let wrong = || format!("the device didn't say the sizes and hashes of the app's files: {}", out.trim());
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let sizes: Vec<u64> = lines.by_ref().take(paths.len()).map(|l| l.parse().map_err(|_| wrong())).collect::<Result<_, _>>()?;
    let mut found = Vec::new();
    for (path, bytes) in paths.iter().zip(sizes) {
        let line = lines.next().ok_or_else(wrong)?;
        let sha = line.split_whitespace().next().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(wrong)?;
        let name = path.rsplit('/').next().unwrap_or(path);
        found.push(File { name: name.to_owned(), bytes, sha256: sha.to_ascii_lowercase() });
    }
    if found.len() == paths.len() { Ok(found) } else { Err(wrong()) }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The name a copy is kept under: the app's identity, so a build that differs in any file has another.
pub fn key(platform: &str, id: &str, version: Option<&str>, files: &[File]) -> String {
    let mut of = format!("{platform}\0{id}\0{}\0", version.unwrap_or_default());
    let mut files: Vec<&File> = files.iter().collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    for f in files {
        of.push_str(&format!("{}\0{}\0{}\0", f.name, f.bytes, f.sha256));
    }
    hex(&Sha256::digest(of.as_bytes())[..16])
}

/// The SHA-256 of what `from` reads, as `sha256sum` prints it.
pub fn sha256(mut from: impl std::io::Read) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match from.read(&mut buf)? {
            0 => return Ok(hex(&hash.finalize())),
            n => hash.update(&buf[..n]),
        }
    }
}

/// A kept copy: its name, what it takes and when it was last used (seconds since the epoch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub key: String,
    pub bytes: u64,
    pub used: u64,
}

/// A copy used this recently may have a run starting from it.
const IN_USE_S: u64 = 3600;

/// The copies to delete, the longest unused first, until what is left takes at most `limit`: never `keep`, and none used
/// within the last hour, so the cache can be over its limit for that long.
pub fn evict(kept: &[Kept], keep: &str, limit: u64, now: u64) -> Vec<String> {
    let mut total: u64 = kept.iter().map(|k| k.bytes).sum();
    let mut old: Vec<&Kept> = kept.iter().filter(|k| k.key != keep && now.saturating_sub(k.used) >= IN_USE_S).collect();
    old.sort_by_key(|k| (k.used, k.key.clone()));
    let mut gone = Vec::new();
    for k in old {
        if total <= limit {
            break;
        }
        total -= k.bytes;
        gone.push(k.key.clone());
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "Activity Resolver Table:\nPackages:\n  Package [com.example.app] (1a2b):\n    codePath=/data/app/x\n    \
        primaryCpuAbi=arm64-v8a\n    versionCode=7 minSdk=24 targetSdk=35\n    versionName=1.4\n    flags=[ HAS_CODE ALLOW_BACKUP ]\n\
        Hidden system packages:\n  Package [com.example.app] (3c4d):\n    flags=[ SYSTEM ]\n";

    fn out(dump: &str, paths: &str, home: &str) -> String {
        format!("{dump}\n{PATHS}\n{paths}\n{HOME}\n{home}\n")
    }

    #[test]
    fn an_android_app_is_read_from_its_own_block() {
        let text = out(
            DUMP,
            "package:/data/app/x/split_config.arm64_v8a.apk\npackage:/data/app/x/base.apk",
            "priority=0\ncom.android.launcher3/.Launcher",
        );
        let app = android_app(&text, "com.example.app");
        assert_eq!((app.version.as_deref(), app.min_sdk, app.abi.as_deref()), (Some("1.4"), Some(24), Some("arm64-v8a")));
        assert!(!app.system, "the hidden package's flags aren't this one's");
        assert_eq!(app.apks, ["/data/app/x/base.apk", "/data/app/x/split_config.arm64_v8a.apk"]);
        assert_eq!(app.home.as_deref(), Some("com.android.launcher3"));
        let system = android_app(
            &out(
                "  Package [a.b] (1):\n    versionCode=3 minSdk=21\n    primaryCpuAbi=null\n    pkgFlags=[ SYSTEM HAS_CODE ]",
                "",
                "android/com.android.internal.app.ResolverActivity",
            ),
            "a.b",
        );
        assert_eq!((system.system, system.version.as_deref(), system.abi, system.home), (true, Some("3"), None, None));
        assert_eq!(android_app(&out("", "", ""), "a.b"), AndroidApp::default());
        assert!(android_answered(&text) && !android_answered("error: device offline"));
    }

    #[test]
    fn refusals_are_only_for_what_can_not_run() {
        let abis = lib_abis("  1024  2026-01-01 00:00   lib/arm64-v8a/libx.so\n  12  2026-01-01 00:00   assets/lib/x86_64/no.so\n");
        assert_eq!(abis, BTreeSet::from(["arm64-v8a".to_owned()]));
        assert_eq!(cpu_refusal("a.b", &abis, "arm64-v8a"), None);
        assert_eq!(cpu_refusal("a.b", &BTreeSet::new(), "x86_64"), None);
        let why = cpu_refusal("a.b", &abis, "x86_64").expect("refused");
        assert!(why.contains("arm64-v8a") && why.contains("x86_64") && why.contains("`apk`"), "{why}");
        assert_eq!(sdk_refusal("a.b", Some(36), 36), None);
        assert_eq!(sdk_refusal("a.b", None, 36), None);
        assert!(sdk_refusal("a.b", Some(37), 36).expect("refused").contains("API 37"));
        let many: Vec<String> = (0..32).map(|i| format!("a.b{i}")).collect();
        assert!(system("c.d", &many).contains("and 2 more"));
        assert!(launcher("c.d", &[]).contains("no app of the user's"));
    }

    #[test]
    fn a_key_changes_with_any_file_and_not_with_their_order() {
        let paths = ["/x/base.apk".to_owned(), "/x/split.apk".to_owned()];
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let found = files(&format!("10\n20\n{a}  /x/base.apk\n{b}  /x/split.apk\n"), &paths).expect("files");
        assert_eq!(found[1], File { name: "split.apk".into(), bytes: 20, sha256: b });
        let of = |files: &[File]| key("android", "a.b", Some("1"), files);
        let reversed: Vec<File> = found.iter().rev().cloned().collect();
        assert_eq!(of(&found), of(&reversed));
        let mut other = found.clone();
        other[1].bytes = 21;
        assert_ne!(of(&found), of(&other));
        assert_ne!(of(&found), key("android", "a.b", Some("2"), &found));
        assert!(files("10\nsha256sum: not found", &paths).is_err());
        assert_eq!(sha256(&b"abc"[..]).expect("read"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn the_longest_unused_copies_go_first_and_a_fresh_one_stays() {
        let kept = |key: &str, used| Kept { key: key.into(), bytes: 10, used };
        let all = [kept("old", 0), kept("older", 0), kept("new", 9_000), kept("just", 10_000)];
        assert_eq!(evict(&all, "just", 40, 10_000), Vec::<String>::new());
        assert_eq!(evict(&all, "just", 30, 10_000), ["old"]);
        assert_eq!(evict(&all, "just", 0, 10_000), ["old", "older"]);
    }
}
