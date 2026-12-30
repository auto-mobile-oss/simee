//! `doctor {recommend: true}` (#6174): reads the facts [`emu_avd::recommend`] judges, and nothing else. The host's hypervisor is asked
//! by the `emu` a boot would run (`-accel-check`), so the answer is the boot's own; the rest are files, `ldd` and admission's
//! prediction. Nothing is changed and nothing touches the network.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use emu_avd::Avd;
use emu_avd::pick::{self, Drivers};
use emu_avd::recommend::{Facts, Fit, Image, OVERRIDES, Place, Renderer, Source, recommend};
use serde_json::Value;
use sim_core::android_pins::{self, Pinned};
use sim_core::form_factor::FormFactor;
use sim_core::host_class::HostClass;
use sim_core::platform::Platform;
use sim_core::support::Kvm;
use sim_host::admission::{Item, Profile};

use crate::bounded;
use crate::methods::Session;

/// How many phones admission is asked about.
const ASKED: usize = 64;

/// What `doctor` has read already.
pub(crate) struct Known<'a> {
    pub sdk: Option<&'a Path>,
    pub images: &'a [sim_core::doctor::Image],
    /// The `emu` a boot runs.
    pub emu: Option<&'a Path>,
    pub kvm: Option<Kvm>,
    pub whpx: Option<&'a sim_core::whpx::Report>,
    pub cpus: Option<u32>,
    /// The project's pins for this class.
    pub pinned: Option<Pinned>,
}

/// The pins of `doctor {project_file}`. Without one there are none: a project at the server's directory isn't the caller's.
pub(crate) fn pinned(p: &Value) -> Result<Option<Pinned>, String> {
    project_file(p)?.map_or(Ok(None), |file| android_pins::read(&file, HostClass::HOST))
}

/// `project_file`: an absolute path, since the server's directory isn't the caller's.
fn project_file(p: &Value) -> Result<Option<PathBuf>, String> {
    let file = match p.get("project_file") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => PathBuf::from(v.as_str().ok_or("project_file must be a path")?),
    };
    if file.is_absolute() { Ok(Some(file)) } else { Err(format!("project_file must be an absolute path, not `{}`", file.display())) }
}

/// What `boot` and `boot_many` do with `project_file`.
#[derive(Default)]
pub(crate) struct Project {
    /// Added to `emu`'s command line.
    pub flags: Vec<String>,
    /// The file, where it pins something for this class of host: what the result names.
    pub pinned_in: Option<String>,
}

/// The [`Project`] of a call. The file is read here first: a mistake in it is this call's error, before anything starts.
pub(crate) fn project(p: &Value) -> Result<Project, String> {
    let Some(file) = project_file(p)? else { return Ok(Project::default()) };
    let pins = android_pins::read(&file, HostClass::HOST)?.is_some_and(|p| p.pins != Default::default());
    let file = file.into_os_string().into_string().map_err(|f| format!("project_file isn't text: {}", f.display()))?;
    Ok(Project { flags: vec!["-project-file".to_owned(), file.clone()], pinned_in: pins.then_some(file) })
}

/// The `recommended` block for this host.
pub(crate) fn here(s: &Session, known: &Known) -> Result<Value, String> {
    serde_json::to_value(recommend(&facts(s, known))).map_err(|e| e.to_string())
}

fn facts(s: &Session, known: &Known) -> Facts {
    let class = HostClass::HOST;
    let asked = |accel: Option<&str>| known.emu.filter(|_| class.boots_guests()).and_then(|emu| accel_check(emu, accel));
    let x86_linux = class == HostClass::LinuxX86_64;
    Facts {
        class,
        place: place(Path::new("/"), std::env::var_os("container").is_some_and(|v| !v.is_empty())),
        display: !class.is_linux() || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty())),
        cpus: known.cpus,
        hypervisor: asked(x86_linux.then_some("on")),
        own_cpu: if x86_linux { asked(Some("off")) } else { None },
        kvm: known.kvm,
        whpx: known.whpx.map(|r| r.reason.clone()),
        renderer: renderer(known.sdk),
        udmabuf: std::fs::OpenOptions::new().read(true).write(true).open("/dev/udmabuf").map(drop).map_err(|e| e.to_string()),
        thp: std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/enabled").ok().and_then(|t| in_brackets(&t)),
        images: images(known, class),
        fit: fit(s),
        overrides: OVERRIDES
            .iter()
            .filter_map(|(var, _)| Some((*var, std::env::var_os(var)?.to_string_lossy().into_owned())))
            .filter(|(_, v)| !v.is_empty())
            .collect(),
        pinned: known.pinned.clone(),
    }
}

/// What `emu -accel-check` says, with `-accel` or without: `Ok` where a guest can run, else why not. None when it didn't answer as
/// it should. The variables that name a board or a CPU are left out, since the question is what this host has.
fn accel_check(emu: &Path, accel: Option<&str>) -> Option<Result<(), String>> {
    let mut cmd = Command::new(emu);
    cmd.args(accel.map(|a| ["-accel", a]).into_iter().flatten()).arg("-accel-check");
    for var in ["EMU_X86_BOARD", "EMU_X86_CPU", "EMU_QEMU"] {
        cmd.env_remove(var);
    }
    let (ok, text) = bounded::output(cmd, bounded::PROBE)?;
    accel_answer(ok, &text)
}

/// The `accel:` block (`accel:`, a code, the reason's lines, `accel`) of an `emu` that ended well or not (`ok`).
fn accel_answer(ok: bool, text: &str) -> Option<Result<(), String>> {
    let (_, block) = text.split_once("accel:\n")?;
    let (code, why) = block.trim_end().strip_suffix("\naccel")?.split_once('\n')?;
    match (ok, code.trim()) {
        (true, "0") => Some(Ok(())),
        (false, "1") => Some(Err(why.strip_prefix("-accel on: ").unwrap_or(why).replace('\n', "; "))),
        _ => None,
    }
}

/// A container by the files Docker and Podman leave in its root (or `named`, systemd's variable), else a host with a GPU's render
/// node or without.
fn place(root: &Path, named: bool) -> Place {
    if named || [".dockerenv", "run/.containerenv"].iter().any(|f| root.join(f).exists()) {
        return Place::Container;
    }
    let render = |e: std::fs::DirEntry| e.file_name().to_string_lossy().starts_with("renderD");
    if std::fs::read_dir(root.join("dev/dri")).into_iter().flatten().flatten().any(render) { Place::Gpu } else { Place::Headless }
}

/// The word the kernel marks as chosen: `always [madvise] never`.
fn in_brackets(text: &str) -> Option<String> {
    Some(text.split_once('[')?.1.split_once(']')?.0.to_owned())
}

/// The renderer a boot would load, by the strict choice; the error is why it would refuse.
fn renderer(sdk: Option<&Path>) -> Result<Option<Renderer>, String> {
    use emu_sdk::{fork, renderer as sdk_renderer};
    let Some(sdk) = sdk else { return Ok(None) };
    let named = std::env::var_os(sdk_renderer::OVERRIDE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    let choice = sdk_renderer::choose_named(sdk, named.map(|d| (d, sdk_renderer::OVERRIDE_ENV)))?;
    sdk_renderer::check_named_source(fork::named(), choice.as_ref())?;
    Ok(choice.map(|c| {
        let own_lavapipe = fork::lavapipe_in(&c.lib64).is_some();
        Renderer {
            source: match c.source {
                sdk_renderer::Source::Override => Source::Named,
                sdk_renderer::Source::Fork => Source::Fork,
                sdk_renderer::Source::SdkPackage | sdk_renderer::Source::Simee => Source::Prebuilt,
            },
            drivers: Drivers { own_lavapipe, swiftshader: fork::swiftshader_in(&c.lib64) },
            missing: if own_lavapipe && HostClass::HOST.is_linux() {
                pick::missing_libraries(&c.lib64.join(fork::LVP_LIBRARY))
            } else {
                None
            },
        }
    }))
}

/// The installed images of this host's ABI, each as an AVD made of it would be.
fn images(known: &Known, class: HostClass) -> Vec<Image> {
    let Some(sdk) = known.sdk else { return Vec::new() };
    known.images.iter().filter(|i| i.abi == class.guest_abi()).map(|i| Image::of(&i.id, &avd_of(sdk, &i.id), class)).collect()
}

/// An AVD of the image `id` with nothing of its own set.
fn avd_of(sdk: &Path, id: &str) -> Avd {
    let sysdir = sdk.join(id.split(';').collect::<PathBuf>());
    Avd {
        name: id.to_owned(),
        dir: sysdir.clone(),
        config: Arc::new(BTreeMap::new()),
        sysdir,
        sdk_root: Some(sdk.to_path_buf()),
        features: Arc::default(),
    }
}

/// How many more phones admission would start now, booted one at a time.
fn fit(s: &Session) -> Option<Fit> {
    let phone = Item { platform: Platform::Android, form_factor: Some(FormFactor::Phone), profile: Profile::Default, vcpus: None };
    let a = crate::methods::host_admission(s, &[phone; ASKED], 1);
    // Judged on load alone, the answer would be about something else.
    (a.predicted.memory_used_pct.is_some() || a.predicted.memory_available_bytes.is_some()).then(|| Fit {
        devices: a.predicted.admissible,
        asked: ASKED,
        stopped_by: a.reasons.first().filter(|_| a.predicted.admissible < ASKED).cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::scratch::Scratch;

    #[test]
    fn emus_answer_is_read_and_anything_else_is_no_answer() {
        assert_eq!(accel_answer(true, "accel:\n0\nKVM is usable\naccel\n"), Some(Ok(())));
        assert_eq!(accel_answer(true, "accel:\n0\nHypervisor.framework is usable\n4 KiB is off\naccel\n"), Some(Ok(())));
        assert_eq!(accel_answer(false, "a line before\naccel:\n1\n-accel on: no /dev/kvm\naccel\n"), Some(Err("no /dev/kvm".into())));
        for (ok, text) in [
            (true, ""),
            (true, "accel:\n1\nx\naccel\n"),
            (false, "accel:\n0\nx\naccel\n"),
            (false, "emu: unknown option\n"),
            (true, "accel:\n0\n"),
        ] {
            assert_eq!(accel_answer(ok, text), None, "{ok} {text:?}");
        }
        assert_eq!(accel_check(Path::new("/no/such/emu"), None), None);
    }

    #[test]
    fn a_place_is_told_by_what_is_in_it() {
        let root = Scratch::new("simee-recommend-place");
        assert_eq!((place(&root, false), place(&root, true)), (Place::Headless, Place::Container));
        std::fs::create_dir_all(root.join("dev/dri")).expect("mkdir");
        std::fs::write(root.join("dev/dri/card0"), "").expect("card");
        assert_eq!(place(&root, false), Place::Headless, "a display controller alone draws nothing");
        std::fs::write(root.join("dev/dri/renderD128"), "").expect("node");
        assert_eq!(place(&root, false), Place::Gpu);
        std::fs::write(root.join(".dockerenv"), "").expect("mark");
        assert_eq!(place(&root, false), Place::Container);
    }

    #[test]
    fn a_project_file_becomes_a_flag_once_it_reads() {
        let dir = Scratch::new("simee-recommend-project");
        let file = dir.join("simee.toml");
        let p = serde_json::json!({"project_file": file});
        assert!(project(&p).is_err_and(|e| e.contains("simee.toml")), "no such file");
        std::fs::write(&file, "[android.host.linux-x86_64]\ngpus = \"host\"\n").expect("write");
        assert!(project(&p).is_err_and(|e| e.contains("simee.toml") && e.contains("android.host.linux-x86_64.gpus")));
        std::fs::write(&file, "[android.host.linux-x86_64]\ngpu = \"host\"\n").expect("write");
        let read = project(&p).expect("reads");
        assert_eq!(read.flags, ["-project-file", file.to_str().expect("utf8")]);
        assert_eq!(read.pinned_in.is_some(), HostClass::HOST == HostClass::LinuxX86_64, "named only where it pins something");
        assert_eq!(pinned(&p).expect("reads").is_some(), HostClass::HOST == HostClass::LinuxX86_64);
        let none = project(&serde_json::json!({})).expect("none");
        assert!(none.flags.is_empty() && none.pinned_in.is_none());
        assert_eq!(pinned(&serde_json::json!({})), Ok(None));
        assert!(project(&serde_json::json!({"project_file": "simee.toml"})).is_err_and(|e| e.contains("absolute")));
    }

    #[test]
    fn the_kernels_choice_is_the_word_in_brackets() {
        assert_eq!(in_brackets("always [madvise] never\n").as_deref(), Some("madvise"));
        assert_eq!(in_brackets("always madvise never"), None);
    }

    /// Of a made-up SDK: each image of this ABI gets the driver a boot would give it.
    #[test]
    fn installed_images_get_their_guest_driver() {
        let sdk = Scratch::new("simee-recommend-images");
        let mut found = Vec::new();
        for (api, features) in [(33, "AndroidbootProps2 = on\n"), (36, "AndroidbootProps2 = on\nVulkanVirtualQueue = on\n")] {
            let dir = sdk.join(format!("system-images/android-{api}/google_apis/arm64-v8a"));
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(dir.join("source.properties"), format!("AndroidVersion.ApiLevel={api}\nSystemImage.TagId=google_apis\n"))
                .expect("props");
            std::fs::write(dir.join("advancedFeatures.ini"), features).expect("features");
            found.push(sim_core::doctor::Image {
                id: format!("system-images;android-{api};google_apis;arm64-v8a"),
                abi: "arm64-v8a".into(),
            });
        }
        let known = Known { sdk: Some(&sdk), images: &found, emu: None, kvm: None, whpx: None, cpus: None, pinned: None };
        for (class, lacks) in [(HostClass::MacosArm64, false), (HostClass::LinuxArm64, true)] {
            let got: Vec<_> = images(&known, class).into_iter().map(|i| (i.api, i.egl, i.lacks_host_gl)).collect();
            assert_eq!(got, [(Some(33), "emulation", lacks), (Some(36), "angle", false)], "{class}");
        }
        assert!(images(&known, HostClass::LinuxX86_64).is_empty(), "none of its ABI");
    }

    /// On this host, whatever it has: the block is whole, and its class is this one's.
    #[test]
    fn this_host_gets_a_block() {
        let r = here(&Session::default(), &Known { sdk: None, images: &[], emu: None, kvm: None, whpx: None, cpus: Some(4), pinned: None })
            .expect("block");
        assert!(r["host_class"].as_str().is_some_and(|c| c.starts_with(HostClass::HOST.as_str())), "{r:#}");
        let want = if HostClass::HOST.boots_guests() { Value::Null } else { Value::Bool(false) };
        assert_eq!(r["supported"], want, "no emu was given to ask");
    }
}
