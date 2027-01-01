//! Makes a boot image ([`crate::image`]) for the framework a run uses. What it holds comes from a recording: a run of
//! `Sample.kt`, a screen of simee's own, in the sandbox, in which ART writes down which of the framework's classes and
//! methods it used. Nothing recorded elsewhere would fit, since it names the dex files of this very framework by their
//! checksums, and nothing of an app's goes in.

use std::ffi::OsStr;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sim_core::axml_edit::{ANDROID, Attr, Node, Value};
use sim_core::host_app::Step;
use sim_core::host_art;
use sim_core::host_test::Ending;

use crate::app::{self, DEX, Host, Limits, More};
use crate::image::{self, Made, Store};
use crate::launch::{self, Leftovers};
use crate::{Error, Result, mapped};

/// The sample's package, whose activity is in [`DEX`] with the rest of the program.
const PACKAGE: &str = "simee.sample";
const ACTIVITY: &str = "simee.host.Sample";
/// How long each part gets: the recording takes about 6 s, the compiler 2 s.
const TIMEOUT: Duration = Duration::from_secs(120);
/// How often the sample runs for one whole recording.
const RECORDINGS: usize = 3;
/// The most a table of the system's fonts may take: it has 0.7 MB.
const FONT_TABLE: u64 = 16 << 20;

/// `android:<name>`, a number (`0x10`) or a boolean (`0x12`).
fn typed(name: &str, id: u32, kind: u8, data: u32) -> Attr {
    Attr { namespace: Some(ANDROID.into()), name: name.into(), id: Some(id), raw: None, value: Value::Typed { kind, data } }
}

fn manifest() -> Vec<u8> {
    let start = |name: &str, attrs: Vec<Attr>| Node::Start { line: 1, namespace: None, name: name.into(), attrs };
    let end = |name: &str| Node::End { line: 1, namespace: None, name: name.into() };
    let scope = |start| Node::Namespace { start, line: 1, prefix: Some("android".into()), uri: ANDROID.into() };
    let named = |n: &str| Attr::android("name", 0x0101_0003, n);
    let package = Attr { namespace: None, name: "package".into(), id: None, raw: Some(PACKAGE.into()), value: Value::Text(PACKAGE.into()) };
    sim_core::axml_edit::write(&[
        scope(true),
        start("manifest", vec![typed("versionCode", 0x0101_021b, 0x10, 1), package]),
        start("uses-sdk", vec![typed("minSdkVersion", 0x0101_020c, 0x10, 26), typed("targetSdkVersion", 0x0101_0270, 0x10, 36)]),
        end("uses-sdk"),
        start("application", vec![Attr::android("label", 0x0101_0001, "Sample")]),
        start("activity", vec![named(ACTIVITY), typed("exported", 0x0101_0010, 0x12, u32::MAX)]),
        end("activity"),
        end("application"),
        end("manifest"),
        scope(false),
    ])
}

/// The sample as an APK.
fn apk() -> Result<Vec<u8>> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("the sample app: {e}"));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [("AndroidManifest.xml", manifest().as_slice()), ("classes.dex", DEX)] {
        zip.start_file(name, mapped::stored()).map_err(bad)?;
        zip.write_all(bytes).map_err(|e| bad(e.into()))?;
    }
    Ok(zip.finish().map_err(bad)?.into_inner())
}

/// Whether this runtime can make one: it has the compiler.
pub fn can_make(host: &Host<'_>) -> bool {
    host.runtime.root().join(host_art::COMPILER).is_file()
}

/// The image a run on `host` starts from, if one is there and whole.
pub fn find(host: &Host<'_>, store: &Store) -> Result<Option<image::Image>> {
    Ok(store.find(&app::image_key(host)?))
}

/// Makes the image for `host` in `store`, as [`Store::make`] says. It takes about 8 s, most of it waiting for ART to
/// write the recording, and works in `work`. `session` is what [`image::session`] says.
pub fn make(host: &Host<'_>, stubs: &Path, store: &Store, session: &str, work: &Path) -> Result<Made> {
    if !can_make(host) {
        return Ok(Made::Skipped(format!("the runtime has no {}", host_art::COMPILER)));
    }
    let key = app::image_key(host)?;
    store.make(&key, session, host.canceled, &|to| {
        let (profile, fonts) = recorded(&|| record(host, stubs, work))?;
        let table = to.join(image::under(host.runtime.build().isa, image::FONTS));
        std::fs::copy(&fonts, &table).map_err(Error::io(&table))?;
        compile(host, &profile, to, work)
    })
}

/// A whole recording. ART empties the file and writes it again now and then, in place, and the sample may end meanwhile:
/// that says nothing about the next one, so it is [`Error::Killed`], which [`Store::make`] doesn't take for a failure.
fn recorded(record: &dyn Fn() -> Result<(PathBuf, PathBuf)>) -> Result<(PathBuf, PathBuf)> {
    for _ in 0..RECORDINGS {
        let (profile, fonts) = record()?;
        if whole(&std::fs::read(&profile).map_err(Error::io(&profile))?) {
            return Ok((profile, fonts));
        }
    }
    Err(Error::Killed(format!("the recording was cut short {RECORDINGS} times")))
}

/// Whether ART wrote all of a profile: the header, which comes last, and as many bytes as its sections say
/// (`libprofile/profile/profile_compilation_info.cc`).
fn whole(profile: &[u8]) -> bool {
    let number = |at: usize| profile.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let end = |section: usize| Some(u64::from(number(16 + 16 * section)?) + u64::from(number(20 + 16 * section)?));
    let Some(sections @ 1..=16) = number(8) else { return false };
    let ends: Option<Vec<u64>> = (0..sections as usize).map(end).collect();
    profile.starts_with(b"pro\0") && ends.is_some_and(|e| e.into_iter().max() == Some(profile.len() as u64))
}

/// Runs the sample and gives the file with what it used, and the one with the system's fonts.
fn record(host: &Host<'_>, stubs: &Path, work: &Path) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(work).map_err(Error::io(work))?;
    let put = |name: &str, bytes: &[u8]| {
        let path = work.join(name);
        std::fs::write(&path, bytes).map_err(Error::io(&path)).map(|()| path)
    };
    let (sample, profile) = (put("sample.apk", &apk()?)?, put("boot.prof", b"")?);
    // The finger stays down for as long as ART may need to write.
    let steps = [
        Step::Swipe { from: (540.0, 1800.0), to: (540.0, 600.0), ms: 400 },
        Step::Swipe { from: (540.0, 1200.0), to: (540.0, 1200.0), ms: 3000 },
    ];
    let options = host_art::record_profile(&profile);
    let fonts = work.join("fonts.map");
    let request = app::Request {
        // Recorded without an image: a method that one has compiled isn't written down.
        host: Host { image: None, ..*host },
        stubs,
        work,
        apk: &sample,
        activity: Some(ACTIVITY),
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
    let out = app::run_with(&request, &More { options: &options, fonts_to: Some(&fonts), ..More::default() })?;
    if out.ending != Ending::Completed {
        let said = String::from_utf8_lossy(&out.output);
        return Err(Error::Setup(format!("nothing was recorded: {:?}: {}{}", out.ending, out.results.trim(), said.trim())));
    }
    let table = std::fs::symlink_metadata(&fonts).map_err(Error::io(&fonts))?;
    if !table.is_file() || !(1..=FONT_TABLE).contains(&table.len()) {
        return Err(Error::Setup(format!("the system's fonts were written as {} bytes", table.len())));
    }
    Ok((profile, fonts))
}

/// Compiles the framework's code `profile` names.
fn compile(host: &Host<'_>, profile: &Path, to: &Path, work: &Path) -> Result<()> {
    let data = work.join("compiler");
    std::fs::create_dir_all(&data).map_err(Error::io(&data))?;
    let launch = host_art::compile_image(&host_art::Image {
        runtime: host.runtime.root(),
        build: host.runtime.build(),
        boot_dir: host.runtime.boot_dir(),
        framework: Some(host.framework),
        data_dir: &data,
        profile,
        to,
        address: host_art::image_address(image::random()?),
    });
    let mut command = Command::new(launch.program);
    command.args(&launch.args).envs(launch.env).current_dir(work);
    run_compiler(&command, host.canceled)
}

/// Runs the runtime's compiler at low priority, with nothing of this process's environment.
pub(crate) fn run_compiler(compiler: &Command, canceled: &(dyn Fn() -> bool + Sync)) -> Result<()> {
    let mut command = Command::new("/usr/bin/nice");
    command.args([OsStr::new("-n"), OsStr::new("15"), compiler.get_program()]).args(compiler.get_args());
    command.env_clear().envs(compiler.get_envs().filter_map(|(k, v)| Some((k, v?))));
    // Errors, not only fatal ones: what a failed compile says is the message of its error.
    command.env("ANDROID_LOG_TAGS", "*:e");
    command.current_dir(compiler.get_current_dir().unwrap_or(Path::new("/")));
    let seen = launch::supervise(&mut command, Leftovers::Kill, TIMEOUT, 16 << 10, &|_| {}, canceled)?;
    match seen.ending {
        Ending::Completed => return Ok(()),
        // SIGKILL and SIGTERM: someone, or the system when memory is short. It never sends itself one.
        Ending::Crashed { signal: 9 | 15 } => return Err(Error::Killed("the compiler was killed".into())),
        _ => {}
    }
    Err(Error::Setup(format!("the compiler ended with {:?}: {}", seen.ending, String::from_utf8_lossy(&seen.output).trim())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A profile of two sections, as ART lays it out.
    fn profile() -> Vec<u8> {
        let mut p = b"pro\x00016\0".to_vec();
        for n in [2_u32, 0, 44, 6, 0, 1, 50, 10, 30] {
            p.extend(n.to_le_bytes());
        }
        p.resize(60, 7);
        p
    }

    #[test]
    fn a_recording_that_was_cut_short_is_made_again() {
        let good = profile();
        assert!(whole(&good));
        // The header is written last: until then there are zeros.
        let mut headless = good.clone();
        headless[..12].fill(0);
        for cut in [&[][..], &good[..4], &good[..30], &good[..59], &headless] {
            assert!(!whole(cut), "{cut:?}");
        }
        let dir = sim_core::scratch::Scratch::new("boot-profile");
        let (path, fonts) = (dir.join("boot.prof"), dir.join("fonts.map"));
        let runs = std::cell::Cell::new(0);
        let run = |bad: usize| {
            runs.set(0);
            recorded(&|| {
                runs.set(runs.get() + 1);
                std::fs::write(&path, if runs.get() > bad { &good[..] } else { &headless }).expect("written");
                Ok((path.clone(), fonts.clone()))
            })
        };
        assert!(run(0).is_ok() && runs.get() == 1);
        assert!(run(2).is_ok() && runs.get() == 3);
        assert!(matches!(run(3), Err(Error::Killed(_))) && runs.get() == 3);
    }

    #[test]
    fn the_sample_is_an_app_with_one_screen() {
        let apk = apk().expect("an APK");
        let size = apk.len() as u64;
        let read = sim_core::apk_check::read("sample.apk", &mut Cursor::new(apk), size).expect("read");
        let manifest = read.manifest.expect("a manifest");
        assert_eq!((manifest.package.as_str(), manifest.version_code), (PACKAGE, 1));
        assert!(DEX.windows(ACTIVITY.len()).any(|w| w == b"simee/host/Sample"), "its code is in the program's dex");
    }
}
