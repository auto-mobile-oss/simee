//! An app's own compiled code (#5729), for apps that share theirs: every prototype is stamped from one of simee's templates,
//! so its dex files are the template's, and one compilation serves them all. ART takes compiled code for any APK whose
//! dex files have the checksums it was compiled from, over the boot image it was compiled over.
//!
//! What goes in comes from a recording, as a boot image's does ([`crate::boot_profile`]): a run, in the sandbox, of an app
//! that only simee writes. A caller never has another's app compiled here, since each later run executes the result. It is
//! kept as boot images are ([`crate::image`]), and like one it is only for speed.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};
use sim_core::host_app::Step;
use sim_core::host_art;
use sim_core::host_test::Ending;

use crate::app::{self, BASE, Host, Limits, More};
use crate::image::{self, Made, Store};
use crate::{Error, Result, boot_profile, mapped};

/// What there is of one, under its folder: named for the APK as a run has it ([`BASE`]).
const FILES: [&str; 2] = ["base.odex", "base.vdex"];
/// How long the recording gets, which takes about 6 s.
const TIMEOUT: Duration = Duration::from_secs(120);

/// The store at `dir`, for code of the instruction set `isa` (`sim_core::host_art::Build::isa`).
pub fn store(dir: impl Into<PathBuf>, isa: &'static str) -> Result<Store> {
    Store::of(dir, isa, &FILES)
}

/// What `apk`'s code is known by: its dex files' names, checksums and sizes. None for a directory of APKs, and for one
/// without code.
pub fn dexes(apk: &Path) -> Result<Option<String>> {
    if apk.is_dir() {
        return Ok(None);
    }
    let mut zip = mapped::open(apk)?;
    let mut found = Vec::new();
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(|e| Error::Setup(format!("{}: {e}", apk.display())))?;
        if let Ok(name) = entry.name()
            && name.ends_with(".dex")
        {
            found.push(format!("{name} {:08x} {}", entry.crc32(), entry.size()));
        }
    }
    found.sort();
    Ok(Some(found.join("\n")).filter(|f| !f.is_empty()))
}

/// What names the code of `dexes` for `host`: the boot image a run starts from, which has a name of its own, and them.
/// None without an image.
fn key(host: &Host<'_>, dexes: &str) -> Option<String> {
    let image = host.image?.parent()?.file_name()?;
    let hash = Sha256::new().chain_update(image.as_encoded_bytes()).chain_update([0]).chain_update(dexes).finalize();
    Some(hash.iter().take(16).fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// The compiled code of `dexes` for a run on `host`, if it is there and whole: [`app::Request::code`].
pub fn find(host: &Host<'_>, store: &Store, dexes: &str) -> Option<PathBuf> {
    Some(store.find(&key(host, dexes)?)?.location.parent()?.to_owned())
}

/// Compiles the code of `dexes` into `store`, as [`Store::make`] says. `sample` gives an APK with them that shows what a
/// start needs. It takes about 7 s, most of it waiting for ART to write the recording, and works in `work`.
pub fn make(host: &Host<'_>, stubs: &Path, store: &Store, dexes: &str, sample: &dyn Fn() -> Result<Vec<u8>>, work: &Path) -> Result<Made> {
    let (Some(key), true) = (key(host, dexes), boot_profile::can_make(host)) else {
        return Ok(Made::Skipped("there is no boot image to compile it over".into()));
    };
    store.make(&key, "", host.canceled, &|to| {
        let apk = put(&sample()?, dexes, work, host.canceled)?;
        let profile = record(host, stubs, &apk, work)?;
        compile(host, &apk, &profile, to, work)
    })
}

/// The sample as a run has it.
fn put(bytes: &[u8], wanted: &str, work: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let dir = work.join("app");
    std::fs::create_dir_all(&dir).map_err(Error::io(&dir))?;
    let (sample, apk) = (work.join("sample.apk"), dir.join(BASE));
    std::fs::write(&sample, bytes).map_err(Error::io(&sample))?;
    let copy = mapped::app(&sample, work, canceled)?;
    std::fs::rename(&copy, &apk).map_err(Error::io(&apk))?;
    if dexes(&apk)?.as_deref() != Some(wanted) {
        return Err(Error::Setup("the sample has other code than the app".into()));
    }
    Ok(apk)
}

/// Runs the sample and gives the file with what it used of its own code.
fn record(host: &Host<'_>, stubs: &Path, apk: &Path, work: &Path) -> Result<PathBuf> {
    let profile = work.join("app.prof");
    std::fs::write(&profile, b"").map_err(Error::io(&profile))?;
    // The finger stays down for as long as ART may need to write.
    let steps = [
        Step::Swipe { from: (540.0, 1000.0), to: (540.0, 300.0), ms: 400 },
        Step::Swipe { from: (540.0, 700.0), to: (540.0, 700.0), ms: 3000 },
    ];
    let request = app::Request {
        host: *host,
        stubs,
        work,
        apk,
        activity: None,
        steps: &steps,
        grant: &[],
        animations: true,
        online: None,
        shape: None,
        dns: None,
        live: None,
        frames: None,
        strict: None,
        code: None,
        limits: Limits { timeout: TIMEOUT, output: 16 << 10, on_start: &|_| {} },
    };
    let out = app::run_with(&request, &More { options: &host_art::record_app_profile(&profile), record_app: true, ..More::default() })?;
    let size = std::fs::metadata(&profile).map_err(Error::io(&profile))?.len();
    if out.ending != Ending::Completed || size == 0 {
        let said = String::from_utf8_lossy(&out.output);
        return Err(Error::Setup(format!("nothing was recorded: {:?}: {}{}", out.ending, out.results.trim(), said.trim())));
    }
    Ok(profile)
}

/// Compiles what `profile` names of `apk`'s code into `to`.
fn compile(host: &Host<'_>, apk: &Path, profile: &Path, to: &Path, work: &Path) -> Result<()> {
    let (data, out) = (work.join("compiler"), work.join("compiled"));
    for dir in [&data, &out] {
        std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    }
    let launch = host.image.and_then(|image| {
        host_art::compile_app(&host_art::AppCode {
            runtime: host.runtime.root(),
            build: host.runtime.build(),
            boot_dir: host.runtime.boot_dir(),
            framework: Some(host.framework),
            image,
            data_dir: &data,
            apk,
            profile,
            to: &out,
        })
    });
    let launch = launch.ok_or_else(|| Error::Setup("no boot image".into()))?;
    let mut command = Command::new(&launch.program);
    command.args(&launch.args).envs(launch.env).current_dir(work);
    // The recording is what a run left, so what reads it gets no more than that run had.
    if let Some(sandbox) = host.sandbox {
        command = sandbox.confine(&command, work, &app::reads(host), host.canceled)?;
    }
    boot_profile::run_compiler(&command, host.canceled)?;
    for file in FILES {
        let (from, to) = (out.join(file), to.join(image::under(host.runtime.build().isa, file)));
        std::fs::copy(&from, &to).map_err(Error::io(&from))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "app_code_tests.rs"]
mod tests;
