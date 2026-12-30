//! What a boot decides about the host by itself: what runs the guest, which Vulkan driver draws, the guest's GLES driver and huge
//! pages. `emu` boots by these functions and `doctor`'s recommended settings ([`crate::recommend`], #6174) report them, so the two
//! can't differ. Everything they go by is a parameter: a host's class is a [`HostClass`], never `cfg!`, and every class is tested on
//! any host. The environment variables that override a choice are `emu`'s to read.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use sim_core::host_class::HostClass;

use crate::Avd;
use crate::gpu::{self, Backend, GpuChoice, System};

/// Why simee's own CPU runs the guest and not KVM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhyOwn {
    /// `-accel off`.
    AccelOff,
    /// KVM isn't usable: why, and how to fix it.
    NoKvm(String),
}

/// What runs an x86_64 guest on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accel {
    Kvm,
    /// simee's own x86-64 CPU, and why.
    Own(WhyOwn),
}

/// Why nothing runs it; `E` is what keeps simee's own CPU from running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoAccel<E> {
    /// `-accel on` is KVM or nothing, and KVM isn't usable: why.
    KvmAsked(String),
    /// Neither KVM nor simee's own CPU.
    Neither(WhyOwn, E),
}

/// What runs an x86_64 guest on Linux for `-accel` (`flag`: None is auto): KVM wherever that is usable (`kvm`) and otherwise simee's
/// own CPU, if that can run here (`own`). `-accel on` is KVM or nothing.
pub fn accel<E>(
    flag: Option<bool>,
    kvm: impl FnOnce() -> Result<(), String>,
    own: impl FnOnce() -> Result<(), E>,
) -> Result<Accel, NoAccel<E>> {
    let without_kvm = |why: WhyOwn| match own() {
        Ok(()) => Ok(Accel::Own(why)),
        Err(own) => Err(NoAccel::Neither(why, own)),
    };
    match flag {
        Some(false) => without_kvm(WhyOwn::AccelOff),
        Some(true) => kvm().map(|()| Accel::Kvm).map_err(NoAccel::KvmAsked),
        None => match kvm() {
            Ok(()) => Ok(Accel::Kvm),
            Err(why) => without_kvm(WhyOwn::NoKvm(why)),
        },
    }
}

/// What the renderer that loads has, as far as the choice of a driver goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drivers {
    /// simee's own lavapipe (`emu_sdk::fork::lavapipe_in`); Google's doesn't count (#4158).
    pub own_lavapipe: bool,
    pub swiftshader: bool,
}

/// The rendering mode on a host of `class`, for the `-gpu` flag and the AVD's `hw.gpu.mode`, and a line about what was passed over.
///
/// x86_64 Linux (#4160) runs simee's lavapipe for every mode but SwiftShader by name, when the renderer carries it and this host has
/// the libraries it links (`missing`, asked only then, names those it lacks); otherwise the table that keeps to SwiftShader. arm64
/// Linux has simee's lavapipe alone. Every other host goes by [`gpu::resolve_on`].
pub fn gpu(
    class: HostClass,
    flag: Option<&str>,
    config: Option<&str>,
    drivers: Drivers,
    missing: impl FnOnce() -> Vec<String>,
) -> (GpuChoice, Option<String>) {
    let system = match class {
        HostClass::LinuxArm64 => return (gpu::resolve_lavapipe(flag, config, drivers.swiftshader), None),
        HostClass::LinuxX86_64 => System::Linux,
        HostClass::MacosArm64 | HostClass::MacosX86_64 => System::MacOs,
        HostClass::WindowsX86_64 | HostClass::WindowsArm64 => System::Other,
    };
    if system != System::Linux || !drivers.own_lavapipe {
        return (gpu::resolve_on(flag, config, system), None);
    }
    let ours = gpu::resolve_lavapipe(flag, config, drivers.swiftshader);
    if ours.backend != Backend::Lavapipe {
        return (ours, None);
    }
    let missing = missing();
    if missing.is_empty() {
        return (ours, None);
    }
    // The table's own notice is about Google's lavapipe, so it isn't said here.
    let choice = GpuChoice { notice: None, ..gpu::resolve_on(flag, config, system) };
    let runs =
        if choice.backend == Backend::Lavapipe { "install them, or run -gpu swiftshader" } else { "running SwiftShader, which is slower" };
    (
        choice,
        Some(format!("emu: lavapipe needs {}, which this host lacks; {runs} (docs/android.md, \"Rendering modes\")", missing.join(", "))),
    )
}

/// The host libraries that simee's lavapipe linked before `lavapipe-26.2.8-13`, and the Debian and Ubuntu package of each. A host may
/// still have such a renderer installed.
pub const LAVAPIPE_LIBRARIES: [(&str, &str); 10] = [
    ("libX11.so.6", "libx11-6"),
    ("libX11-xcb.so.1", "libx11-xcb1"),
    ("libxcb.so.1", "libxcb1"),
    ("libxcb-dri3.so.0", "libxcb-dri3-0"),
    ("libxcb-present.so.0", "libxcb-present0"),
    ("libxcb-randr.so.0", "libxcb-randr0"),
    ("libxcb-shm.so.0", "libxcb-shm0"),
    ("libxcb-sync.so.1", "libxcb-sync1"),
    ("libxcb-xfixes.so.0", "libxcb-xfixes0"),
    ("libxshmfence.so.1", "libxshmfence1"),
];

/// The command that installs `missing` ([`missing_libraries`]) on Debian and Ubuntu; None when one of them is in no package named
/// here (a newer `GLIBC` than the host's, say).
pub fn install_libraries(missing: &[String]) -> Option<String> {
    let package = |lib: &String| LAVAPIPE_LIBRARIES.iter().find(|(l, _)| l == lib).map(|(_, p)| *p);
    let packages = missing.iter().map(package).collect::<Option<Vec<_>>>()?;
    (!packages.is_empty()).then(|| format!("apt-get install -y {}", packages.join(" ")))
}

/// How long `ldd` may take: a boot and `doctor` wait for it, and a library on a stalled drive never answers.
const LDD_WAIT: Duration = Duration::from_secs(10);

/// What the dynamic loader can't find of `library`'s dependencies, by name; None where `ldd` can't be asked or doesn't answer in time.
pub fn missing_libraries(library: &Path) -> Option<Vec<String>> {
    let mut ldd = Command::new("ldd");
    ldd.arg(library).env("LC_ALL", "C");
    printed(ldd, LDD_WAIT).map(|text| unresolved(&text))
}

/// What `cmd` prints, its errors after the rest, whatever it exits with; None when it doesn't start or runs past `limit` (then it is
/// killed).
fn printed(mut cmd: Command, limit: Duration) -> Option<String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let read = child.stdout.take().zip(child.stderr.take()).and_then(|(out, err)| sim_core::bounded::read_both(out, err, Some(limit)));
    if read.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let (out, err) = read?.ok()?;
    Some(format!("{}\n{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err)))
}

/// What `ldd` prints as not found: `libX.so.1 => not found`, or ``version `GLIBC_2.38' not found``.
fn unresolved(ldd: &str) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for line in ldd.lines().filter(|l| l.contains("not found")) {
        let name = match line.split_once("version `").and_then(|(_, rest)| rest.split_once('\'')) {
            Some((version, _)) => version,
            None => line.split_whitespace().next().unwrap_or_default(),
        };
        if !name.is_empty() && !missing.iter().any(|m| m == name) {
            missing.push(name.to_owned());
        }
    }
    missing
}

/// Whether guest RAM asks Linux for transparent huge pages (`MADV_HUGEPAGE`), for `-thp` (`None`: auto) and `-balloon`. Auto is on
/// unless a balloon is on, since huge pages work against its fine-grained discard; an explicit choice wins.
pub fn huge_pages(thp: Option<bool>, balloon: bool) -> bool {
    thp.unwrap_or(!balloon)
}

/// Whether the image's kernel reads bootconfig: images say so with `AndroidbootProps2` (every
/// image from API 31 on), and stock passes bootconfig only then. An image that says nothing and
/// isn't known to be older (no `advancedFeatures.ini`, or no API level) is taken as new.
pub fn takes_bootconfig(avd: &Avd) -> bool {
    avd.image_feature("AndroidbootProps2") == Some(true) || avd.api_level().is_none_or(|api| api >= 31)
}

/// Whether the guest's GLES encoder goes over the goldfish `opengles` pipe and the board has no
/// virtio-gpu, as stock runs every image (`gltransport=pipe`): images without bootconfig (API 30
/// and older, whose kernels oops on virtio-gpu), and API 31 and 32. On those two the gralloc
/// mapper inside `media.swcodec` opens the transport for its CPU reads of color buffers, and
/// their SELinux policy denies `mediaswcodec` the render node (`gpu_device`) while it allows the
/// goldfish pipe (`qemu_device`): over virtio-gpu, `screenrecord`'s encoder crashed (#64). API 33
/// and newer allow the render node and keep virtio-gpu.
pub fn pipe_gles(avd: &Avd) -> bool {
    !takes_bootconfig(avd) || avd.api_level().is_some_and(|api| (31..=32).contains(&api))
}

/// Why emu can't run images of this API level yet, if it can't: those below API 29, which emu has never
/// been brought up on. emu refuses them up front with the reason; `EMU_ALLOW_OLD_IMAGES=1` boots
/// them anyway, to work on them. (API 29–32 guests draw through the goldfish `opengles` pipe,
/// `emu_vmm::pipe::opengles`; API 33 guests set up address-space graphics the old way, which
/// the GPU translates, `virtio/legacy_asg.rs`.)
pub fn too_old(api: Option<u32>) -> Option<String> {
    let api = api.filter(|api| *api <= 28)?;
    Some(format!(
        "API {api} images don't run on emu yet: emu was brought up on API 29 and newer, and older boards differ (goldfish devices where \
         newer ones have virtio)"
    ))
}

/// ANGLE on the guest's Vulkan, except where the image's ANGLE can't draw its UI there; those
/// get the GLES encoder (`emulation`) and a renderer with GL, as stock runs them:
/// - images below API 34: their ANGLE finds no EGL config for SurfaceFlinger on the renderer's
///   Vulkan (API 33 aborts "no suitable EGLConfig found" and restarts forever);
/// - API 34 images that don't ask for ANGLE (`GuestAngle`; the phone, TV and Automotive images,
///   not google-xr 34): their ANGLE (2.1.24303, a 2024 build) feeds a float vertex format to a
///   `uvec2` shader input, so on MoltenVK every such pipeline fails to compile, and on
///   KosmicKrisp and lavapipe, which compile it, the input reads garbage: the screen stays
///   black, launcher and SurfaceFlinger's own screenshots included (#1290, #412, #495). On the
///   encoder the phone draws its launcher (boot 15.8 s against 9 to 10 s on ANGLE, no ANR).
///   On x86-64 Linux the ones that were checked draw right on it ([`angle_34`]);
/// - display glasses (`ai-glasses`): they show the paired phone's stream, which their projection
///   client decodes into YUV buffers and draws with GL. On ANGLE binding a decoded frame fails
///   (`bindTextureImage: clearing GL error: 0x506`, then `EGL_BAD_SURFACE` on every swap) and the
///   display stays black; on the encoder, as stock runs them (the image doesn't ask for
///   `GuestAngle`), the phone's projected clock shows (#1519).
pub fn default_egl(api: Option<u32>, image: AngleImage, angle_34: bool) -> &'static str {
    if image.glasses {
        return "emulation";
    }
    match api {
        Some(..34) => "emulation",
        Some(34) if !(image.guest_angle || image.draws_34 && angle_34) => "emulation",
        _ => "angle",
    }
}

/// Whether API 34's phones, Wear OS and Automotive draw on their ANGLE on a host of `class` ([`AngleImage::draws_34`]): on x86-64
/// Linux, where they were checked. What left API 34 screens black on lavapipe was the memory ANGLE
/// writes its vertices to, which the GPU never saw (#5317), and the phones' unfinished screenshots were a fence the
/// renderer lost (#5355). Other hosts have the encoder, or weren't checked (arm64 Linux).
pub const fn angle_34(class: HostClass) -> bool {
    matches!(class, HostClass::LinuxX86_64)
}

/// The guest's GLES driver on a host of `class` when nothing asks for another: [`default_egl`], unless this launch turned the image's
/// ANGLE off (`-feature -GuestAngle`), as in stock.
pub fn guest_egl(avd: &Avd, class: HostClass) -> &'static str {
    match avd.feature_override("GuestAngle") {
        Some(false) => "emulation",
        _ => default_egl(avd.api_level(), AngleImage::of(avd, class), angle_34(class)),
    }
}

/// Whether a guest whose GLES driver is `egl` draws with the host's GL where simee has none: arm64 Linux's renderer comes without a
/// host ANGLE, so it serves only guests on their own (one that boots on bootconfig, its GLES ANGLE). x86_64 Linux's has one, on
/// lavapipe (#6013).
pub fn lacks_host_gl(avd: &Avd, egl: &str, class: HostClass) -> bool {
    class == HostClass::LinuxArm64 && !(egl == "angle" && takes_bootconfig(avd))
}

/// What is wrong when an image that [`default_egl`] keeps off its own ANGLE draws on it.
pub fn own_angle_fault(api: Option<u32>, image: AngleImage) -> &'static str {
    match api {
        _ if image.glasses => "its own ANGLE can't draw the paired phone's picture",
        Some(34) => "its own ANGLE hasn't been checked on arm64 Linux (EMU_GUEST_EGL=angle tries it)",
        _ => "its own ANGLE can't draw Android's screen",
    }
}

/// What an image's `advancedFeatures.ini` says about drawing its UI when its GLES is ANGLE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AngleImage {
    /// `VulkanVirtualQueue` (the API 36 and newer images): its Vulkan driver takes a graphics
    /// queue family with two queues, which HWUI on Vulkan asserts, and the image maps
    /// RenderEngine's backend from bootconfig (API 35 hard-codes `skiaglthreaded`).
    pub virtual_queue: bool,
    /// `GuestAngle` (google-xr 34): the image asks for ANGLE itself.
    pub guest_angle: bool,
    /// Display glasses (the `ai-glasses` tag): what they show is the phone's stream, decoded
    /// into YUV buffers and drawn with GL, which their ANGLE can't sample (see [`default_egl`]).
    pub glasses: bool,
    /// A phone, Wear OS or Automotive image whose API 34 was checked on its ANGLE on x86-64 Linux ([`angle_34`]): the screen,
    /// screenshots and videos are right.
    pub draws_34: bool,
    /// A build whose guest Vulkan driver can't import BGRA_8888 by external format
    /// ([`VK_BGRA_BROKEN_BUILDS`]), so SurfaceFlinger's RenderEngine stays on Skia GL.
    pub vk_bgra_broken: bool,
}

/// [`AngleImage::draws_34`] for an API 34 image; `known` is whether its Vulkan driver is the build that was checked. The
/// Play Store images of 2023 have an older one, and get no window surface from their ANGLE.
pub fn draws_34(avd: &Avd, known: impl FnOnce() -> bool) -> bool {
    let tags = avd.image_tags();
    if avd.is_car() {
        return true;
    }
    tags.split(',').all(|t| CHECKED_34_TAGS.contains(&t.trim())) && known()
}

/// Whether the Vulkan driver of an API 34 phone or watch is the build `emu` has a fix for.
fn known_34_driver(avd: &Avd) -> bool {
    matches!(crate::vendor_fix::for_avd(avd), Some(Ok(p)) if p.fixed.contains(&sim_core::vendor_fix::YV12_COLORS_API34))
}

/// The tags of the phones' images, which tablets and foldables boot too, and of Wear OS's.
const CHECKED_34_TAGS: [&str; 4] = ["default", "google_apis", "google_apis_playstore", "android-wear"];

impl AngleImage {
    pub fn of(avd: &Avd, class: HostClass) -> Self {
        AngleImage {
            virtual_queue: avd.image_feature("VulkanVirtualQueue") == Some(true),
            guest_angle: avd.image_feature("GuestAngle") == Some(true),
            glasses: avd.image_tags().split(',').any(|t| t.trim() == "ai-glasses"),
            draws_34: angle_34(class) && avd.api_level() == Some(34) && draws_34(avd, || known_34_driver(avd)),
            vk_bgra_broken: vk_bgra_broken(&avd.build_props()),
        }
    }
}

/// The build IDs (`ro.build.id` in the image's `build.prop`) whose guest Vulkan driver refuses
/// `vkCreateImage` for a BGRA_8888 buffer imported by external format (`AR24`), which aborts
/// SurfaceFlinger on Vulkan once Glasses Core streams (#1476): android-37.0 `google_apis` r6.
/// r7 and r8 (`CE2A.260420.051.A3`) and the canary images import it (docs/android.md, "Glasses
/// Core's BGRA buffers abort SurfaceFlinger on Vulkan").
pub const VK_BGRA_BROKEN_BUILDS: &[&str] = &["CE2A.260420.019"];

/// Whether an image's `build.prop` names a build in [`VK_BGRA_BROKEN_BUILDS`].
fn vk_bgra_broken(build: &std::collections::BTreeMap<String, String>) -> bool {
    ["ro.build.id", "ro.system.build.id"].iter().filter_map(|k| build.get(*k)).any(|id| VK_BGRA_BROKEN_BUILDS.contains(&id.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: Drivers = Drivers { own_lavapipe: true, swiftshader: true };

    fn none() -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn kvm_runs_the_guest_and_simees_own_cpu_without_it() {
        let pick = |flag, kvm: bool, own: bool| {
            accel(flag, || if kvm { Ok(()) } else { Err("no /dev/kvm".to_owned()) }, || if own { Ok(()) } else { Err("no SSE4") })
        };
        let no_kvm = || WhyOwn::NoKvm("no /dev/kvm".into());
        for own in [true, false] {
            assert_eq!(pick(None, true, own), Ok(Accel::Kvm));
            assert_eq!(pick(Some(true), true, own), Ok(Accel::Kvm));
            assert_eq!(pick(Some(true), false, own), Err(NoAccel::KvmAsked("no /dev/kvm".into())), "KVM or nothing");
        }
        assert_eq!(pick(None, false, true), Ok(Accel::Own(no_kvm())));
        assert_eq!(pick(None, false, false), Err(NoAccel::Neither(no_kvm(), "no SSE4")));
        for kvm in [true, false] {
            assert_eq!(pick(Some(false), kvm, true), Ok(Accel::Own(WhyOwn::AccelOff)));
            assert_eq!(pick(Some(false), kvm, false), Err(NoAccel::Neither(WhyOwn::AccelOff, "no SSE4")));
        }
    }

    #[test]
    fn each_class_draws_on_what_it_has() {
        for (class, drivers, want) in [
            (HostClass::LinuxX86_64, OWN, Backend::Lavapipe),
            (HostClass::LinuxX86_64, Drivers { own_lavapipe: false, swiftshader: true }, Backend::SwiftShader),
            (HostClass::LinuxArm64, Drivers { own_lavapipe: true, swiftshader: false }, Backend::Lavapipe),
            (HostClass::MacosArm64, OWN, Backend::Host),
            (HostClass::MacosX86_64, OWN, Backend::Host),
            (HostClass::WindowsX86_64, OWN, Backend::Host),
            (HostClass::WindowsArm64, OWN, Backend::Host),
        ] {
            assert_eq!(
                gpu(class, None, None, drivers, none),
                (gpu::GpuChoice { backend: want, guest_fallback: false, notice: None }, None),
                "{class}"
            );
        }
    }

    #[test]
    fn only_x86_64_linux_asks_for_lavapipes_libraries_and_only_when_it_would_run() {
        for class in HostClass::ALL.into_iter().filter(|c| *c != HostClass::LinuxX86_64) {
            gpu(class, None, None, OWN, || panic!("{class}"));
        }
        gpu(HostClass::LinuxX86_64, Some("swiftshader"), None, OWN, || panic!("SwiftShader links none of them"));
        let (choice, why) = gpu(HostClass::LinuxX86_64, None, None, OWN, || vec!["libxshmfence.so.1".into()]);
        assert_eq!(choice.backend, Backend::SwiftShader);
        assert!(why.is_some_and(|w| w.contains("libxshmfence.so.1") && w.contains("running SwiftShader")));
    }

    #[test]
    fn ldd_names_the_missing_libraries_and_versions_once() {
        let ldd = "\tlinux-vdso.so.1 (0x00007ffd)\n\tlibxshmfence.so.1 => not found\n\tlibc.so.6 => /lib/libc.so.6 (0x00007f)\n\
                   /l/libvulkan_lvp.so: /lib/libc.so.6: version `GLIBC_2.38' not found (required by /l/libvulkan_lvp.so)\n\
                   \tlibxshmfence.so.1 => not found\n";
        assert_eq!(unresolved(ldd), ["libxshmfence.so.1", "GLIBC_2.38"]);
        assert!(unresolved("\tstatically linked\n").is_empty());
        if cfg!(target_os = "linux") {
            let here = missing_libraries(&std::env::current_exe().expect("exe"));
            assert_eq!(here, Some(Vec::new()), "this test runs, so its libraries are here");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_loader_that_hangs_is_given_up() {
        let sh = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        };
        assert_eq!(printed(sh("echo a; echo b >&2; exit 1"), Duration::from_secs(10)).as_deref(), Some("a\n\nb\n"));
        let started = std::time::Instant::now();
        assert_eq!(printed(sh("exec sleep 30"), Duration::from_millis(100)), None);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(printed(Command::new("/no/such/ldd"), Duration::from_secs(1)), None);
    }

    #[test]
    fn missing_libraries_are_installed_by_package_and_an_unknown_one_is_never_guessed() {
        let lib = |names: &[&str]| install_libraries(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
        assert_eq!(lib(&["libxshmfence.so.1"]).as_deref(), Some("apt-get install -y libxshmfence1"));
        assert_eq!(lib(&["libX11.so.6", "libxcb.so.1"]).as_deref(), Some("apt-get install -y libx11-6 libxcb1"));
        assert_eq!(lib(&["libxshmfence.so.1", "GLIBC_2.38"]), None);
        assert_eq!(lib(&[]), None);
        // apps/emu's tests compare the whole line with docs/android.md: read from here, a docs edit would run every job.
        assert!(lib(&LAVAPIPE_LIBRARIES.map(|(l, _)| l)).is_some(), "each has a package");
    }

    #[test]
    fn huge_pages_are_on_unless_a_balloon_or_the_flag_says_otherwise() {
        assert!(huge_pages(None, false));
        assert!(!huge_pages(None, true), "auto: none with a balloon");
        assert!(!huge_pages(Some(false), false));
        assert!(huge_pages(Some(true), true), "an explicit -thp on wins");
    }

    #[test]
    fn images_older_than_api_29_say_why() {
        assert!(too_old(Some(28)).is_some_and(|w| w.starts_with("API 28 images don't run on emu yet")));
        assert_eq!((too_old(Some(29)), too_old(None)), (None, None));
    }
}
