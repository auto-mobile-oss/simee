//! The container's control group.
//!
//! Android's init puts every service in a control group of its own and starts none when it can't.
//! It needs one that belongs to the container's root, with nothing else in it. systemd is what
//! gives one out: the container starts in a transient scope with `Delegate=yes` ([`Scope`]), which
//! this then hands to container root ([`Group`]). A user asks their own systemd, root the host's.

use crate::launch::{Error, IdMap, quote, run_admin};
use crate::probe::HostView;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const ROOT: &str = "/sys/fs/cgroup";
/// The files a delegated group's owner writes, beside the directory itself (cgroups(7)).
const DELEGATED: [&str; 4] = ["cgroup.procs", "cgroup.threads", "cgroup.subtree_control", "memory.oom.group"];

/// Which systemd to ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The host's, by root.
    System,
    /// The user's own, whose sockets are in this directory.
    User { runtime: PathBuf },
}

/// What a container may take of the host, set on its scope: not a file container root owns, so it can't raise it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Bytes of memory, the page cache of its files included.
    pub memory: Option<u64>,
    /// Processor time, in processors. The guest still sees all of the host's.
    pub cpus: Option<u32>,
}

impl Limits {
    fn properties(self) -> Vec<String> {
        let memory = self.memory.map(|bytes| format!("--property=MemoryMax={bytes}"));
        let cpus = self.cpus.map(|n| format!("--property=CPUQuota={}%", u64::from(n) * 100));
        memory.into_iter().chain(cpus).collect()
    }

    /// Fails unless the group `dir` has them: systemd takes a limit it can't set without a word, when the user's
    /// manager wasn't given the controller.
    fn check(self, dir: &Path) -> Result<(), Error> {
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let refused = |what: &str| {
            Err(Error::Invalid(format!(
                "this host can't limit a container's {what} for this user: give their systemd the controllers \
                 (Delegate=memory cpu pids in a user@.service drop-in), or leave the limit out"
            )))
        };
        // The kernel rounds down to a page, at most 64 KB.
        let memory = read("memory.max").trim().parse::<u64>().ok();
        if self.memory.is_some_and(|want| !memory.is_some_and(|got| got <= want && want - got < 65_536)) {
            return refused("memory");
        }
        if self.cpus.is_some_and(|want| processors(&read("cpu.max")) != Some(u64::from(want))) {
            return refused("processor time");
        }
        Ok(())
    }
}

/// The whole processors `cpu.max` (`quota period`, or `max period`) allows.
fn processors(text: &str) -> Option<u64> {
    let (quota, period) = text.trim().split_once(' ')?;
    let (quota, period) = (quota.parse::<u64>().ok()?, period.parse::<u64>().ok()?);
    (quota.checked_rem(period)? == 0).then(|| quota / period)
}

/// Why there is no control group for a container here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub why: String,
    pub fix: String,
}

impl Scope {
    pub fn for_host(view: &dyn HostView) -> Result<Scope, Missing> {
        let need = |why: &str, fix: String| Err(Missing { why: why.into(), fix });
        if !view.exists("/run/systemd/system") || !view.on_path("systemd-run") {
            return need("this host doesn't run systemd, which gives the container its control group", "run on a host with systemd".into());
        }
        let uid = view.euid();
        if uid == 0 {
            if !view.on_path("setpriv") {
                return need("setpriv isn't installed", "install util-linux".into());
            }
            return Ok(Scope::System);
        }
        let runtime = format!("/run/user/{uid}");
        if !view.exists(&format!("{runtime}/systemd/private")) {
            return need(
                "this user has no systemd of their own running",
                "`sudo loginctl enable-linger $USER`, or log in through a session".into(),
            );
        }
        Ok(Scope::User { runtime: runtime.into() })
    }

    /// `argv` in a new scope called `unit`. It keeps its process (`systemd-run --scope` replaces
    /// itself). Root's drops to the container's range on the way, after asking systemd as root:
    /// what makes the user namespace must be the id that is root in it.
    pub fn argv(&self, unit: &str, limits: Limits, idmap: &IdMap, argv: Vec<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Scope::User { runtime } = self {
            out.extend(["env".into(), format!("XDG_RUNTIME_DIR={}", runtime.display())]);
        }
        out.push("systemd-run".into());
        if matches!(self, Scope::User { .. }) {
            out.push("--user".into());
        }
        out.extend(["--scope", "--quiet", "--collect", "--property=Delegate=yes"].map(String::from));
        out.extend(limits.properties());
        out.extend([format!("--unit={unit}"), "--".into()]);
        if let IdMap::Root { uid, gid } = idmap {
            out.extend([
                "setpriv".into(),
                format!("--reuid={}", uid.0),
                format!("--regid={}", gid.0),
                "--clear-groups".into(),
                "--".into(),
            ]);
        }
        out.extend(argv);
        out
    }
}

/// A scope name nothing else on the host has while this process lives.
pub fn unit() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("simee-container-{}-{}.scope", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A running container's control group, owned by its root. Dropping it, once the container is gone,
/// removes what is left of it: a user's systemd can't delete the groups Android made in it.
#[derive(Debug)]
pub struct Group {
    dir: PathBuf,
    idmap: IdMap,
}

impl Group {
    /// Hands the scope `unit`, which process `pid` is in, to container root, once it has its `limits`.
    pub fn hand_over(pid: u32, unit: &str, limits: Limits, idmap: &IdMap) -> Result<Group, Error> {
        let file = format!("/proc/{pid}/cgroup");
        let text = std::fs::read_to_string(&file).map_err(|err| Error::Io { what: format!("reading {file}"), err })?;
        // Anything else would be a group with other processes in it.
        let dir = dir_of(&text, unit)
            .ok_or_else(|| Error::Invalid(format!("the container isn't in its control group {unit}: {}", text.trim())))?;
        limits.check(&dir)?;
        let paths: Vec<PathBuf> =
            std::iter::once(dir.clone()).chain(DELEGATED.iter().map(|f| dir.join(f)).filter(|p| p.exists())).collect();
        match idmap {
            IdMap::Root { uid, gid } => {
                for p in &paths {
                    std::os::unix::fs::chown(p, Some(uid.0), Some(gid.0))
                        .map_err(|err| Error::Io { what: format!("handing {} to container root", p.display()), err })?;
                }
            }
            IdMap::Rootless { .. } => {
                let list = paths.iter().map(|p| quote(&p.display().to_string())).collect::<Vec<_>>().join(" ");
                run_admin(idmap, &format!("exec chown 1:1 -- {list}"), "handing the control group to container root", &dir)?;
            }
        }
        Ok(Group { dir, idmap: idmap.clone() })
    }

    /// The group of a process that has none.
    #[cfg(test)]
    pub(crate) fn nowhere() -> Group {
        Group { dir: "/nonexistent".into(), idmap: IdMap::Root { uid: (1, 1), gid: (1, 1) } }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Waits until no process is left in the group: the kernel takes a moment to end a whole Android after its
    /// `/init`, and until then its files are in use. False when some are left after `limit`.
    pub fn wait_empty(&self, limit: Duration) -> bool {
        let start = Instant::now();
        // A group that is gone has nobody in it.
        while std::fs::read_to_string(self.dir.join("cgroup.events")).is_ok_and(|text| populated(&text)) {
            if start.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// Whether `cgroup.events` says a process is in the group or one below it.
fn populated(text: &str) -> bool {
    text.lines().any(|l| l == "populated 1")
}

impl Drop for Group {
    fn drop(&mut self) {
        // The host's systemd removes root's by itself.
        if matches!(self.idmap, IdMap::Root { .. }) || !self.dir.exists() {
            return;
        }
        // The last processes may still be exiting. Only empty groups can be removed at all.
        let script = format!(
            "d={}\nfor _ in 1 2 3 4 5 6 7 8 9 10; do\n  [ -d \"$d\" ] || exit 0\n  find \"$d\" -depth -type d -exec rmdir {{}} \\; 2>/dev/null || true\n  [ -d \"$d\" ] && sleep 0.1\ndone\n",
            quote(&self.dir.display().to_string())
        );
        let _ = run_admin(&self.idmap, &script, "removing the control group", &self.dir);
    }
}

/// The directory of the group `/proc/PID/cgroup` (`text`) names, when it is `unit`'s.
fn dir_of(text: &str, unit: &str) -> Option<PathBuf> {
    let path = Path::new(text.lines().find_map(|l| l.strip_prefix("0::/"))?);
    let plain = path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    (plain && path.file_name()? == unit).then(|| Path::new(ROOT).join(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::fake::FakeView;

    const RANGE: (u32, u32) = (165_536, 65_536);

    #[test]
    fn a_group_is_waited_for_until_its_last_process_is_gone() {
        let dir = crate::image::fixture::tmp("cgroup-events");
        std::fs::create_dir_all(&dir).expect("dir");
        let events = dir.join("cgroup.events");
        let group = Group { dir: dir.to_path_buf(), idmap: IdMap::Root { uid: (1, 1), gid: (1, 1) } };
        std::fs::write(&events, "populated 1\nfrozen 0\n").expect("write");
        assert!(!group.wait_empty(Duration::from_millis(20)));
        std::fs::write(&events, "populated 0\nfrozen 0\n").expect("write");
        assert!(group.wait_empty(Duration::ZERO));
        assert!(Group::nowhere().wait_empty(Duration::ZERO), "systemd removed it already");
    }

    fn words(argv: Vec<String>) -> String {
        argv.join(" ")
    }

    #[test]
    fn a_user_asks_their_own_systemd_and_root_the_hosts() {
        let host = FakeView::container_host();
        let root = Scope::for_host(&host).expect("root");
        assert_eq!(root, Scope::System);
        assert_eq!(
            words(root.argv("u.scope", Limits::default(), &IdMap::Root { uid: RANGE, gid: RANGE }, vec!["unshare".into()])),
            "systemd-run --scope --quiet --collect --property=Delegate=yes --unit=u.scope -- setpriv --reuid=165536 --regid=165536 --clear-groups -- unshare"
        );
        let user = Scope::for_host(&host.euid(1000)).expect("user");
        let map = IdMap::Rootless { uid: 1000, gid: 1000, sub_uid: RANGE, sub_gid: RANGE };
        assert_eq!(
            words(user.argv("u.scope", Limits::default(), &map, vec!["unshare".into()])),
            "env XDG_RUNTIME_DIR=/run/user/1000 systemd-run --user --scope --quiet --collect --property=Delegate=yes --unit=u.scope -- unshare"
        );
        let limits = Limits { memory: Some(2 << 30), cpus: Some(2) };
        let limited = words(user.argv("u.scope", limits, &map, vec!["unshare".into()]));
        assert!(limited.contains(" --property=MemoryMax=2147483648 --property=CPUQuota=200% --unit=u.scope -- "), "{limited}");
    }

    #[test]
    fn a_limit_the_host_didnt_set_is_an_error() {
        let dir = crate::image::fixture::tmp("cgroup-limits");
        std::fs::create_dir_all(&dir).expect("dir");
        let limits = Limits { memory: Some(2 << 30), cpus: Some(2) };
        assert!(Limits::default().check(&dir).is_ok(), "nothing asked for");
        assert!(limits.check(&dir).expect_err("no controller").to_string().contains("memory"));
        std::fs::write(dir.join("memory.max"), "max\n").expect("write");
        assert!(limits.check(&dir).is_err());
        std::fs::write(dir.join("memory.max"), "2147483648\n").expect("write");
        assert!(limits.check(&dir).expect_err("no cpu.max").to_string().contains("processor"));
        std::fs::write(dir.join("cpu.max"), "max 100000\n").expect("write");
        assert!(limits.check(&dir).is_err());
        std::fs::write(dir.join("cpu.max"), "200000 100000\n").expect("write");
        assert!(limits.check(&dir).is_ok());
        let odd = Limits { memory: Some((2 << 30) + 1), cpus: None };
        assert!(odd.check(&dir).is_ok(), "rounded down to a page");
        assert_eq!((processors("150000 100000"), processors("1 0"), processors("")), (None, None, None));
    }

    #[test]
    fn what_is_missing_comes_with_its_fix() {
        let e = Scope::for_host(&FakeView::container_host().euid(1001)).expect_err("no manager for this one");
        assert!(e.fix.contains("enable-linger"), "{e:?}");
        let mut host = FakeView::container_host();
        host.paths.remove("/run/systemd/system");
        assert!(Scope::for_host(&host).expect_err("no systemd").why.contains("systemd"));
    }

    #[test]
    fn only_the_scope_asked_for_is_handed_over() {
        let at = |t: &str| dir_of(t, "u.scope");
        assert_eq!(at("0::/user.slice/app.slice/u.scope\n"), Some(PathBuf::from("/sys/fs/cgroup/user.slice/app.slice/u.scope")));
        for other in ["0::/user.slice\n", "0::/\n", "0::/u.scope/child\n", "0::/../u.scope\n", "1:name=systemd:/u.scope\n", ""] {
            assert_eq!(at(other), None, "{other:?}");
        }
        assert_ne!(unit(), unit());
    }
}
