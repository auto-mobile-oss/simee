//! What an Android device shows an app's root and emulator checks (#2514): AutoMobile's eleven
//! signals (`features/deviceCondition/integritySignals.ts`, after RootBeer, Talsec and
//! EmulatorDetector), read, and the ones that can change changed.
//!
//! Files are planted and hidden only in the view apps get: a read-only overlay over the file's
//! directory, mounted in zygote's mount namespace, which every app started later is a copy of. The
//! system image stays as it is, adb keeps its own `su`, and a reboot ends it. (AutoMobile writes to a
//! remounted `/system`, which needs an AVD booted with `-writable-system`.) What the image itself says
//! (`ro.*` properties, `Build` fields) stays.
//!
//! No I/O: `sim-api`'s `integrity.rs` runs the scripts.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signal {
    pub id: &'static str,
    /// `root` or `emulator`: which kind of check looks for it.
    pub family: &'static str,
    pub description: &'static str,
    /// Whether it can change while the device runs.
    pub changeable: bool,
}

const fn signal(id: &'static str, family: &'static str, description: &'static str, changeable: bool) -> Signal {
    Signal { id, family, description, changeable }
}

pub const SIGNALS: &[Signal] = &[
    signal("su-binary", "root", "an `su` in a directory root checks look in", true),
    signal("superuser-apk", "root", "/system/app/Superuser.apk", true),
    signal("selinux-permissive", "root", "SELinux is permissive", true),
    signal("debuggable-build", "root", "ro.debuggable is 1", false),
    signal("insecure-build", "root", "ro.secure is 0", false),
    signal("test-keys", "root", "ro.build.tags has test-keys", false),
    signal("missing-otacerts", "root", "/etc/security/otacerts.zip is missing", true),
    signal("qemu-props", "emulator", "ro.kernel.qemu or ro.boot.qemu is set", false),
    signal("emulator-hardware", "emulator", "ro.hardware is goldfish or ranchu", false),
    signal("qemu-pipe", "emulator", "/dev/qemu_pipe exists", false),
    signal("emulator-build-fields", "emulator", "the build's fingerprint, model or name is an emulator's", false),
];

/// The signals a preset turns on or off: AutoMobile's three.
const PRESET: [&str; 3] = ["su-binary", "superuser-apk", "selinux-permissive"];

const SU: [&str; 7] =
    ["/system/xbin/su", "/system/bin/su", "/su/bin/su", "/sbin/su", "/data/local/su", "/data/local/bin/su", "/data/local/xbin/su"];
const SUPERUSER: &str = "/system/app/Superuser.apk";
const OTACERTS: &str = "/system/etc/security/otacerts.zip";
const PIPE: &str = "/dev/qemu_pipe";
const PROPS: [&str; 9] = [
    "ro.debuggable",
    "ro.secure",
    "ro.build.tags",
    "ro.kernel.qemu",
    "ro.boot.qemu",
    "ro.hardware",
    "ro.build.fingerprint",
    "ro.product.model",
    "ro.product.name",
];
/// The directories a file may be planted in or hidden from: system ones, which apps only read.
const DIRS: [&str; 4] = ["/system/xbin", "/system/bin", "/system/app", "/system/etc/security"];
/// Where the overlays' files are, in memory.
const HOME: &str = "/dev/simee-integrity";
/// The overlays' name in the mount table.
const MOUNT: &str = "simee-integrity";

/// Files as apps should see them where that isn't what the image has: there, or not.
pub type Overrides = BTreeMap<String, bool>;

/// What a call asks for: each signal on or off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Read,
    /// Everything as the image has it.
    Reset,
    Set(BTreeMap<&'static str, bool>),
}

impl Request {
    pub fn parse(p: &Value) -> Result<Request, String> {
        let given = |k: &str| p.get(k).filter(|v| !v.is_null());
        let reset = match given("reset") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| format!("`reset` must be true or false, not {v}"))?,
        };
        let mut want = BTreeMap::new();
        match given("preset").map(|v| v.as_str().unwrap_or("")) {
            None => {}
            Some("maximally-detectable") => want.extend(PRESET.map(|id| (id, true))),
            Some("minimally-detectable") => want.extend(PRESET.map(|id| (id, false))),
            Some(_) => return Err("`preset` is maximally-detectable or minimally-detectable".into()),
        }
        if let Some(v) = given("signals") {
            let of = v.as_object().ok_or("`signals` is an object: {\"su-binary\": \"on\"}")?;
            for (id, v) in of {
                let known = SIGNALS.iter().find(|s| s.id == id).ok_or_else(|| {
                    let ids: Vec<&str> = SIGNALS.iter().map(|s| s.id).collect();
                    format!("unknown signal `{id}` ({})", ids.join(", "))
                })?;
                let on = match v {
                    Value::Bool(b) => *b,
                    v if v == "on" => true,
                    v if v == "off" => false,
                    v => return Err(format!("signal `{id}` is on or off, not {v}")),
                };
                want.insert(known.id, on);
            }
        }
        match (reset, want.is_empty()) {
            (true, false) => Err("`reset` puts every signal back: give it alone".into()),
            (true, true) => Ok(Request::Reset),
            (false, true) => Ok(Request::Read),
            (false, false) => Ok(Request::Set(want)),
        }
    }
}

/// The device as read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    props: BTreeMap<String, String>,
    permissive: bool,
    /// The checked files as the image has them.
    base: BTreeSet<String>,
    /// The same as an app started now sees them; the image's without root.
    apps: BTreeSet<String>,
    /// The system directories there are.
    dirs: BTreeSet<String>,
    pub overrides: Overrides,
}

/// The script that reads it all; as root it looks through zygote's eyes too.
pub fn read_script(root: bool) -> String {
    let files = [&SU[..], &[SUPERUSER, OTACERTS, PIPE]].concat().join(" ");
    let apps = match root {
        true => format!("Z=$(pidof zygote64 zygote | cut -d' ' -f1); nsenter -t $Z -m -- ls -d {files} 2>/dev/null"),
        false => format!("ls -d {files} 2>/dev/null"),
    };
    format!(
        "echo @props; for k in {}; do echo \"$k=$(getprop $k)\"; done; echo @selinux; getenforce; \
         echo @base; ls -d {files} 2>/dev/null; echo @apps; {apps}; echo @dirs; ls -d {} 2>/dev/null; \
         echo @overrides; cat {HOME}/overrides 2>/dev/null; echo @end",
        PROPS.join(" "),
        DIRS.join(" ")
    )
}

pub fn parse_reading(text: &str) -> Result<Reading, String> {
    let mut r = Reading::default();
    let mut section = "";
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(name) = line.strip_prefix('@') {
            section = name;
            continue;
        }
        match section {
            "props" => {
                if let Some((k, v)) = line.split_once('=') {
                    r.props.insert(k.into(), v.into());
                }
            }
            "selinux" => r.permissive |= line == "Permissive",
            "base" => drop(r.base.insert(line.into())),
            "apps" => drop(r.apps.insert(line.into())),
            "dirs" => drop(r.dirs.insert(line.into())),
            "overrides" => {
                if let Some(path) = line.strip_prefix('+') {
                    r.overrides.insert(path.into(), true);
                } else if let Some(path) = line.strip_prefix('-') {
                    r.overrides.insert(path.into(), false);
                }
            }
            _ => {}
        }
    }
    if section == "end" { Ok(r) } else { Err(format!("the device's signals couldn't be read: {}", text.trim())) }
}

impl Reading {
    pub fn active(&self, id: &str) -> bool {
        let prop = |k: &str| self.props.get(k).map_or("", String::as_str);
        let there = |p: &str| self.apps.contains(p);
        match id {
            "su-binary" => SU.iter().any(|p| there(p)),
            "superuser-apk" => there(SUPERUSER),
            "selinux-permissive" => self.permissive,
            "debuggable-build" => prop("ro.debuggable") == "1",
            "insecure-build" => prop("ro.secure") == "0",
            "test-keys" => prop("ro.build.tags").contains("test-keys"),
            "missing-otacerts" => !there(OTACERTS),
            "qemu-props" => ["ro.kernel.qemu", "ro.boot.qemu"].iter().any(|k| matches!(prop(k), "1" | "true")),
            "emulator-hardware" => matches!(prop("ro.hardware"), "goldfish" | "ranchu"),
            "qemu-pipe" => there(PIPE),
            "emulator-build-fields" => ["ro.build.fingerprint", "ro.product.model", "ro.product.name"].iter().any(|k| {
                let v = prop(k).to_ascii_lowercase();
                ["sdk_gphone", "generic", "emulator", "ranchu", "goldfish", "vbox"].iter().any(|w| v.contains(w))
            }),
            _ => false,
        }
    }

    pub fn to_json(&self) -> Value {
        let row = |s: &Signal| json!({"id": s.id, "family": s.family, "description": s.description, "active": self.active(s.id), "changeable": s.changeable});
        SIGNALS.iter().map(row).collect()
    }

    /// The files to show and hide so that apps see `want`. A file outside the system directories
    /// stays: apps may write there, and an overlay would end that.
    pub fn plan(&self, want: &BTreeMap<&'static str, bool>) -> Overrides {
        let mut over = self.overrides.clone();
        // One file there or not, as the image has it where that is what is wanted.
        let mut set = |path: &str, there: bool| {
            over.remove(path);
            let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
            if self.base.contains(path) != there && self.dirs.contains(dir) {
                over.insert(path.to_owned(), there);
            }
        };
        for (id, on) in want {
            match *id {
                "su-binary" => {
                    let real = SU.iter().any(|p| self.base.contains(*p));
                    let plant = if self.dirs.contains(DIRS[0]) { SU[0] } else { SU[1] };
                    for path in SU {
                        set(path, *on && (self.base.contains(path) || !real && path == plant));
                    }
                }
                "superuser-apk" => set(SUPERUSER, *on),
                "missing-otacerts" => set(OTACERTS, !*on),
                _ => {}
            }
        }
        over
    }
}

/// The script, run as root, that ends the overlays there are and mounts ones for `over`.
pub fn apply_script(over: &Overrides) -> String {
    let dirs = DIRS.join(" ");
    let mut s = format!(
        "fail() {{ echo \"simee: $1\"; exit 1; }}; Z=$(pidof zygote64 zygote); [ -n \"$Z\" ] || fail 'no zygote runs'; \
         for z in $Z; do for d in {dirs}; do \
         grep -q \"^{MOUNT} $d \" /proc/$z/mounts && {{ nsenter -t $z -m -- umount -l $d || fail \"$d can't be put back\"; }}; done; done; \
         grep -q ' {HOME} ' /proc/mounts && umount -l {HOME}; rmdir {HOME} 2>/dev/null; "
    );
    if over.is_empty() {
        return s + "true";
    }
    s.push_str(&format!("mkdir {HOME} && mount -t tmpfs -o mode=755 simee {HOME} || fail 'no memory filesystem'; "));
    let mut used: Vec<(usize, &str)> = Vec::new();
    for (path, there) in over {
        let Some((dir, name)) = path.rsplit_once('/') else { continue };
        let Some(n) = DIRS.iter().position(|d| *d == dir) else { continue };
        if !used.contains(&(n, dir)) {
            used.push((n, dir));
            s.push_str(&format!("mkdir {HOME}/{n} && chcon u:object_r:system_file:s0 {HOME}/{n}; "));
        }
        let file = format!("{HOME}/{n}/{name}");
        s.push_str(&match there {
            // A file that is there and does nothing.
            true => format!(
                "printf '#!/system/bin/sh\\nexit 1\\n' > {file} && chmod {} {file} && chcon u:object_r:system_file:s0 {file} || fail 'no {name}'; ",
                if name == "su" { "6755" } else { "644" }
            ),
            // An overlay's mark for a name that isn't there.
            false => format!("mknod {file} c 0 0 || fail 'no mark for {name}'; "),
        });
        s.push_str(&format!("echo '{}{path}' >> {HOME}/overrides; ", if *there { '+' } else { '-' }));
    }
    s.push_str("for z in $Z; do ");
    for (n, dir) in used {
        s.push_str(&format!(
            "nsenter -t $z -m -- mount -t overlay {MOUNT} -o ro,lowerdir={HOME}/{n}:{dir} {dir} || fail '{dir} takes no overlay'; "
        ));
    }
    s + "done"
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const PHONE: &str = "@props\nro.debuggable=1\nro.secure=1\nro.build.tags=dev-keys\nro.kernel.qemu=1\nro.boot.qemu=1\nro.hardware=ranchu\n\
ro.build.fingerprint=google/sdk_gphone64_arm64/emu64a:16\n@selinux\nEnforcing\n@base\n/system/xbin/su\n/system/etc/security/otacerts.zip\n\
@apps\n/system/xbin/su\n/system/etc/security/otacerts.zip\n@dirs\n/system/xbin\n/system/bin\n/system/app\n/system/etc/security\n@overrides\n@end\n";

    fn over(items: &[(&str, bool)]) -> Overrides {
        items.iter().map(|(p, t)| ((*p).to_owned(), *t)).collect()
    }

    #[test]
    fn an_emulators_signals_read_as_they_are() {
        let r = parse_reading(PHONE).unwrap();
        let on: Vec<&str> = SIGNALS.iter().map(|s| s.id).filter(|id| r.active(id)).collect();
        assert_eq!(on, ["su-binary", "debuggable-build", "qemu-props", "emulator-hardware", "emulator-build-fields"]);
        assert_eq!(r.to_json()[0]["changeable"], true);
        assert!(parse_reading("sh: nope").is_err());
    }

    #[test]
    fn a_plan_shows_and_hides_only_what_differs_from_the_image() {
        let r = parse_reading(PHONE).unwrap();
        let plan = |ids: &[(&'static str, bool)]| r.plan(&ids.iter().copied().collect());
        assert_eq!(plan(&[("su-binary", true)]), over(&[]), "the image has one");
        assert_eq!(plan(&[("su-binary", false)]), over(&[("/system/xbin/su", false)]));
        assert_eq!(plan(&[("superuser-apk", true)]), over(&[(SUPERUSER, true)]));
        assert_eq!(plan(&[("missing-otacerts", true)]), over(&[(OTACERTS, false)]));
        // Another signal's change stays, and the opposite takes this one's back.
        let mut now = r.clone();
        now.overrides = over(&[(SUPERUSER, true), ("/system/xbin/su", false)]);
        assert_eq!(now.plan(&[("su-binary", true)].into()), over(&[(SUPERUSER, true)]));
        assert_eq!(now.plan(&[("superuser-apk", false)].into()), over(&[("/system/xbin/su", false)]));
        // An image with none, and no xbin.
        let bare = Reading { dirs: ["/system/bin".to_owned()].into(), ..Reading::default() };
        assert_eq!(bare.plan(&[("su-binary", true)].into()), over(&[("/system/bin/su", true)]));
        // Not a system file: it stays, and the reading says so.
        let rooted = Reading { base: ["/data/local/su".to_owned()].into(), ..bare };
        assert_eq!(rooted.plan(&[("su-binary", false)].into()), over(&[]));
    }

    #[test]
    fn the_script_puts_back_first_and_mounts_a_directory_once() {
        let off = apply_script(&Overrides::new());
        assert!(off.contains("umount -l $d") && !off.contains("mount -t overlay"), "{off}");
        let on = apply_script(&over(&[("/system/bin/su", true), ("/system/xbin/su", false), (SUPERUSER, true)]));
        for want in [
            "mknod /dev/simee-integrity/0/su c 0 0",
            "chmod 6755 /dev/simee-integrity/1/su",
            "chmod 644 /dev/simee-integrity/2/Superuser.apk",
            "echo '-/system/xbin/su' >> /dev/simee-integrity/overrides",
            "lowerdir=/dev/simee-integrity/2:/system/app /system/app",
        ] {
            assert!(on.contains(want), "{want} in {on}");
        }
        assert_eq!(on.matches("mount -t overlay").count(), 3);
        let back = parse_reading("@overrides\n-/system/xbin/su\n+/system/bin/su\n@end\n").unwrap();
        assert_eq!(back.overrides, over(&[("/system/xbin/su", false), ("/system/bin/su", true)]));
    }

    #[test]
    fn a_request_is_a_preset_with_signals_over_it() {
        let parse = |v: Value| Request::parse(&v);
        assert_eq!(parse(json!({})), Ok(Request::Read));
        assert_eq!(parse(json!({"reset": true})), Ok(Request::Reset));
        let set = parse(json!({"preset": "maximally-detectable", "signals": {"su-binary": "off", "test-keys": true}}));
        assert_eq!(
            set,
            Ok(Request::Set([("su-binary", false), ("superuser-apk", true), ("selinux-permissive", true), ("test-keys", true)].into()))
        );
        for bad in [
            json!({"preset": "x"}),
            json!({"signals": {"x": "on"}}),
            json!({"signals": {"su-binary": 1}}),
            json!({"signals": []}),
            json!({"reset": true, "preset": "maximally-detectable"}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }
}
