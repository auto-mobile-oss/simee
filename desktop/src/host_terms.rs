//! What each host calls things (#2016): the file manager, quitting, the trash. One table per host;
//! every user-visible label that names one of them reads from it, so a Windows build never says
//! Finder or Quit. The Settings window needs no entry: every host, macOS 13 on included, calls it
//! Settings ([`crate::settings_window::TITLE`]), so no label says Preferences.

use std::path::Path;

/// The host a label is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Macos,
    Windows,
    Linux,
}

/// The host this build runs on.
pub const HOST: Host = if cfg!(target_os = "macos") {
    Host::Macos
} else if cfg!(windows) {
    Host::Windows
} else {
    Host::Linux
};

/// One host's nouns and verbs.
#[derive(Clone, Copy, Debug)]
pub struct Terms {
    /// The file manager: Finder, File Explorer, Files.
    pub files: &'static str,
    /// The verb for leaving the app: Quit, Exit.
    pub quit: &'static str,
    /// That verb mid-sentence: quitting, exiting.
    pub quitting: &'static str,
    /// The place deleted files go: the Trash, the Recycle Bin.
    pub trash: &'static str,
    /// The modifier a two-finger drag holds: Option, Alt.
    pub alt: &'static str,
}

impl Host {
    pub const fn terms(self) -> Terms {
        match self {
            Host::Macos => Terms { files: "Finder", quit: "Quit", quitting: "quitting", trash: "the Trash", alt: "Option" },
            Host::Windows => Terms { files: "File Explorer", quit: "Exit", quitting: "exiting", trash: "the Recycle Bin", alt: "Alt" },
            Host::Linux => Terms { files: "Files", quit: "Quit", quitting: "quitting", trash: "the Trash", alt: "Alt" },
        }
    }

    /// "Show in Finder", "Show in File Explorer", "Show in Files".
    pub fn show_in_files(self) -> String {
        format!("Show in {}", self.terms().files)
    }

    /// "Reveal in Finder" and its kin, for the Storage rows.
    pub fn reveal_in_files(self) -> String {
        format!("Reveal in {}", self.terms().files)
    }

    /// The record sheet's question when the window closes with unsaved rings: "Save the ring before
    /// quitting?", "Save the rings before exiting?".
    pub fn save_before_quitting(self, rings: usize) -> String {
        format!("Save the {} before {}?", if rings == 1 { "ring" } else { "rings" }, self.terms().quitting)
    }

    /// The command that shows `path` selected in the file manager, as program and arguments.
    /// Linux has no select verb: it opens the folder.
    pub fn reveal_command(self, path: &Path) -> (&'static str, Vec<std::ffi::OsString>) {
        match self {
            Host::Macos => ("open", vec!["-R".into(), path.into()]),
            Host::Windows => {
                let mut arg = std::ffi::OsString::from("/select,");
                arg.push(path);
                ("explorer.exe", vec![arg])
            }
            Host::Linux => ("xdg-open", vec![path.parent().unwrap_or(path).into()]),
        }
    }

    /// The command that opens `uri` with the host's registered handler. No shell: `explorer.exe`
    /// takes the URI as one argument on Windows, so nothing in it is parsed as a command.
    pub const fn open_uri_program(self) -> &'static str {
        match self {
            Host::Macos => "/usr/bin/open",
            Host::Windows => "explorer.exe",
            Host::Linux => "xdg-open",
        }
    }

    /// The page for the host's camera privacy settings, where one exists.
    pub const fn camera_privacy_uri(self) -> Option<&'static str> {
        match self {
            Host::Macos => Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera"),
            Host::Windows => Some("ms-settings:privacy-webcam"),
            Host::Linux => None,
        }
    }
}

/// The table of the window being drawn: this build's host, or the one a scene emulates
/// ([`crate::shortcut_label::shown`]).
pub fn terms() -> Terms {
    crate::shortcut_label::shown().terms()
}

/// "Show in Finder" in the window being drawn.
pub fn show_in_files() -> String {
    crate::shortcut_label::shown().show_in_files()
}

/// "Reveal in Finder" in the window being drawn.
pub fn reveal_in_files() -> String {
    crate::shortcut_label::shown().reveal_in_files()
}

/// "Quit without saving" in the window being drawn.
pub fn quit_without_saving() -> String {
    format!("{} without saving", terms().quit)
}

/// "Save and quit" in the window being drawn.
pub fn save_and_quit() -> String {
    format!("Save and {}", terms().quit.to_lowercase())
}

/// Starts the host's file manager with `path` selected, without waiting for it.
pub fn reveal(path: &Path) -> Result<(), String> {
    let (program, args) = HOST.reveal_command(path);
    std::process::Command::new(program).args(args).spawn().map(drop).map_err(|e| format!("{program}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every label this module renders for a host.
    fn rendered(h: Host) -> Vec<String> {
        let t = h.terms();
        vec![
            h.show_in_files(),
            h.reveal_in_files(),
            format!("{} without saving", t.quit),
            format!("Save and {}", t.quit.to_lowercase()),
            format!("moved to {}", t.trash),
            format!("and {} drops it", t.quitting),
            h.save_before_quitting(1),
            h.save_before_quitting(2),
            crate::settings_window::TITLE.into(),
            t.files.into(),
            crate::two_fingers::old_emu_status_for(h, "emulator-5554"),
        ]
    }

    #[test]
    fn windows_strings_name_no_macos_thing() {
        for s in rendered(Host::Windows) {
            for banned in ["Finder", "Quit", "quit", "Trash", "Preferences", "Dock", "Option"] {
                assert!(!s.contains(banned), "{s:?} says {banned}");
            }
        }
        assert_eq!(Host::Windows.show_in_files(), "Show in File Explorer");
        assert_eq!(Host::Windows.terms().quit, "Exit");
        assert_eq!(Host::Windows.save_before_quitting(2), "Save the rings before exiting?");
    }

    #[test]
    fn macos_strings_are_unchanged() {
        assert_eq!(Host::Macos.show_in_files(), "Show in Finder");
        assert_eq!(Host::Macos.reveal_in_files(), "Reveal in Finder");
        assert_eq!(Host::Macos.terms().quit, "Quit");
        assert_eq!(Host::Macos.terms().trash, "the Trash");
        assert!(crate::two_fingers::old_emu_status_for(Host::Macos, "e").contains("Option-drag"));
        assert_eq!(Host::Macos.save_before_quitting(1), "Save the ring before quitting?");
        assert_eq!(Host::Macos.save_before_quitting(3), "Save the rings before quitting?");
    }

    #[test]
    fn linux_says_files() {
        assert_eq!(Host::Linux.show_in_files(), "Show in Files");
    }

    #[test]
    fn reveal_commands_select_the_file_per_host() {
        let p = Path::new("/a/b/c.png");
        let (prog, args) = Host::Macos.reveal_command(p);
        assert_eq!((prog, args), ("open", vec!["-R".into(), p.into()]));
        let (prog, args) = Host::Windows.reveal_command(Path::new(r"C:\shots\a.png"));
        assert_eq!(prog, "explorer.exe");
        assert_eq!(args, vec![std::ffi::OsString::from(r"/select,C:\shots\a.png")]);
        let (prog, args) = Host::Linux.reveal_command(p);
        assert_eq!((prog, args), ("xdg-open", vec![Path::new("/a/b").into()]));
    }

    #[test]
    fn uris_open_without_a_shell() {
        assert_eq!(Host::Windows.open_uri_program(), "explorer.exe");
        assert_eq!(Host::Macos.open_uri_program(), "/usr/bin/open");
    }

    #[test]
    fn only_linux_lacks_camera_privacy_settings() {
        assert_eq!(Host::Windows.camera_privacy_uri(), Some("ms-settings:privacy-webcam"));
        assert!(Host::Macos.camera_privacy_uri().is_some());
        assert!(Host::Linux.camera_privacy_uri().is_none());
    }
}
