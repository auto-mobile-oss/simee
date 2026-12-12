//! A private X server for the Linux Desktop Head Unit (#2335): `--headless` still opens an SDL
//! window, so with no display to use the DHU runs under its own `Xvfb` with software rendering.
//! Pure logic only: whether one is needed, the `Xvfb` arguments (it picks its own display number), the
//! DHU's environment, the refusals when `Xvfb` or a library isn't installed. Spawning is `sim_android::dhu`'s.

/// The private screen: the DHU's largest resolution fits.
pub const SCREEN: &str = "1920x1080x24";
/// The package that provides `Xvfb` on Debian and Ubuntu.
pub const PACKAGE: &str = "xvfb";

/// Whether a private display is needed: a user-set `DISPLAY` or `WAYLAND_DISPLAY` (non-empty) is
/// used as it is.
pub fn needs_private(display: Option<&str>, wayland: Option<&str>) -> bool {
    let unset = |v: Option<&str>| v.is_none_or(|v| v.trim().is_empty());
    unset(display) && unset(wayland)
}

/// `Xvfb`'s arguments: no display number, so it takes the first free one itself and writes it
/// (then a newline) to `-displayfd` 1, its standard output, once it listens. Two starts at once
/// can't pick the same number this way, as picking and claiming are one step in the server. No TCP
/// listener, so nothing else on the host can reach it. There is no way to start the search above
/// a floor: Xvfb's `-displayfd` search always begins at `:0` (a positional `:N` turns it off and
/// pins `N`), so the server may take `:0` or `:1` when nothing else holds them.
pub fn args() -> Vec<String> {
    ["-displayfd", "1", "-screen", "0", SCREEN, "-nolisten", "tcp"].iter().map(|s| (*s).to_owned()).collect()
}

/// The display number in what `Xvfb` wrote to its `-displayfd`.
pub fn parse_display(line: &str) -> Option<u32> {
    line.trim().parse().ok()
}

/// The environment the DHU runs with on private display `n`.
pub fn env(n: u32) -> Vec<(&'static str, String)> {
    vec![("DISPLAY", format!(":{n}")), ("SDL_RENDER_DRIVER", "software".into()), ("LIBGL_ALWAYS_SOFTWARE", "1".into())]
}

/// The unix socket `Xvfb` makes for display `n`, which is there once it accepts clients.
pub fn socket(n: u32) -> String {
    format!("/tmp/.X11-unix/X{n}")
}

/// Why a start is refused when there is no display and no `Xvfb`.
pub fn missing() -> String {
    format!(
        "the Desktop Head Unit needs a display even with --headless, and neither DISPLAY nor WAYLAND_DISPLAY is set and `Xvfb` isn't \
         installed: install it (`sudo apt-get install {PACKAGE}`, or your distribution's Xvfb package) or set DISPLAY to a running X server"
    )
}

/// The shared libraries `ldd` reports as not found, for the DHU's start to refuse before it runs
/// and dies in the dynamic loader with no useful message.
pub fn missing_libraries(ldd: &str) -> Vec<String> {
    ldd.lines().filter_map(|l| l.split_once("=> not found").map(|(name, _)| name.trim().to_owned())).filter(|n| !n.is_empty()).collect()
}

/// Why a start is refused when the DHU's libraries are missing.
pub fn missing_libraries_message(libraries: &[String]) -> String {
    format!(
        "the Desktop Head Unit can't run: shared libraries it needs aren't installed: {} (install them with your distribution's package \
         manager, for example SDL2 and its dependencies; `ldd` on the DHU lists them)",
        libraries.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_display_is_used_as_it_is() {
        assert!(needs_private(None, None));
        assert!(needs_private(Some(""), Some(" ")));
        assert!(!needs_private(Some(":0"), None));
        assert!(!needs_private(None, Some("wayland-0")));
    }

    #[test]
    fn the_server_and_the_environment() {
        assert_eq!(args(), ["-displayfd", "1", "-screen", "0", "1920x1080x24", "-nolisten", "tcp"]);
        assert_eq!((parse_display("100\n"), parse_display(" 7 "), parse_display(""), parse_display("x")), (Some(100), Some(7), None, None));
        let env = env(100);
        assert!(env.contains(&("DISPLAY", ":100".to_owned())));
        assert!(env.contains(&("SDL_RENDER_DRIVER", "software".to_owned())));
        assert!(env.contains(&("LIBGL_ALWAYS_SOFTWARE", "1".to_owned())));
        assert_eq!(socket(100), "/tmp/.X11-unix/X100");
    }

    #[test]
    fn missing_libraries_are_the_not_found_lines() {
        let ldd = "\tlinux-vdso.so.1 (0x00007ffd)\n\tlibSDL2-2.0.so.0 => not found\n\tlibc.so.6 => /lib/libc.so.6 (0x1)\n\tlibpng16.so.16 => not found\n";
        assert_eq!(missing_libraries(ldd), ["libSDL2-2.0.so.0", "libpng16.so.16"]);
        assert!(missing_libraries("\tnot a dynamic executable\n").is_empty());
        assert!(missing_libraries_message(&["libSDL2-2.0.so.0".into()]).contains("libSDL2-2.0.so.0"));
    }

    #[test]
    fn the_refusal_names_the_reason_and_the_package() {
        let text = missing();
        assert!(text.contains("needs a display") && text.contains("apt-get install xvfb") && text.contains("DISPLAY"), "{text}");
    }
}
