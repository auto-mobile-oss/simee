//! `relocate` of a simulator (#5613): shut down, into another device set, on any volume.
//!
//! The order of the steps, and how a killed move is finished, is `sim_core::sim_move`'s. Here is
//! what it asks for, by two paths: CoreSimulator in process (`cloneDevice:name:toSet:error:`), or
//! `simctl clone <device> <name> <set>`, `rename` and `delete`. Both make the copy refer to itself the same way.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::sim_move::{self, Note, Original, Repath, Sims};
use sim_coresim::{Context, Device};

use super::stock_settings::simctl_within;
use super::{clone_isolation, golden, simctl_found};
use crate::methods::Session;
use crate::params::{err, str_param};

/// How long `simctl` may take to copy a device: tens of gigabytes to a slow drive.
const COPY_LIMIT: Duration = Duration::from_secs(3600);
const LIMIT: Duration = Duration::from_secs(120);
/// How long CoreSimulator in this process may take to list a device `simctl` just made.
const LISTED_WITHIN: Duration = Duration::from_secs(10);
/// Room asked for beyond the copy's: file system metadata, and a device that still boots.
const MARGIN: u64 = 64 << 20;

/// The device a call names and what is known of its move.
struct Found {
    original: Original,
    note: Option<Note>,
    /// Its directory, while it is there.
    dir: Option<PathBuf>,
    to: PathBuf,
    /// The set as CoreSimulator is asked for it: none for the default one.
    set: Option<String>,
    to_set: Option<String>,
}

/// The unfinished move into `to` of the device `query` names, if there is one.
pub(crate) fn unfinished(to: &str, query: &str) -> Result<Option<Note>, String> {
    Note::find(Path::new(to), query)
}

/// `set` as [`Context::open`] takes it: the default set has no path there.
fn opened_as(set: &Path) -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    (!sim_core::device::is_default_device_set(set, home.as_deref())).then(|| set.display().to_string())
}

fn find(s: &mut Session, p: &Value) -> Result<Found, String> {
    let query = crate::params::need_str(p, "device")?.to_owned();
    let to = sim_api_core::params::device_set(&json!({"set": crate::params::need_str(p, "to")?}))?
        .ok_or("`to` is the device set's directory to move it to")?;
    let to = PathBuf::from(to);
    let to_set = opened_as(&to);
    let mut note = Note::find(&to, &query)?;
    let here = s.ios.device(&json!({"device": note.as_ref().map_or(query.as_str(), |n| &n.original.udid)}));
    let (original, dir) = match (here, &note) {
        (Ok(d), _) => {
            let info = d.info();
            let set = PathBuf::from(s.ios.ctx()?.set_path());
            note = note.filter(|n| n.original.udid.eq_ignore_ascii_case(&info.udid));
            let dir = Path::new(&d.data_path()).parent().map(Path::to_path_buf);
            (Original { udid: info.udid, name: info.name, set }, dir)
        }
        (Err(_), Some(n)) => (n.original.clone(), None),
        (Err(e), None) => return Err(e),
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if real(&original.set) == real(&to) {
        return Err(format!("{} is in {} already", original.name, to.display()));
    }
    if dir.as_ref().is_some_and(|d| real(&to).starts_with(real(d))) {
        return Err(format!("{} is inside {} itself", to.display(), original.name));
    }
    let set = opened_as(&original.set);
    Ok(Found { original, note, dir, to, set, to_set })
}

/// Why the device must stay where it is, if it must.
fn refusal(s: &mut Session, f: &Found) -> Result<(), String> {
    let Some(d) = f.dir.is_some().then(|| s.ios.device(&json!({"device": f.original.udid}))).transpose()? else { return Ok(()) };
    let name = &f.original.name;
    if !super::stock_lifecycle::is_off(&d) {
        return Err(format!("{name} is {}; shut it down before moving it", d.state().as_str()));
    }
    if golden::is_golden(&f.original.udid)? {
        return Err(format!("{name} is a golden, which simee makes again with `golden_ensure`: make it in the other set instead"));
    }
    let links = crate::links::call(s, "links", &json!({"device": f.original.udid, "platform": "ios"}))?;
    if links.as_array().is_some_and(|l| !l.is_empty()) {
        return Err(format!("{name} is linked to another device, and a link doesn't reach into another device set: `unlink` it first"));
    }
    Ok(())
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let f = find(s, p)?;
    refusal(s, &f)?;
    let o = &f.original;
    let from = o.set.join(&o.udid);
    let token = emu_avd::relocate::token(&o.udid, &from, &f.to);
    let mut r = json!({
        "device": o.name,
        "previous_udid": o.udid,
        "from": from,
        "to": f.to,
        "resumes": f.note.is_some(),
        "plan_token": token,
        "dry_run": !crate::relocate::executes(p),
        "executed": false,
    });
    let finished = f.note.as_ref().is_some_and(|n| n.copy.is_some());
    let blocked = plan(&f, finished, &mut r)?;
    if !crate::relocate::executes(p) {
        if let Some(why) = blocked {
            r["blocked"] = json!(why);
        }
        r["next"] = json!(crate::relocate::next_step(&token));
        return Ok(r);
    }
    crate::relocate::check_token(p, &token)?;
    if let Some(why) = blocked {
        return Err(why);
    }
    std::fs::create_dir_all(&f.to).map_err(|e| format!("{}: {e}", f.to.display()))?;
    let backend = str_param(p, "backend").map(str::to_owned);
    let mut done = crate::backend::run(
        "relocate",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| s.ios.ctx()?.can_clone_into().map_err(err), |s: &mut Session, ()| moved(s, &f, false, backend.as_deref())),
        (|_: &mut Session| simctl_found(), |s: &mut Session, ()| moved(s, &f, true, backend.as_deref())),
    )?;
    if let (Some(r), Some(done)) = (r.as_object_mut(), done.as_object_mut()) {
        r.append(done);
        r.insert("executed".into(), json!(true));
        r.insert("note".into(), json!(format!("simee finds it with --ios-device-set {0} (or SIMEE_IOS_DEVICE_SET={0})", f.to.display())));
    }
    Ok(r)
}

/// The sizes and the space there, into `r`; why it doesn't fit, if it doesn't.
fn plan(f: &Found, finished: bool, r: &mut Value) -> Result<Option<String>, String> {
    let (files, bytes) = f.dir.as_deref().map_or(Ok((0, 0)), sim_move::size)?;
    let like = f.dir.as_ref().map_or_else(|| f.to.clone(), |d| d.join("device.plist"));
    let can = emu_avd::relocate::abilities(&f.to, &like);
    let needs = if finished { 0 } else { MARGIN + if can.clones { 0 } else { bytes } };
    r["files"] = json!(files);
    r["bytes"] = json!(bytes);
    r["needs_bytes"] = json!(needs);
    r["clones"] = json!(can.clones);
    r["keeps_holes"] = json!(can.holes);
    let Some(free) = emu_avd::relocate::free_bytes(&f.to) else { return Ok(None) };
    r["free_bytes"] = json!(free);
    Ok((free < needs).then(|| format!("{} has {free} bytes free and the copy needs {needs}", f.to.display())))
}

fn moved(s: &mut Session, f: &Found, stock: bool, backend: Option<&str>) -> Result<Value, String> {
    let open = s.ios.opener();
    let mut host = Host { from: open(f.set.as_deref())?, to: open(f.to_set.as_deref())?, s, f, stock, backend, report: json!({}) };
    let udid = sim_move::run(&f.original, &f.to, f.note.clone(), &mut host, &|_| true)?;
    let mut r = host.report;
    r["udid"] = json!(udid);
    r["to"] = json!(f.to.join(&udid));
    Ok(r)
}

struct Host<'a> {
    s: &'a mut Session,
    f: &'a Found,
    from: Context,
    to: Context,
    stock: bool,
    backend: Option<&'a str>,
    report: Value,
}

impl Host<'_> {
    fn original_device(&self) -> Result<Option<Device>, String> {
        Ok(self.from.devices().map_err(err)?.into_iter().find(|d| d.info().udid.eq_ignore_ascii_case(&self.f.original.udid)))
    }

    fn copy(&self, udid: &str) -> Result<Device, String> {
        self.to.device(udid).map_err(err)
    }
}

/// When the device was last used, from its `device.plist`; empty for one that never was.
fn last_used(dir: &Path) -> Result<String, String> {
    let at = dir.join("device.plist");
    let bytes = std::fs::read(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    if bytes.starts_with(b"bplist00") {
        let list = sim_core::plist::binary::read(&bytes).map_err(|e| format!("{}: {e}", at.display()))?;
        return Ok(match list.get("lastUsedAt") {
            Some(sim_core::plist::binary::Plist::Date(d)) => d.to_string(),
            _ => String::new(),
        });
    }
    let list = std::str::from_utf8(&bytes).ok().and_then(sim_core::plist::xml_to_json);
    let list = list.ok_or_else(|| format!("{} isn't a property list", at.display()))?;
    Ok(list["lastUsedAt"].as_str().unwrap_or_default().to_owned())
}

impl Sims for Host<'_> {
    fn original(&mut self) -> Result<Option<String>, String> {
        let Some(d) = self.original_device()? else { return Ok(None) };
        if !super::stock_lifecycle::is_off(&d) {
            return Err(format!("{} is {}; shut it down before moving it", self.f.original.name, d.state().as_str()));
        }
        last_used(Path::new(&d.data_path()).parent().unwrap_or(Path::new("/"))).map(Some)
    }

    fn copies(&mut self, name: &str) -> Result<Vec<String>, String> {
        Ok(self.to.devices().map_err(err)?.iter().map(Device::info).filter(|i| i.name == name).map(|i| i.udid).collect())
    }

    fn has_copy(&mut self, udid: &str) -> Result<bool, String> {
        Ok(self.to.devices().map_err(err)?.iter().any(|d| d.info().udid.eq_ignore_ascii_case(udid)))
    }

    fn clone_as(&mut self, name: &str) -> Result<String, String> {
        let d = self.original_device()?.ok_or("the device is gone")?;
        if !self.stock {
            return Ok(self.from.clone_device_into(&d, name, &self.to).map_err(err)?.info().udid);
        }
        let to = self.to.set_path();
        let printed = simctl_within(&d, "clone", &[Some("clone"), None, Some(name), Some(&to)], COPY_LIMIT)?;
        let udid = printed.lines().map(str::trim).rfind(|l| sim_core::device::is_udid(l));
        let udid = udid.ok_or_else(|| format!("simctl named no new device: {}", printed.trim()))?;
        let deadline = Instant::now() + LISTED_WITHIN;
        while !self.has_copy(udid)? {
            if Instant::now() >= deadline {
                return Err(format!("simctl made {udid}, which CoreSimulator doesn't list"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(udid.to_owned())
    }

    fn adopt(&mut self, copy: &str) -> Result<(), String> {
        let d = self.original_device()?.ok_or("the device is gone")?;
        let made = self.copy(copy)?;
        let (old, new) = (PathBuf::from(d.data_path()), PathBuf::from(made.data_path()));
        sim_move::same_tree(&old, &new, &|a, b| emu_avd::relocate::same_bytes(a, b).map_err(|e| e.to_string()))?;
        self.report["relocated"] = clone_isolation::relocate(&self.f.original.udid, &made)?;
        // The UDID in every path is the copy's now; the set before it is still the old one.
        let udid = made.info().udid;
        let set = old.parent().and_then(Path::parent).ok_or("the device has no set")?;
        let home = new.parent().ok_or("the copy has no directory")?;
        let repath = Repath::new(&set.join(udid).display().to_string(), &home.display().to_string())?;
        let done = repath.apply(&new, &|rel| sim_bundle::ios::rebuilt_on_boot(rel).is_some())?;
        self.report["repathed"] = json!({"files": done.files, "links": done.links, "dropped": done.dropped, "left": done.left});
        Ok(())
    }

    fn rename(&mut self, copy: &str, name: &str) -> Result<(), String> {
        let d = self.copy(copy)?;
        if d.info().name == name {
            return Ok(());
        }
        match self.stock {
            true => simctl_within(&d, "rename", &[Some("rename"), None, Some(name)], LIMIT).map(drop),
            false => self.to.rename(&d, name).map_err(err),
        }
    }

    fn delete_copy(&mut self, copy: &str) -> Result<(), String> {
        let d = self.copy(copy)?;
        match self.stock {
            true => simctl_within(&d, "delete", &[Some("delete"), None], LIMIT).map(drop),
            false => self.to.delete(&d).map_err(err),
        }
    }

    /// As `delete` does it, with what simee kept for the device.
    fn delete_original(&mut self) -> Result<(), String> {
        let set = Ok(self.f.set.clone());
        let before = self.s.ios.set();
        self.s.ios.use_set(set);
        let backend = if self.stock { "stock" } else { self.backend.unwrap_or("native") };
        let done =
            crate::methods::dispatch(self.s, "delete", &json!({"device": self.f.original.udid, "platform": "ios", "backend": backend}));
        self.s.ios.use_set(before);
        done.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::plist::binary::{Plist, write};

    #[test]
    fn the_last_use_is_read_from_either_format() {
        let s = sim_core::scratch::Scratch::new("ios-relocate-used");
        let at = s.join("device.plist");
        std::fs::write(
            &at,
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>lastUsedAt</key><date>2026-12-28T18:15:45Z</date></dict></plist>",
        )
        .expect("write");
        assert_eq!(last_used(s.path()).as_deref(), Ok("2026-12-28T18:15:45Z"));
        std::fs::write(&at, write(&Plist::Dict(vec![("lastUsedAt".into(), Plist::Date(5.5))])).expect("plist")).expect("write");
        assert_eq!(last_used(s.path()).as_deref(), Ok("5.5"));
        std::fs::write(&at, write(&Plist::Dict(vec![])).expect("plist")).expect("write");
        assert_eq!(last_used(s.path()).as_deref(), Ok(""));
        std::fs::write(&at, "no list").expect("write");
        assert!(last_used(s.path()).is_err());
    }
}
