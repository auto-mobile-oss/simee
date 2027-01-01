//! `-gpu` modes and the AVD's `hw.gpu.mode`: which Vulkan ICD gfxstream runs on.
//!
//! The mode names are the stock emulator's. SDK images ship no guest renderer (no
//! API 34-37 image carries one), so `guest`, `software`, `off` and `none` can't render in the
//! guest; like stock, they fall back to lavapipe and say so. A guest with no renderer at all
//! never finishes booting: its hwcomposer needs the host connection (#2270).

/// Every mode `-gpu` accepts, stock's current names first, then its legacy ones.
pub const MODES: &[&str] =
    &["auto", "host", "software", "lavapipe", "swiftshader", "swangle", "off", "none", "swiftshader_indirect", "angle_indirect", "guest"];

/// What the mode runs the renderer on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// The host GPU (MoltenVK on macOS, the system's driver on Linux and Windows), falling back to software if it fails on this machine.
    Host,
    SwiftShader,
    Lavapipe,
}

impl Backend {
    /// The `-gpu` mode that names it: `host`, `swiftshader` or `lavapipe`.
    pub const fn name(self) -> &'static str {
        match self {
            Backend::Host => "host",
            Backend::SwiftShader => "swiftshader",
            Backend::Lavapipe => "lavapipe",
        }
    }
}

/// The decision for one boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuChoice {
    pub backend: Backend,
    /// The mode asked for in-guest rendering, which images can't do: print stock's fallback notice.
    pub guest_fallback: bool,
    /// A notice to print once before the boot (a mode this host can't run was swapped).
    pub notice: Option<&'static str>,
}

/// Stock's notice when an AVD wants in-guest rendering and the image can't (adapted).
pub const GUEST_FALLBACK_NOTICE: &str = "emu: Your AVD has been configured with an in-guest renderer, but the system image \
     does not support guest rendering. Falling back to 'lavapipe' mode.";

/// Why `-gpu swiftshader` is refused on macOS hosts. The SDK's SwiftShader ICD aborts the
/// renderer at init there ("Failed to find memory type for ColorBuffers", 6 of 6 boots on API 30
/// and 36, #397): it exposes no memory type the ColorBuffer allocator accepts.
pub const SWIFTSHADER_REFUSAL: &str = "-gpu swiftshader isn't supported on macOS hosts (the renderer aborts at init with \
     \"Failed to find memory type for ColorBuffers\"): use -gpu lavapipe";

/// Notice when `hw.gpu.mode` asks for SwiftShader on a macOS host and lavapipe runs instead.
pub const SWIFTSHADER_FALLBACK_NOTICE: &str = "emu: hw.gpu.mode=swiftshader isn't supported on macOS hosts (the renderer aborts at \
     init). Falling back to 'lavapipe' mode.";

/// Parse a `-gpu` argument; an unknown name is an error that lists the valid ones.
pub fn parse_flag(mode: &str) -> Result<(), String> {
    parse_flag_on(mode, cfg!(target_os = "macos"))
}

fn parse_flag_on(mode: &str, macos: bool) -> Result<(), String> {
    // Only the literal name is refused: `swiftshader_indirect` is the legacy name tools (AutoMobile's
    // harness launch line) hard-code, so it falls back in `resolve_on` instead of failing them.
    if macos && mode == "swiftshader" {
        return Err(SWIFTSHADER_REFUSAL.to_string());
    }
    if MODES.contains(&mode) { Ok(()) } else { Err(format!("unknown -gpu mode '{mode}'; valid modes: {}", MODES.join(", "))) }
}

fn choose(mode: &str) -> Option<GpuChoice> {
    let (backend, guest_fallback) = match mode {
        "auto" | "host" => (Backend::Host, false),
        "swiftshader" | "swiftshader_indirect" => (Backend::SwiftShader, false),
        "lavapipe" | "swangle" | "angle_indirect" => (Backend::Lavapipe, false),
        // Stock prints the in-guest renderer notice for `-gpu off` too and boots on lavapipe.
        "software" | "guest" | "off" | "none" => (Backend::Lavapipe, true),
        _ => return None,
    };
    Some(GpuChoice { backend, guest_fallback, notice: None })
}

/// Resolve the mode: the `-gpu` flag beats the AVD's `hw.gpu.mode`. An `off` or `none` in
/// `config.ini` (and any name this doesn't know) keeps the default, the host renderer; only the
/// flag asks for software rendering that way.
pub fn resolve(flag: Option<&str>, config_mode: Option<&str>) -> GpuChoice {
    resolve_on(flag, config_mode, System::host())
}

/// The host a boot runs on: the mode table differs per system, and passing it keeps every row
/// testable on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    MacOs,
    Linux,
    Other,
}

impl System {
    pub const fn host() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// Notice on Linux when a software mode other than lavapipe runs SwiftShader: the SDK's lavapipe
/// crashes `emu` around the end of boot there (#4033), so only `lavapipe` itself runs it.
pub const LINUX_SOFTWARE_NOTICE: &str = "emu: this mode runs SwiftShader with this renderer; only -gpu lavapipe (or \
     hw.gpu.mode=lavapipe) runs its lavapipe, which can crash late in boot (#4033)";

/// The mode Linux's tables go by: the flag, else the AVD's `hw.gpu.mode` where it names one (`off`,
/// `none` and unknown names keep the default).
fn linux_mode<'a>(flag: Option<&'a str>, config_mode: Option<&'a str>) -> Option<&'a str> {
    flag.or_else(|| config_mode.filter(|m| !matches!(*m, "off" | "none") && choose(m).is_some()))
}

/// The notice for `-gpu host` on Linux when the host's GPU can't draw for the guest and the default driver runs instead: `why` is
/// what the probe found ([`crate::pick`]'s callers run it in a child process). Linux's `auto` never goes to the GPU.
pub fn host_fallback_notice(why: &str, software: &str) -> String {
    format!("emu: -gpu host: {why}; running {software} (software Vulkan) instead")
}

/// Notice on arm64 Linux when SwiftShader is asked for and the renderer comes without it.
pub const KVM_NO_SWIFTSHADER_NOTICE: &str = "emu: this renderer has no SwiftShader (arm64 Linux gets lavapipe alone); running lavapipe";

/// The driver where the renderer carries simee's lavapipe (#4160): lavapipe for the default and
/// every mode, except SwiftShader where it is asked for by name and the renderer has it
/// (`swiftshader_ships`). arm64 Linux always goes by this table, x86_64 Linux when that lavapipe
/// can load; otherwise [`resolve`]'s Linux table applies, which defaults to SwiftShader.
pub fn resolve_lavapipe(flag: Option<&str>, config_mode: Option<&str>, swiftshader_ships: bool) -> GpuChoice {
    let asked = linux_mode(flag, config_mode).and_then(choose);
    let lavapipe = |notice| GpuChoice { backend: Backend::Lavapipe, guest_fallback: asked.is_some_and(|c| c.guest_fallback), notice };
    match asked.map(|c| c.backend) {
        Some(Backend::SwiftShader) if swiftshader_ships => GpuChoice { backend: Backend::SwiftShader, guest_fallback: false, notice: None },
        Some(Backend::SwiftShader) => lavapipe(Some(KVM_NO_SWIFTSHADER_NOTICE)),
        // Only by name: `auto` stays on lavapipe until the GPU path is measured on real hardware. The caller probes the host's
        // driver, and runs the default driver ([`resolve_lavapipe`] with no mode) when it can't draw.
        Some(Backend::Host) if linux_mode(flag, config_mode) == Some("host") => {
            GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None }
        }
        _ => lavapipe(None),
    }
}

/// Linux's table where simee's lavapipe isn't in the renderer: `lavapipe` runs lavapipe; `auto` and the default run SwiftShader; `host`
/// is the host's GPU, and every other software mode runs SwiftShader with a notice.
fn linux(flag: Option<&str>, config_mode: Option<&str>) -> GpuChoice {
    let mode = linux_mode(flag, config_mode);
    let swift = |notice| GpuChoice { backend: Backend::SwiftShader, guest_fallback: false, notice };
    match mode {
        Some("lavapipe") => GpuChoice { backend: Backend::Lavapipe, guest_fallback: false, notice: None },
        None | Some("auto" | "swiftshader" | "swiftshader_indirect") => swift(None),
        Some("host") => GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None },
        Some(_) => swift(Some(LINUX_SOFTWARE_NOTICE)),
    }
}

/// [`resolve`] for `system`, so every system's table is testable on any host.
pub fn resolve_on(flag: Option<&str>, config_mode: Option<&str>, system: System) -> GpuChoice {
    if system == System::Linux {
        return linux(flag, config_mode);
    }
    let macos = system == System::MacOs;
    let host = GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None };
    let choice = match flag {
        Some(f) => choose(f).unwrap_or(host),
        None => match config_mode.and_then(choose) {
            Some(c) if !matches!(config_mode, Some("off" | "none")) => c,
            _ => host,
        },
    };
    // `parse_flag` refuses the explicit flag up front; a config default (or a flag that skipped
    // it) is swapped for lavapipe instead of aborting at renderer init.
    if macos && choice.backend == Backend::SwiftShader {
        return GpuChoice { backend: Backend::Lavapipe, guest_fallback: false, notice: Some(SWIFTSHADER_FALLBACK_NOTICE) };
    }
    choice
}

/// Why a guest draws with the host's GL on a host that has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoGl {
    /// Its image can't draw everything on its own ANGLE: what is wrong there.
    Image(&'static str),
    /// The same of a kind of image that no newer one fixes.
    Kind(&'static str),
    /// Its own ANGLE would draw, and this setting takes it off that.
    Asked(&'static str),
}

/// Why a boot can't reach `sys.boot_completed` for want of the host renderer (Android's
/// hwcomposer needs it, #2270), as the one line emu exits with, naming the fix; `None` when
/// nothing here stops it. `no_gl`: the guest draws with the host's GL (its GLES isn't ANGLE) and the
/// host's renderer runs without it, as on arm64 Linux (#2239). `sdk_root` is the SDK the renderer was looked for in. Every `-gpu` mode needs the renderer: `off` and
/// `none` render on its lavapipe. `-no-renderer` boots anyway, for a boot that stops short.
pub fn renderer_gap(has_renderer: bool, no_gl: Option<NoGl>, sdk_root: Option<&std::path::Path>) -> Option<String> {
    match no_gl {
        Some(NoGl::Image(fault)) => {
            return Some(format!(
                "this image draws with the host's GL, which simee has none of on arm64 Linux (#2239), and {fault}. Android stops short of \
                 sys.boot_completed without graphics (#2270): use a newer image, API 35 or later (emu -provision 36), or an x86-64 host; {BOOT_ANYWAY}"
            ));
        }
        Some(NoGl::Kind(fault)) => {
            return Some(format!(
                "this image draws with the host's GL, which simee has none of on arm64 Linux (#2239), and {fault}. Android stops short of \
                 sys.boot_completed without graphics (#2270), and no image of this kind draws here: use a Mac or an x86-64 host; {BOOT_ANYWAY}"
            ));
        }
        Some(NoGl::Asked(setting)) => {
            return Some(format!(
                "{setting} makes this image draw with the host's GL, which simee has none of on arm64 Linux (#2239). Android stops short of \
                 sys.boot_completed without graphics (#2270): remove {setting} and the image draws on its own ANGLE; {BOOT_ANYWAY}"
            ));
        }
        None => {}
    }
    if has_renderer {
        return None;
    }
    let sdk = sdk_root.map_or_else(|| "no SDK (set ANDROID_HOME)".to_owned(), |p| p.display().to_string());
    Some(format!(
        "no gfxstream renderer for {sdk} (looked in its emulator/lib64, its simee/renderer and SIMEE_RENDERER), and \
         Android stops short of sys.boot_completed without one (#2270): install it with emu -provision-renderer; \
         {BOOT_ANYWAY}"
    ))
}

/// Why a boot on software Vulkan is refused on macOS: the renderer has to share the memory the guest maps
/// (#5219), and the one in `lib64` can't.
pub fn shared_memory_gap(backend: Backend, lib64: &std::path::Path, can_share: impl FnOnce() -> bool) -> Option<String> {
    (backend != Backend::Host && !can_share()).then(|| {
        format!(
            "software Vulkan on macOS needs a renderer that can share its memory with the guest, and the one in {} (Google's \
             37.2.13 or older) can't: install one that does with emu -provision-renderer, or use -gpu host",
            lib64.display()
        )
    })
}

/// How [`renderer_gap`]'s refusal is waived on purpose.
const BOOT_ANYWAY: &str = "-no-renderer boots without it anyway";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_cores_gpu_modes_are_these_modes() {
        assert_eq!(sim_core::android_hw::GPU_MODES, MODES);
    }

    #[test]
    fn only_software_vulkan_needs_a_renderer_that_shares_memory() {
        let lib64 = std::path::Path::new("/sdk/emulator/lib64");
        let why = shared_memory_gap(Backend::Lavapipe, lib64, || false).expect("refused");
        for want in ["emu -provision-renderer", "/sdk/emulator/lib64", "-gpu host"] {
            assert!(why.contains(want), "{want}: {why}");
        }
        assert!(!why.contains('\n'), "one line: {why}");
        assert_eq!(shared_memory_gap(Backend::Lavapipe, lib64, || true), None);
        assert_eq!(shared_memory_gap(Backend::Host, lib64, || panic!("read")), None, "Metal's memory");
    }

    #[test]
    fn a_boot_without_the_renderer_is_refused_with_the_fix_and_the_sdk() {
        let sdk = std::path::Path::new("/sdk/here");
        let why = renderer_gap(false, None, Some(sdk)).expect("refused");
        for want in ["emu -provision-renderer", "/sdk/here", "SIMEE_RENDERER", "-no-renderer", "boot_completed"] {
            assert!(why.contains(want), "{want}: {why}");
        }
        assert!(!why.contains('\n'), "one line, the last a launcher shows: {why}");
        assert!(renderer_gap(false, None, None).expect("refused").contains("ANDROID_HOME"));
    }

    #[test]
    fn a_boot_with_the_renderer_goes_ahead_unless_the_guest_needs_host_gl_the_host_lacks() {
        assert_eq!(renderer_gap(true, None, None), None);
        for has in [true, false] {
            let why = renderer_gap(has, Some(NoGl::Image("its own ANGLE is broken")), None).expect("refused");
            assert!(
                why.contains("#2239")
                    && why.contains("its own ANGLE is broken. ")
                    && why.contains("API 35 or later")
                    && why.contains("-no-renderer"),
                "{why}"
            );
            assert!(!why.contains('\n'), "{why}");
        }
        let why = renderer_gap(true, Some(NoGl::Kind("its own ANGLE is broken")), None).expect("refused");
        assert!(why.contains("its own ANGLE is broken. ") && why.contains("use a Mac") && !why.contains("newer image"), "{why}");
        let why = renderer_gap(true, Some(NoGl::Asked("EMU_GUEST_EGL")), None).expect("refused");
        assert!(why.contains("remove EMU_GUEST_EGL") && !why.contains("newer image") && !why.contains('\n'), "{why}");
    }

    #[test]
    fn simees_lavapipe_runs_every_mode_and_swiftshader_only_when_asked_and_present() {
        let lavapipe = |guest_fallback, notice| GpuChoice { backend: Backend::Lavapipe, guest_fallback, notice };
        for ships in [true, false] {
            for (f, c) in [(None, None), (Some("auto"), None), (None, Some("auto")), (None, Some("off")), (None, Some("mesa"))] {
                assert_eq!(resolve_lavapipe(f, c, ships), lavapipe(false, None), "{f:?} {c:?}");
            }
            for m in ["lavapipe", "swangle", "angle_indirect"] {
                assert_eq!(resolve_lavapipe(Some(m), None, ships), lavapipe(false, None), "{m}");
            }
            for m in ["software", "guest", "off", "none"] {
                assert_eq!(resolve_lavapipe(Some(m), None, ships), lavapipe(true, None), "{m}: stock's in-guest notice");
            }
            let host = GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None };
            assert_eq!(resolve_lavapipe(Some("host"), None, ships), host, "by name, the GPU is tried");
            assert_eq!(resolve_lavapipe(None, Some("host"), ships), host);
            assert_eq!(resolve_lavapipe(Some("lavapipe"), Some("host"), ships), lavapipe(false, None), "the flag wins");
            assert_eq!(resolve_lavapipe(Some("lavapipe"), Some("swiftshader"), ships), lavapipe(false, None), "the flag wins");
        }
        for m in ["swiftshader", "swiftshader_indirect"] {
            let swift = GpuChoice { backend: Backend::SwiftShader, guest_fallback: false, notice: None };
            assert_eq!(resolve_lavapipe(Some(m), None, true), swift, "{m}");
            assert_eq!(resolve_lavapipe(None, Some(m), true), swift, "{m}");
            assert_eq!(resolve_lavapipe(Some(m), None, false), lavapipe(false, Some(KVM_NO_SWIFTSHADER_NOTICE)), "{m}");
        }
    }

    #[test]
    fn every_stock_mode_parses_and_unknown_lists_them() {
        for m in MODES {
            assert!(parse_flag_on(m, false).is_ok(), "{m}");
            assert!(choose(m).is_some(), "{m} has no mapping");
        }
        let e = parse_flag("vulkan").expect_err("unknown mode");
        assert!(e.contains("'vulkan'") && e.contains("lavapipe") && e.contains("swangle"), "{e}");
    }

    #[test]
    fn modes_map_to_backends() {
        let b = |m| resolve_on(Some(m), None, System::Other).backend;
        assert_eq!(b("host"), Backend::Host);
        assert_eq!(b("swiftshader_indirect"), Backend::SwiftShader);
        assert_eq!(b("lavapipe"), Backend::Lavapipe);
        assert_eq!(b("swangle"), Backend::Lavapipe);
        assert!(!resolve_on(Some("lavapipe"), None, System::Other).guest_fallback);
    }

    #[test]
    fn guest_and_software_use_lavapipe_with_the_notice() {
        for m in ["guest", "software"] {
            assert_eq!(
                resolve_on(Some(m), None, System::Other),
                GpuChoice { backend: Backend::Lavapipe, guest_fallback: true, notice: None }
            );
            assert_eq!(
                resolve_on(None, Some(m), System::Other),
                GpuChoice { backend: Backend::Lavapipe, guest_fallback: true, notice: None }
            );
        }
    }

    /// Stock 37.2 with `-gpu off` on an API 33 image: "configured with an in-guest renderer ...
    /// Falling back to 'lavapipe' mode", then a normal boot. A guest with no renderer never
    /// finishes booting (its hwcomposer exits without the host connection, #2270).
    #[test]
    fn off_and_none_use_lavapipe_like_stock() {
        for m in ["off", "none"] {
            assert_eq!(
                resolve_on(Some(m), None, System::Other),
                GpuChoice { backend: Backend::Lavapipe, guest_fallback: true, notice: None }
            );
            assert_eq!(resolve_on(Some(m), None, System::MacOs), resolve_on(Some(m), None, System::Other));
        }
    }

    #[test]
    fn flag_beats_config() {
        assert_eq!(
            resolve_on(Some("host"), Some("guest"), System::Other),
            GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None }
        );
        assert_eq!(resolve_on(Some("swiftshader"), Some("software"), System::Other).backend, Backend::SwiftShader);
        assert_eq!(resolve_on(Some("off"), Some("auto"), System::Other).backend, Backend::Lavapipe);
    }

    #[test]
    fn explicit_swiftshader_is_refused_on_macos() {
        let e = parse_flag_on("swiftshader", true).expect_err("refused on macOS");
        assert!(e.contains("isn't supported on macOS") && e.contains("-gpu lavapipe"), "{e}");
        assert!(parse_flag_on("swiftshader", false).is_ok(), "stays valid elsewhere");
        // The legacy name tools hard-code parses and falls back instead.
        assert!(parse_flag_on("swiftshader_indirect", true).is_ok());
    }

    #[test]
    fn config_swiftshader_falls_back_to_lavapipe_on_macos_with_a_notice() {
        for m in ["swiftshader", "swiftshader_indirect"] {
            let c = resolve_on(None, Some(m), System::MacOs);
            assert_eq!(c.backend, Backend::Lavapipe, "{m}");
            assert!(c.notice.is_some_and(|n| n.contains("lavapipe")), "{m}");
            let c = resolve_on(Some(m), None, System::MacOs);
            assert_eq!(c.backend, Backend::Lavapipe, "a flag that slipped past parse_flag never reaches the ICD");
            assert!(c.notice.is_some());
            // Elsewhere SwiftShader is unchanged.
            assert_eq!(
                resolve_on(None, Some(m), System::Other),
                GpuChoice { backend: Backend::SwiftShader, guest_fallback: false, notice: None }
            );
        }
    }

    #[test]
    fn other_modes_are_the_same_on_macos() {
        for m in MODES.iter().filter(|m| !m.starts_with("swiftshader")) {
            assert_eq!(resolve_on(Some(m), None, System::MacOs), resolve_on(Some(m), None, System::Other), "{m}");
            assert_eq!(resolve_on(None, Some(m), System::MacOs), resolve_on(None, Some(m), System::Other), "{m}");
            assert!(parse_flag_on(m, true).is_ok(), "{m}");
            assert!(resolve_on(Some(m), None, System::MacOs).notice.is_none(), "{m}");
        }
    }

    #[test]
    fn linux_runs_lavapipe_only_when_asked_and_swiftshader_otherwise() {
        let on = |f, c| resolve_on(f, c, System::Linux);
        let swift = |notice| GpuChoice { backend: Backend::SwiftShader, guest_fallback: false, notice };
        let lavapipe = GpuChoice { backend: Backend::Lavapipe, guest_fallback: false, notice: None };
        assert_eq!(on(Some("lavapipe"), None), lavapipe);
        assert_eq!(on(None, Some("lavapipe")), lavapipe, "hw.gpu.mode counts");
        assert_eq!(on(Some("swiftshader"), Some("lavapipe")), swift(None), "the flag wins");
        assert_eq!(on(Some("lavapipe"), Some("auto")), lavapipe);
        for (f, c) in [(None, None), (Some("auto"), None), (None, Some("auto")), (Some("swiftshader_indirect"), None)] {
            assert_eq!(on(f, c), swift(None), "{f:?} {c:?}");
        }
        let host = GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None };
        assert_eq!(on(Some("host"), None), host);
        assert_eq!(on(None, Some("host")), host);
        for m in ["software", "swangle", "angle_indirect", "guest", "off", "none"] {
            assert_eq!(on(Some(m), None), swift(Some(LINUX_SOFTWARE_NOTICE)), "-gpu {m}");
        }
        for m in ["software", "swangle", "angle_indirect", "guest"] {
            assert_eq!(on(None, Some(m)), swift(Some(LINUX_SOFTWARE_NOTICE)), "hw.gpu.mode={m}");
        }
        // In config.ini `off` and `none` keep the default, as on every system.
        assert_eq!(on(None, Some("off")), swift(None));
        assert_eq!(on(None, Some("mesa")), swift(None));
        assert!(!LINUX_SOFTWARE_NOTICE.contains('\n'));
    }

    #[test]
    fn auto_never_goes_to_the_gpu_on_linux_and_the_fallback_says_why() {
        for ships in [true, false] {
            for (f, c) in [(None, None), (Some("auto"), None), (None, Some("auto"))] {
                assert_ne!(resolve_lavapipe(f, c, ships).backend, Backend::Host, "{f:?} {c:?}");
                assert_ne!(resolve_on(f, c, System::Linux).backend, Backend::Host, "{f:?} {c:?}");
            }
        }
        let n = host_fallback_notice("no Vulkan driver but llvmpipe", "lavapipe");
        assert_eq!(n, "emu: -gpu host: no Vulkan driver but llvmpipe; running lavapipe (software Vulkan) instead");
    }

    #[test]
    fn default_is_unchanged() {
        let host = GpuChoice { backend: Backend::Host, guest_fallback: false, notice: None };
        for system in [System::MacOs, System::Other] {
            assert_eq!(resolve_on(None, None, system), host);
            assert_eq!(resolve_on(None, Some("auto"), system), host);
            assert_eq!(resolve_on(None, Some("off"), system), host);
            assert_eq!(resolve_on(None, Some("mesa"), system), host);
        }
    }
}
