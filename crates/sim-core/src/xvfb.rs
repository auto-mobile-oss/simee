//! A private X server for the Linux Desktop Head Unit (#2335): `--headless` still opens an SDL
//! window, so with no display to use the DHU runs under its own `Xvfb` with software rendering.
//! Pure logic only: whether one is needed, which display number is free, the `Xvfb` arguments, the
//! DHU's environment and the refusal when `Xvfb` isn't installed. Spawning is `sim_android::dhu`'s.

/// The first display number tried; low numbers belong to real sessions.
pub const FIRST_DISPLAY: u32 = 99;
/// How many numbers from [`FIRST_DISPLAY`] are tried before giving up.
pub const DISPLAY_TRIES: u32 = 100;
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

/// The display number a name in `/tmp/.X11-unix` (`X99`) or a lock file in `/tmp` (`.X99-lock`)
/// stands for.
fn taken(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(".X").or_else(|| name.strip_prefix('X'))?;
    rest.strip_suffix("-lock").unwrap_or(rest).parse().ok()
}

/// The first free display number, given the entry names of `/tmp/.X11-unix` and of `/tmp` (only
/// those that name a socket or a lock count). `None` when [`DISPLAY_TRIES`] numbers are all taken.
pub fn pick_display<S: AsRef<str>>(sockets: &[S], tmp_entries: &[S]) -> Option<u32> {
    let used: Vec<u32> = sockets.iter().chain(tmp_entries).filter_map(|n| taken(n.as_ref())).collect();
    (FIRST_DISPLAY..FIRST_DISPLAY + DISPLAY_TRIES).find(|n| !used.contains(n))
}

/// `Xvfb`'s arguments for display `n`: no TCP listener, so nothing else on the host can reach it.
pub fn args(n: u32) -> Vec<String> {
    [&format!(":{n}"), "-screen", "0", SCREEN, "-nolisten", "tcp"].iter().map(|s| (*s).to_owned()).collect()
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

/// Why a start is refused when every display number tried is taken.
pub fn exhausted() -> String {
    format!("no free X display number from :{FIRST_DISPLAY} to :{}: set DISPLAY to a running X server", FIRST_DISPLAY + DISPLAY_TRIES - 1)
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
    fn the_first_free_number_is_picked() {
        let none: [&str; 0] = [];
        assert_eq!(pick_display(&none, &none), Some(99));
        assert_eq!(pick_display(&["X99", "X0"], &none), Some(100));
        assert_eq!(pick_display(&none, &[".X99-lock", ".X100-lock", "other"]), Some(101));
        assert_eq!(pick_display(&["X99"], &[".X100-lock", ".X101-lock"]), Some(102));
        assert_eq!(pick_display(&["Xfoo", ".X99-locked"], &none), Some(99));
    }

    #[test]
    fn all_taken_is_none() {
        let all: Vec<String> = (FIRST_DISPLAY..FIRST_DISPLAY + DISPLAY_TRIES).map(|n| format!("X{n}")).collect();
        assert_eq!(pick_display(&all, &[]), None);
        assert!(exhausted().contains(":99") && exhausted().contains(":198"));
    }

    #[test]
    fn the_server_and_the_environment() {
        assert_eq!(args(100), [":100", "-screen", "0", "1920x1080x24", "-nolisten", "tcp"]);
        let env = env(100);
        assert!(env.contains(&("DISPLAY", ":100".to_owned())));
        assert!(env.contains(&("SDL_RENDER_DRIVER", "software".to_owned())));
        assert!(env.contains(&("LIBGL_ALWAYS_SOFTWARE", "1".to_owned())));
        assert_eq!(socket(100), "/tmp/.X11-unix/X100");
    }

    #[test]
    fn the_refusal_names_the_reason_and_the_package() {
        let text = missing();
        assert!(text.contains("needs a display") && text.contains("apt-get install xvfb") && text.contains("DISPLAY"), "{text}");
    }
}
