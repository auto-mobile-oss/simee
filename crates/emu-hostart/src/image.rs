//! Boot images made on this machine (#5702): the framework's compiled code and its objects as they are after setup, which
//! ART maps instead of making them again at each start. An image is compiled code that every later run executes, so its
//! folder is this user's alone, and one is used only when each file is still what was written, by owner, mode and SHA-256.
//!
//! An image is for speed: without one, a run starts as before. So nothing here is worth waiting for or trying twice.
//! [`Store::find`] answers with a whole image or none, and [`Store::make`] makes one unless another process is, it failed
//! before, or the disk is nearly full.

use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Error, Result, lock};

/// What an image consists of, in the folder of its instruction set (`sim_core::host_art::Build::isa`), which ART adds to the location it is given.
pub const FILES: [&str; 4] = ["boot.art", "boot.oat", "boot.vdex", FONTS];
/// The system's fonts as the runner reads them (`SimeeRunner.readFonts`), which a run would else build at its start.
pub const FONTS: &str = "fonts.map";

/// `name` in the folder of `isa`.
pub fn under(isa: &str, name: &str) -> String {
    format!("{isa}/{name}")
}
const LOCATION: &str = "boot.art";
/// Written last, so that a folder without it is no image.
const MANIFEST: &str = "image.json";
/// The most of one file, and of a manifest: an image takes 18 MB in all.
const LARGEST: u64 = 512 << 20;
const MANIFEST_SIZE: u64 = 64 << 10;
/// The images kept: a process may be about to start from the last one, and an SDK can have several system images.
const KEPT: usize = 4;
/// How often making one may be cut short (a restart, a killed process) before nobody tries again.
const TRIES: usize = 3;
/// What has to be free on the disk, several times an image.
const FREE: u64 = 256 << 20;

/// Where this user's images are, or what else is compiled here and consists of `files`.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    /// The instruction set's folder in each image.
    isa: &'static str,
    /// What an image consists of, each as `<isa>/<name>`.
    files: Vec<String>,
}

/// An image that is whole and unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// What `-Ximage:` gets.
    pub location: PathBuf,
    /// The `session` it was made in ([`Store::make`]).
    pub session: String,
}

/// What came of [`Store::make`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Made {
    Image(Image),
    /// Another process is making one.
    Busy,
    /// Not tried, with the reason.
    Skipped(String),
}

fn sha256(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?.take(LARGEST);
    let (mut hash, mut size, mut room) = (Sha256::new(), 0, vec![0; 1 << 20]);
    loop {
        match file.read(&mut room)? {
            0 => return Ok((size, hash.finalize().iter().map(|b| format!("{b:02x}")).collect())),
            n => {
                hash.update(&room[..n]);
                size += n as u64;
            }
        }
    }
}

/// Whether only this user can change what is at `path`: theirs, no link, and nobody else may write.
fn own(path: &Path, directory: bool) -> bool {
    let me = rustix::process::geteuid().as_raw();
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        let kind = if directory { m.is_dir() } else { m.is_file() && m.nlink() == 1 };
        kind && m.uid() == me && m.mode() & 0o022 == 0
    })
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Store {
    /// The store at `dir`, made if missing for this user alone. An error where others may write in it.
    pub fn at(dir: impl Into<PathBuf>, isa: &'static str) -> Result<Store> {
        Store::of(dir, isa, &FILES)
    }

    /// [`Store::at`], for what consists of `files`, each in the folder of `isa` ([`crate::app_code`]).
    pub fn of(dir: impl Into<PathBuf>, isa: &'static str, files: &[&str]) -> Result<Store> {
        let dir = dir.into();
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(Error::io(&dir))?;
        if !own(&dir, true) {
            return Err(Error::Setup(format!("{} isn't this user's alone, so no compiled code is kept there", dir.display())));
        }
        Ok(Store { dir, isa, files: files.iter().map(|f| under(isa, f)).collect() })
    }

    /// The images of `key`, the newest first, whole or not.
    fn all(&self, key: Option<&str>) -> Vec<PathBuf> {
        let mut found: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let of = name.to_str().and_then(|n| n.split_once('-')).filter(|(k, _)| is_name(k));
                of.is_some_and(|(k, _)| key.is_none_or(|key| key == k))
            })
            .filter_map(|e| Some((e.path().join(MANIFEST).symlink_metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        found.sort_by(|a, b| b.cmp(a));
        found.into_iter().map(|(_, path)| path).collect()
    }

    /// The newest image of `key` that is as it was made.
    pub fn find(&self, key: &str) -> Option<Image> {
        self.all(Some(key)).iter().find_map(|dir| check(dir, key, self.isa, &self.files))
    }

    /// Makes an image of `key` with `compile`, which writes [`FILES`] (in the folder of its instruction set) into the folder it is given. `session` is kept
    /// with it: the caller makes a new one, at a new address, when it changes.
    ///
    /// It is never waited for: with another process at it, the answer is [`Made::Busy`]. After a failure, or `TRIES`
    /// that were cut short, `key` isn't tried again. It is after a caller gave up (`canceled`) or the disk filled up,
    /// which say nothing about the image.
    pub fn make(&self, key: &str, session: &str, canceled: &dyn Fn() -> bool, compile: &dyn Fn(&Path) -> Result<()>) -> Result<Made> {
        self.make_with(key, session, &|| free(&self.dir), canceled, compile)
    }

    fn make_with(
        &self,
        key: &str,
        session: &str,
        free: &dyn Fn() -> u64,
        canceled: &dyn Fn() -> bool,
        compile: &dyn Fn(&Path) -> Result<()>,
    ) -> Result<Made> {
        if !is_name(key) {
            return Err(Error::Setup(format!("{key:?} can't name a boot image")));
        }
        let Some(_lock) = lock::try_take(&self.dir.join(".lock"))? else { return Ok(Made::Busy) };
        // Made while this process came here.
        if let Some(image) = self.find(key).filter(|i| i.session == session) {
            return Ok(Made::Image(image));
        }
        // Nobody else has the lock, so these are of processes that ended.
        self.each(".making-", |path| drop(std::fs::remove_dir_all(path)));
        let failed = self.dir.join(format!(".failed-{key}"));
        if let Ok(why) = std::fs::read_to_string(&failed) {
            return Ok(Made::Skipped(format!("it failed before: {}", why.trim())));
        }
        let tried = self.dir.join(format!(".tried-{key}"));
        let tries = std::fs::read(&tried).map_or(0, |t| t.len());
        if tries >= TRIES {
            return Ok(Made::Skipped(format!("it was cut short {tries} times")));
        }
        let room = free();
        if room < FREE {
            return Ok(Made::Skipped(format!("{} MB are free on its disk, and it needs {}", room >> 20, FREE >> 20)));
        }
        std::fs::write(&tried, vec![b'.'; tries + 1]).map_err(Error::io(&tried))?;
        let made = self.compile(key, session, compile);
        // Counts as one that was cut short, like one whose simee was killed with it.
        let killed = matches!(made, Err(Error::Killed(_)));
        if let Err(e) = &made
            && !killed
            && !canceled()
            && free() >= FREE
        {
            // For as long as this key is: its runtime and its framework don't change.
            let _ = std::fs::write(&failed, e.to_string());
        }
        self.each(".making-", |path| drop(std::fs::remove_dir_all(path)));
        if !killed {
            let _ = std::fs::remove_file(&tried);
        }
        let image = made?;
        // Changed since they were made: no run uses them.
        self.each(&format!("{key}-"), |dir| {
            if check(dir, key, self.isa, &self.files).is_none() {
                let _ = std::fs::remove_dir_all(dir);
            }
        });
        for old in self.all(None).iter().skip(KEPT) {
            let _ = std::fs::remove_dir_all(old);
        }
        Ok(Made::Image(image))
    }

    /// Makes one under another name, and gives it its own once it is whole.
    fn compile(&self, key: &str, session: &str, compile: &dyn Fn(&Path) -> Result<()>) -> Result<Image> {
        let id = format!("{key}-{:016x}", random()?);
        let part = self.dir.join(format!(".making-{id}"));
        let inner = part.join(self.isa);
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&inner).map_err(Error::io(&inner))?;
        compile(&part)?;
        let mut files = Vec::new();
        for name in &self.files {
            let path = part.join(name);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).map_err(Error::io(&path))?;
            let (size, sha256) = sha256(&path).map_err(Error::io(&path))?;
            files.push(json!({"name": name, "size": size, "sha256": sha256}));
        }
        let manifest = part.join(MANIFEST);
        let text = json!({"version": 1, "key": key, "session": session, "files": files}).to_string();
        std::fs::write(&manifest, text).map_err(Error::io(&manifest))?;
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o400)).map_err(Error::io(&manifest))?;
        let out = self.dir.join(id);
        std::fs::rename(&part, &out).map_err(Error::io(&out))?;
        check(&out, key, self.isa, &self.files).ok_or_else(|| Error::Setup("the compiled code isn't as it was written".into()))
    }

    fn each(&self, prefix: &str, f: impl Fn(&Path)) {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.file_name().to_str().is_some_and(|n| n.starts_with(prefix)) {
                f(&e.path());
            }
        }
    }
}

/// The image in `dir`, when each of its files is this user's and what the manifest says.
fn check(dir: &Path, key: &str, isa: &str, parts: &[String]) -> Option<Image> {
    let manifest = dir.join(MANIFEST);
    if !(own(dir, true) && own(&dir.join(isa), true) && own(&manifest, false)) {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(&manifest).ok()?.take(MANIFEST_SIZE).read_to_string(&mut text).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v["version"] != 1 || v["key"] != key {
        return None;
    }
    let files = v["files"].as_array()?;
    let same = &|name: &str| {
        let path = dir.join(name);
        let said = files.iter().find(|f| f["name"] == name);
        own(&path, false) && said.is_some_and(|f| sha256(&path).is_ok_and(|(size, sha)| f["size"] == size && f["sha256"] == sha.as_str()))
    };
    // Every start waits for this, so the files are read at once.
    let whole = std::thread::scope(|s| {
        let each: Vec<_> = parts.iter().map(|name| s.spawn(move || same(name))).collect();
        each.into_iter().all(|one| one.join().unwrap_or(false))
    });
    whole.then(|| Some(Image { location: dir.join(LOCATION), session: v["session"].as_str()?.to_owned() }))?
}

/// What this user may still write on the disk of `dir`; all there is where the system doesn't say.
fn free(dir: &Path) -> u64 {
    rustix::fs::statvfs(dir).map_or(u64::MAX, |s| s.f_bavail.saturating_mul(s.f_frsize))
}

/// What changes when this host starts again, and only then: an image made before is given a new address after it, as
/// macOS does with its own shared libraries.
pub fn session() -> Option<String> {
    let mut command = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("/usr/sbin/sysctl");
        c.args(["-n", "kern.bootsessionuuid"]);
        c
    } else {
        let mut c = std::process::Command::new("/bin/cat");
        c.arg("/proc/sys/kernel/random/boot_id");
        c
    };
    let said = String::from_utf8(command.output().ok()?.stdout).ok()?;
    Some(said.trim().to_owned()).filter(|s| s.len() == 36)
}

/// A number nobody can guess, for a name or an address.
pub fn random() -> Result<u64> {
    let path = Path::new("/dev/urandom");
    let mut bytes = [0; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut bytes)).map_err(Error::io(path))?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
