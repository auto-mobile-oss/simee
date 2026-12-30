//! `doctor`'s recommended Android settings (#6174): what simee picks on a host, why, and where the reason comes from. [`Facts`] in,
//! [`Recommendation`] out, pure, so that every kind of host is tested on any host. The values come from the functions a boot uses
//! ([`crate::pick`], [`crate::gpu`], [`crate::NewAvd`]); `sim-api` reads the facts.
//!
//! A row's evidence is a measurement in the repository's documents, a probe of this host, or an estimate, and says which. No reason
//! carries a number of its own: the documents have them. The table of every class is docs/host-settings.md, which `apps/emu`'s tests compare.

use serde::Serialize;
use serde_json::{Value, json};
use sim_core::android_pins::Pinned;
use sim_core::doctor::{Fix, Level};
use sim_core::host_class::HostClass;
use sim_core::support::Kvm;

use crate::Avd;
use crate::gpu::Backend;
use crate::pick::{self, Accel, Drivers, NoAccel, WhyOwn};

/// What kind of place on a Linux host this process runs in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Container,
    /// It has a GPU's render node, `/dev/dri/renderD*`.
    Gpu,
    #[default]
    Headless,
}

impl Place {
    fn as_str(self) -> &'static str {
        match self {
            Place::Container => "container",
            Place::Gpu => "gpu",
            Place::Headless => "headless",
        }
    }
}

/// The renderer a boot would load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renderer {
    /// Whose it is.
    pub source: Source,
    pub drivers: Drivers,
    /// The libraries of simee's lavapipe that this host lacks; `None` where `ldd` couldn't be asked.
    pub missing: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// simee's own.
    Fork,
    /// Google's.
    Prebuilt,
    /// A directory that `SIMEE_RENDERER` names.
    Named,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Fork => "fork",
            Source::Prebuilt => "prebuilt",
            Source::Named => "named",
        }
    }
}

/// An installed system image and what its guest draws with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The SDK package.
    pub id: String,
    pub api: Option<u32>,
    /// [`pick::guest_egl`].
    pub egl: &'static str,
    /// [`pick::lacks_host_gl`].
    pub lacks_host_gl: bool,
}

impl Image {
    /// The image of `avd` on a host of `class`.
    pub fn of(id: &str, avd: &Avd, class: HostClass) -> Image {
        let egl = pick::guest_egl(avd, class);
        Image { id: id.to_owned(), api: avd.api_level(), egl, lacks_host_gl: pick::lacks_host_gl(avd, egl, class) }
    }
}

/// How many more phones admission lets this host start now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fit {
    pub devices: usize,
    /// It was asked for no more than this many.
    pub asked: usize,
    /// Why no more, in admission's words.
    pub stopped_by: Option<String>,
}

/// What a host has, as `sim-api` reads it. `None` is "couldn't tell", never a guess.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub class: HostClass,
    pub place: Place,
    /// Windows can be shown.
    pub display: bool,
    pub cpus: Option<u32>,
    /// Whether the host's hypervisor (KVM, Hypervisor.framework) runs guests, as `emu` itself says; the error is its own.
    pub hypervisor: Option<Result<(), String>>,
    /// Whether simee's own x86-64 CPU does.
    pub own_cpu: Option<Result<(), String>>,
    /// Linux: the device node.
    pub kvm: Option<Kvm>,
    /// Windows: the Hypervisor Platform's state and what it means.
    pub whpx: Option<String>,
    /// `Ok(None)`: none is installed. The error is why the one asked for can't load.
    pub renderer: Result<Option<Renderer>, String>,
    /// Whether this user opens `/dev/udmabuf`; the error is the system's.
    pub udmabuf: Result<(), String>,
    /// The word in brackets in `/sys/kernel/mm/transparent_hugepage/enabled`.
    pub thp: Option<String>,
    /// Those of the ABI this host runs.
    pub images: Vec<Image>,
    pub fit: Option<Fit>,
    /// Environment variables that take a choice from simee ([`OVERRIDES`]), with their values.
    pub overrides: Vec<(&'static str, String)>,
    /// What the project pins for this class.
    pub pinned: Option<Pinned>,
    /// What a boot loads with the pinned `renderer_source`; the error is why it would refuse. None where none is pinned or a variable
    /// decides.
    pub pinned_renderer: Option<Result<Option<Renderer>, String>>,
}

/// The variables that decide a row before simee does, and the row.
pub const OVERRIDES: [(&str, &str); 6] = [
    ("EMU_X86_BOARD", "accel"),
    ("EMU_X86_CPU", "accel"),
    // The one that wins is last.
    ("SIMEE_RENDERER_SOURCE", "renderer_source"),
    ("SIMEE_RENDERER", "renderer_source"),
    ("EMU_GUEST_EGL", "guest_egl"),
    ("EMU_RENDERER_FEATURES", "external_memory"),
];

/// The variable among [`OVERRIDES`] that decides `key`, with its value, `env` being the environment.
pub fn decided_by(key: &str, env: impl Fn(&str) -> Option<String>) -> Option<(&'static str, String)> {
    let mut set = OVERRIDES.iter().rev().filter(|(_, k)| *k == key).filter_map(|(var, _)| Some((*var, env(var)?)));
    // The features variable is about more than this setting.
    set.find(|(_, v)| !v.is_empty() && (key != "external_memory" || v.contains(MEMORY_MODE)))
}

/// Where a row's reason comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Evidence {
    /// A measurement: the document and its heading.
    Measured { doc: &'static str },
    /// This host was asked: what.
    Probe { from: String },
    /// Neither: what it rests on.
    Estimate { from: String },
}

fn probe(from: impl Into<String>) -> Evidence {
    Evidence::Probe { from: from.into() }
}

fn estimate(from: impl Into<String>) -> Evidence {
    Evidence::Estimate { from: from.into() }
}

/// One setting.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    pub key: &'static str,
    /// What a boot does now with nothing set; null where it can't be told.
    pub value: Value,
    /// What it would do once `fix` is done, where that differs.
    pub after_fix: Option<Value>,
    /// Whether a boot does it by itself. False: this value has to be asked for.
    pub applied_by_default: bool,
    pub why: String,
    pub evidence: Evidence,
    pub status: Level,
    pub fix: Option<Fix>,
    /// The environment variable that decides it instead, `NAME=value`.
    pub overridden_by: Option<String>,
    /// What the project's file pins it to.
    pub pinned: Option<Pin>,
}

/// A setting's pin in the project file, against what simee would pick.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pin {
    pub value: Value,
    pub file: String,
    /// It isn't what simee would pick (once the row's `fix` is done, where there is one).
    pub differs: bool,
    /// Where it differs, whether simee's pick is known to be better; or why a boot can't have the pinned value.
    pub why: Option<String>,
}

fn setting(key: &'static str, value: impl Into<Value>, why: impl Into<String>, evidence: Evidence) -> Setting {
    Setting {
        key,
        value: value.into(),
        after_fix: None,
        applied_by_default: true,
        why: why.into(),
        evidence,
        status: Level::Ok,
        fix: None,
        overridden_by: None,
        pinned: None,
    }
}

impl Setting {
    fn needs(mut self, status: Level, fix: Option<Fix>, after_fix: Option<Value>) -> Setting {
        (self.status, self.fix, self.after_fix) = (status, fix, after_fix);
        self
    }
}

/// What a host should run Android devices with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recommendation {
    /// `linux-x86_64-kvm-headless`, `macos-arm64`, ...: the class, what runs the guest and the place, on Linux.
    pub host_class: String,
    /// Whether `emu` boots a guest here; null where it couldn't be asked.
    pub supported: Option<bool>,
    /// Why it doesn't, or what isn't known.
    pub why: Option<String>,
    /// What to run instead where it doesn't.
    pub instead: Option<String>,
    pub fix: Option<Fix>,
    /// Empty where it boots none.
    pub settings: Vec<Setting>,
    /// The command line that asks Google's emulator for the nearest thing. Null where simee boots no guest.
    pub stock_equivalent: Option<String>,
}

const ONE_DEVICE: &str = "docs/benchmarks.md#linux-with-kvm-simees-x86-board-qemu-and-the-sdk-emulator-one-device";
const NO_KVM: &str = "docs/benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841";
const BOTH_SWIFTSHADER: &str = "docs/benchmarks.md#both-on-swiftshader";
const MAC_RENDERERS: &str = "docs/research/renderers.md#recommendation-defaults-per-api";

const PROVISION_RENDERER: &str = "emu -provision-renderer";
/// Where Android can run on a host that boots no guest.
const OTHER_HOSTS: &str = "boot devices on an Apple silicon Mac or an x86_64 Linux host (with KVM or without). Unit tests that need Android's \
     runtime and no device run there too, with `host_test`";

fn command(c: impl Into<String>) -> Option<Fix> {
    Some(Fix::Command { command: c.into() })
}

fn doc(d: &str) -> Option<Fix> {
    Some(Fix::Doc { doc: d.to_owned() })
}

/// What runs the guest, or why nothing does, or that it isn't known.
enum Runs {
    By(&'static str, Setting),
    Nothing(String),
    Unknown(Setting),
}

/// What this host should run Android devices with.
pub fn recommend(f: &Facts) -> Recommendation {
    let mut host_class = f.class.to_string();
    let unsupported = |host_class, why: String, instead: &str, fix| Recommendation {
        host_class,
        supported: Some(false),
        why: Some(why),
        instead: Some(instead.to_owned()),
        fix,
        settings: Vec::new(),
        stock_equivalent: None,
    };
    if !f.class.boots_guests() {
        return unsupported(host_class, no_guests(f), OTHER_HOSTS, None);
    }
    let runs = accel(f);
    if f.class.is_linux() {
        match &runs {
            Runs::By(name, _) => host_class.push_str(if *name == "kvm" { "-kvm" } else { "-no-kvm" }),
            Runs::Nothing(_) => host_class.push_str("-no-kvm"),
            Runs::Unknown(_) => {}
        }
        host_class.push('-');
        host_class.push_str(f.place.as_str());
    }
    let (accel, name) = match runs {
        Runs::By(name, row) => (row, Some(name)),
        Runs::Unknown(row) => (row, None),
        Runs::Nothing(why) => return unsupported(host_class, why, OTHER_HOSTS, kvm_fix(f)),
    };
    let own_lavapipe = matches!(&f.renderer, Ok(Some(r)) if r.drivers.own_lavapipe);
    let gpu = gpu(f, name);
    let stock_gpu = gpu.value.as_str().map(str::to_owned);
    let mut settings = vec![accel, gpu, renderer_source(f)];
    if f.class.is_linux() {
        if own_lavapipe {
            settings.push(x11_libs(f));
        }
        settings.push(external_memory(f));
    }
    settings.push(guest_egl(f));
    if f.class.is_linux() {
        settings.push(huge_pages(f));
    }
    let new = crate::NewAvd::new("", "");
    settings.push(setting(
        "memory_mb",
        new.ram_mb,
        "what simee gives a new phone. An AVD's own hw.ramSize wins",
        estimate("the size the benchmarks ran with; other sizes weren't compared"),
    ));
    let cores = cores(f.cpus, new.cores);
    let stock = name.map(|name| stock_equivalent(f, name, stock_gpu.as_deref(), new.ram_mb, &cores.value));
    settings.push(cores);
    settings.push(devices_that_fit(f));
    for s in &mut settings {
        let var = decided_by(s.key, |var| f.overrides.iter().find(|(v, _)| *v == var).map(|(_, value)| value.clone()));
        s.overridden_by = var.map(|(var, value)| format!("{var}={value}"));
        pin(f, s);
    }
    Recommendation {
        host_class,
        supported: name.map(|_| true),
        why: name.is_none().then(|| "no `emu` answered, so whether a guest can run here isn't known".to_owned()),
        instead: None,
        fix: None,
        settings,
        stock_equivalent: stock,
    }
}

/// Sets a row's pin, and fails the row where a boot can't have the pinned value: what it asks for then stops the boot, as the same
/// flag or variable would.
fn pin(f: &Facts, s: &mut Setting) {
    let Some((pinned, value)) = f.pinned.as_ref().and_then(|p| Some((p, p.pins.get(s.key)?))) else { return };
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    // The driver is one of the renderer that loads, which may be pinned too.
    let renderer = f.pinned_renderer.as_ref().unwrap_or(&f.renderer).as_ref().ok().and_then(Option::as_ref);
    // The pin in the row's words.
    let asked = match (s.key, value.as_str()) {
        ("accel", Some("auto")) => s.value.clone(),
        ("accel", Some("on")) if f.class.is_linux() => "kvm".into(),
        ("accel", Some("on")) => "hvf".into(),
        ("accel", Some(_)) => "own_cpu".into(),
        ("gpu", Some(mode)) => {
            let drivers = renderer.map(|r| r.drivers).unwrap_or_default();
            pick::gpu(f.class, Some(mode), None, drivers, Vec::new).0.backend.name().into()
        }
        _ => value.clone(),
    };
    let best = s.after_fix.clone().unwrap_or_else(|| s.value.clone());
    let auto = s.key == "accel" && value == "auto";
    let differs = !best.is_null() && asked != best && !auto;
    // KVM and a renderer asked for by name are that or nothing; so are the libraries of a driver, and DmaBuf's device.
    let stops = !auto
        && s.overridden_by.is_none()
        && match s.key {
            "accel" => (asked == "kvm" && s.value == "own_cpu") || (asked == "own_cpu" && matches!(f.own_cpu, Some(Err(_)))),
            "renderer_source" => matches!(f.pinned_renderer, Some(Err(_))),
            // Google's lavapipe loads where simee's isn't installed.
            "gpu" => {
                let lacks = |r: &Renderer| r.drivers.own_lavapipe && r.missing.as_ref().is_some_and(|m| !m.is_empty());
                f.class.is_linux() && value == "lavapipe" && renderer.is_some_and(lacks)
            }
            "external_memory" => asked == "DmaBuf" && f.udmabuf.is_err(),
            _ => false,
        };
    let mut why = Vec::new();
    if differs {
        let known = match &s.evidence {
            Evidence::Measured { doc } => format!("which was measured ({doc})"),
            Evidence::Probe { .. } => format!("because {}", s.why),
            Evidence::Estimate { .. } => "and neither is known to be better: nothing here compared them".to_owned(),
        };
        why.push(format!("simee would pick {}, {known}", text(&best)));
    }
    if stops {
        let because = match &f.pinned_renderer {
            Some(Err(e)) if s.key == "renderer_source" => format!(": {e}"),
            _ => String::new(),
        };
        why.push(format!("a boot with it stops with an error on this host as it is{because}"));
        s.status = Level::Fail;
    }
    if let Some(var) = &s.overridden_by {
        why.push(format!("{var} wins over it"));
    }
    let why = (!why.is_empty()).then(|| why.join("; "));
    s.pinned = Some(Pin { value, file: pinned.file.display().to_string(), differs, why });
}

/// Why `emu` boots no guest on a class it isn't built to.
fn no_guests(f: &Facts) -> String {
    match f.class {
        HostClass::MacosX86_64 => {
            "simee boots Android guests on Apple silicon Macs only: it has no backend for an Intel Mac's hypervisor (#242)".to_owned()
        }
        HostClass::WindowsArm64 => "simee ships no arm64 Windows build of `emu` yet".to_owned(),
        _ => {
            let state = f.whpx.as_ref().map_or_else(
                || "The Windows Hypervisor Platform's state couldn't be read".to_owned(),
                |s| format!("The Windows Hypervisor Platform here: {}", s.trim_end_matches('.')),
            );
            format!("booting an Android guest on Windows isn't supported yet (#2250). {state}")
        }
    }
}

/// The fix for a KVM this process can't use.
fn kvm_fix(f: &Facts) -> Option<Fix> {
    match f.kvm {
        _ if f.place == Place::Container => doc("docs/install.md#linux-a-container-image"),
        Some(Kvm { present: true, accessible: false }) => command("sudo usermod -aG kvm $USER   # then log out and in again"),
        _ => doc("docs/install.md#linux-android-with-kvm"),
    }
}

fn no_kvm(why: WhyOwn) -> String {
    match why {
        WhyOwn::NoKvm(why) => why,
        WhyOwn::AccelOff => "-accel off".to_owned(),
    }
}

fn accel(f: &Facts) -> Runs {
    let unknown = |what: &str| {
        let why = format!("{what} couldn't be asked: no `emu` answered `-accel-check`");
        Runs::Unknown(setting("accel", Value::Null, why, probe("emu -accel-check")).needs(Level::Warn, None, None))
    };
    match f.class {
        HostClass::LinuxX86_64 => {
            let (Some(kvm), Some(own)) = (f.hypervisor.clone(), f.own_cpu.clone()) else { return unknown("KVM and simee's own CPU") };
            match pick::accel(None, || kvm, || own) {
                Ok(Accel::Kvm) => {
                    let why = "/dev/kvm opens and has what simee's x86 board needs. The measurements are of one phone on it";
                    Runs::By("kvm", setting("accel", "kvm", why, Evidence::Measured { doc: ONE_DEVICE }))
                }
                Ok(Accel::Own(why)) => {
                    let why = no_kvm(why);
                    let why =
                        format!("simee's own x86-64 CPU runs the guest, several times slower than KVM: {}", why.trim_end_matches('.'));
                    let row = setting("accel", "own_cpu", why, Evidence::Measured { doc: NO_KVM });
                    Runs::By("own_cpu", row.needs(Level::Warn, kvm_fix(f), Some("kvm".into())))
                }
                Err(NoAccel::KvmAsked(why)) => Runs::Nothing(why),
                Err(NoAccel::Neither(why, own)) => Runs::Nothing(format!(
                    "nothing here runs an x86_64 guest. KVM: {}. simee's own x86-64 CPU: {}",
                    no_kvm(why).trim_end_matches('.'),
                    own.trim_end_matches('.')
                )),
            }
        }
        HostClass::LinuxArm64 => match &f.hypervisor {
            None => unknown("KVM"),
            Some(Ok(())) => {
                let why = "/dev/kvm opens and has what the board needs. No Android image has been booted on arm64 KVM hardware yet";
                Runs::By("kvm", setting("accel", "kvm", why, probe("emu -accel-check")).needs(Level::Info, None, None))
            }
            Some(Err(why)) => Runs::Nothing(format!(
                "arm64 Linux boots guests on KVM alone (simee's own CPU is x86-64), and KVM can't be used: {}",
                why.trim_end_matches('.')
            )),
        },
        _ => match &f.hypervisor {
            None => unknown("Hypervisor.framework"),
            Some(Ok(())) => {
                let why = "Hypervisor.framework runs the guest on this Mac's own cores, and there is no other way here";
                Runs::By("hvf", setting("accel", "hvf", why, probe("emu -accel-check")))
            }
            Some(Err(why)) => Runs::Nothing(format!("Hypervisor.framework can't run a guest: {}", why.trim_end_matches('.'))),
        },
    }
}

/// The row for the Vulkan driver, on a guest that `accel` runs.
fn gpu(f: &Facts, accel: Option<&str>) -> Setting {
    let renderer = match &f.renderer {
        Ok(Some(r)) => r,
        Ok(None) => {
            return setting(
                "gpu",
                Value::Null,
                "no renderer is installed, and Android doesn't finish booting without one",
                probe("the SDK's folders"),
            )
            .needs(Level::Fail, command(PROVISION_RENDERER), None);
        }
        Err(why) => {
            return setting("gpu", Value::Null, format!("no renderer: {why}"), probe("the SDK's folders")).needs(Level::Fail, None, None);
        }
    };
    let missing = renderer.missing.clone().unwrap_or_default();
    let (choice, _) = pick::gpu(f.class, None, None, renderer.drivers, || missing.clone());
    let name = choice.backend.name();
    if f.class.is_macos() {
        let why = "the Mac's GPU, through MoltenVK (KosmicKrisp for API 35); a boot moves to lavapipe where MoltenVK doesn't start. \
                   lavapipe takes far more CPU and memory";
        return setting("gpu", name, why, Evidence::Measured { doc: MAC_RENDERERS });
    }
    let cpu = if f.place == Place::Gpu {
        "simee has no GPU backend on Linux yet, so this host's GPU stays unused and the CPU draws"
    } else {
        "simee has no GPU backend on Linux yet, so the CPU draws"
    };
    // Compared on x86_64 Linux with KVM only.
    let compared = if f.class == HostClass::LinuxX86_64 && accel == Some("kvm") {
        Evidence::Measured { doc: BOTH_SWIFTSHADER }
    } else {
        estimate("lavapipe and SwiftShader were compared on x86_64 Linux with KVM only")
    };
    if choice.backend == Backend::Lavapipe {
        return setting("gpu", name, format!("{cpu}; simee's lavapipe drops far fewer frames than SwiftShader"), compared);
    }
    let lavapipe = Some(Backend::Lavapipe.name().into());
    if renderer.drivers.own_lavapipe {
        let why = format!(
            "{cpu}, and simee's lavapipe can't load without {}: a boot falls back to SwiftShader, which is slower",
            missing.join(", ")
        );
        return setting("gpu", name, why, compared).needs(Level::Warn, libraries_fix(&missing), lavapipe);
    }
    let why = format!("{cpu}, and the renderer that loads has no lavapipe of simee's: a boot runs SwiftShader, which is slower");
    setting("gpu", name, why, compared).needs(Level::Warn, command(PROVISION_RENDERER), lavapipe)
}

fn libraries_fix(missing: &[String]) -> Option<Fix> {
    pick::install_libraries(missing).map(|c| Fix::Command { command: c }).or_else(|| doc("docs/android.md#rendering-modes"))
}

fn renderer_source(f: &Facts) -> Setting {
    let from = probe("the SDK's folders");
    let best = if f.class.prefers_own_renderer() { Source::Fork } else { Source::Prebuilt };
    let better = || Some(best.as_str().into());
    match &f.renderer {
        Err(why) => setting("renderer_source", Value::Null, why.clone(), from).needs(Level::Fail, None, better()),
        Ok(None) => setting("renderer_source", Value::Null, "no renderer is installed", from).needs(
            Level::Fail,
            command(PROVISION_RENDERER),
            better(),
        ),
        Ok(Some(r)) if r.source == best => {
            let why = "simee's own renderer: it carries simee's fixes, and on Linux simee's lavapipe";
            setting("renderer_source", r.source.as_str(), why, from)
        }
        Ok(Some(r)) if r.source == Source::Named => {
            let why = "SIMEE_RENDERER names the directory it loads from, so what is installed isn't looked at";
            setting("renderer_source", r.source.as_str(), why, from).needs(Level::Info, None, better())
        }
        Ok(Some(r)) => {
            let why = "simee's own renderer is the one for this host, and Google's loads: simee's isn't installed, or SIMEE_RENDERER_SOURCE names Google's";
            setting("renderer_source", r.source.as_str(), why, from).needs(Level::Warn, command(PROVISION_RENDERER), better())
        }
    }
}

/// The host libraries simee's lavapipe links.
fn x11_libs(f: &Facts) -> Setting {
    let from = probe("ldd");
    let missing = match &f.renderer {
        Ok(Some(r)) => r.missing.as_deref(),
        _ => None,
    };
    match missing {
        None => setting("x11_libs", Value::Null, "`ldd` couldn't be asked which libraries of simee's lavapipe this host has", from).needs(
            Level::Info,
            None,
            None,
        ),
        Some([]) => {
            setting("x11_libs", "present", "simee's lavapipe links the host's X11 and xcb libraries, with or without an X server", from)
        }
        Some(missing) => {
            let then = if f.class == HostClass::LinuxX86_64 {
                "without them a boot falls back to SwiftShader, which is slower"
            } else {
                "without them the renderer doesn't start, and arm64 Linux has no SwiftShader to fall back to"
            };
            let level = if f.class == HostClass::LinuxX86_64 { Level::Warn } else { Level::Fail };
            let mut row =
                setting("x11_libs", format!("missing: {}", missing.join(", ")), format!("simee's lavapipe links them; {then}"), from)
                    .needs(level, libraries_fix(missing), Some("present".into()));
            row.applied_by_default = false;
            row
        }
    }
}

/// The renderer feature that picks how Vulkan memory is shared with the guest.
const MEMORY_MODE: &str = "VulkanExternalMemoryMode:";

fn external_memory(f: &Facts) -> Setting {
    let udmabuf = match &f.udmabuf {
        Ok(()) => "which opens here".to_owned(),
        Err(why) => format!("which doesn't open here ({why})"),
    };
    let why = format!(
        "what simee's lavapipe and SwiftShader both offer. DmaBuf (EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf) needs \
         /dev/udmabuf on lavapipe, {udmabuf}"
    );
    let row = setting("external_memory", "OpaqueFd", why, probe("/dev/udmabuf"));
    let asks_dma_buf = f.overrides.iter().any(|(var, v)| *var == "EMU_RENDERER_FEATURES" && v.contains("VulkanExternalMemoryMode:DmaBuf"));
    if asks_dma_buf && f.udmabuf.is_err() {
        return row.needs(Level::Fail, command("unset EMU_RENDERER_FEATURES   # or give this user /dev/udmabuf"), None);
    }
    row
}

fn guest_egl(f: &Facts) -> Setting {
    let from = probe("the installed system images");
    if f.images.is_empty() {
        let why = format!("it goes by the system image, and none for {} is installed", f.class.guest_abi());
        let install = Fix::Method {
            method: "tooling_install",
            params: json!({"platform": "android", "api": 36, "abi": f.class.guest_abi(), "items": ["system-image"]}),
        };
        return setting("guest_egl", Value::Null, why, from).needs(Level::Info, Some(install), None);
    }
    let boots = |i: &Image| pick::too_old(i.api).is_none() && !i.lacks_host_gl;
    let rows: Vec<Value> = f.images.iter().map(|i| json!({"image": i.id, "api": i.api, "egl": i.egl, "boots": boots(i)})).collect();
    let not = f.images.iter().filter(|i| !boots(i)).count();
    let mut why = "each image gets its own ANGLE where that draws right, which lets the renderer run without GL, and the GLES encoder \
                   (`emulation`) where it doesn't"
        .to_owned();
    if not > 0 {
        why.push_str(&format!("; {not} of these images can't boot here"));
    }
    let level = if not == 0 { Level::Ok } else { Level::Info };
    setting("guest_egl", rows, why, from).needs(level, None, None)
}

fn huge_pages(f: &Facts) -> Setting {
    let on = pick::huge_pages(None, false);
    let from = "/sys/kernel/mm/transparent_hugepage/enabled; the effect on a guest isn't measured (docs/benchmarks-pending.md)";
    let asks = "guest memory asks for transparent huge pages unless a balloon is on (`-thp`), pinned `on` or not";
    let value = if on { "on" } else { "off" };
    match f.thp.as_deref() {
        Some("never") => setting("huge_pages", value, format!("{asks}, but this kernel gives none (`never`)"), estimate(from)).needs(
            Level::Info,
            command("echo madvise | sudo tee /sys/kernel/mm/transparent_hugepage/enabled"),
            None,
        ),
        Some(mode) => setting("huge_pages", value, format!("{asks}, and this kernel gives them (`{mode}`)"), estimate(from)),
        None => setting("huge_pages", value, format!("{asks}; whether this kernel gives them couldn't be read"), estimate(from)),
    }
}

/// The vCPUs of a new phone, or this host's where it has fewer.
fn cores(host: Option<u32>, new: u32) -> Setting {
    match host {
        Some(cpus) if cpus < new => {
            let why = format!("this host has fewer CPUs than the {new} vCPUs simee gives a new phone, which would share them");
            let mut row = setting("cores", cpus, why, estimate("the host's CPU count; not measured")).needs(Level::Info, None, None);
            row.applied_by_default = false;
            row
        }
        _ => setting(
            "cores",
            new,
            "what simee gives a new phone. An AVD's own hw.cpu.ncore wins",
            estimate("the count the benchmarks ran with; others weren't compared"),
        ),
    }
}

fn devices_that_fit(f: &Facts) -> Setting {
    let from = "admission's figures for a phone that hasn't been seen running (docs/farm.md), and this host's memory and load now";
    let mut row = match &f.fit {
        None => {
            setting("devices_that_fit", Value::Null, "this host's memory couldn't be read", estimate(from)).needs(Level::Info, None, None)
        }
        Some(fit) => {
            let mut why = if fit.devices >= fit.asked {
                "at least this many more phones, booted one at a time: more weren't asked about".to_owned()
            } else {
                "how many more phones admission would start now, booted one at a time. A plan, not a promise".to_owned()
            };
            if let Some(stop) = &fit.stopped_by {
                why.push_str(&format!(". What stops the next one: {stop}"));
            }
            setting("devices_that_fit", fit.devices, why, estimate(from))
        }
    };
    // Admission holds a boot that doesn't fit; nothing starts this many.
    row.applied_by_default = false;
    row
}

/// The nearest command line for the SDK's emulator.
fn stock_equivalent(f: &Facts, accel: &str, gpu: Option<&str>, memory_mb: u64, cores: &Value) -> String {
    let mut line = format!("emulator -avd NAME -accel {}", if accel == "own_cpu" { "off" } else { "on" });
    if let Some(gpu) = gpu {
        line.push_str(&format!(" -gpu {}", if gpu == "swiftshader" { "swiftshader_indirect" } else { gpu }));
    }
    if !f.display {
        line.push_str(" -no-window");
    }
    line.push_str(&format!(" -memory {memory_mb} -cores {cores}"));
    line
}

#[cfg(any(test, feature = "testing"))]
pub mod fixtures;
#[cfg(test)]
mod tests;
