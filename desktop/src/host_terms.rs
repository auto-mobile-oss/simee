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

    /// The command that asks for a folder with the host's own dialog, as program and arguments;
    /// it prints the folder it was given and nothing when the dialog is cancelled
    /// ([`parse_folder`] reads the output). `prompt` never becomes script text: it is a trailing
    /// argument (osascript), a `--title=` argument (zenity) or an environment variable
    /// (PowerShell, whose `-Command` joins every later argument into the script).
    #[allow(clippy::type_complexity)]
    pub fn pick_folder_command(self, prompt: &str) -> (&'static str, Vec<String>, Vec<(&'static str, String)>) {
        match self {
            Host::Macos => (
                "/usr/bin/osascript",
                vec!["-e".into(), "on run argv\nPOSIX path of (choose folder with prompt (item 1 of argv))\nend run".into(), prompt.into()],
                vec![],
            ),
            Host::Windows => (
                "powershell.exe",
                vec![
                    "-NoProfile".into(),
                    "-Command".into(),
                    "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                     $d.Description = $env:SIMEE_PICK_PROMPT; if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }"
                        .into(),
                ],
                vec![("SIMEE_PICK_PROMPT", prompt.into())],
            ),
            Host::Linux => ("zenity", vec!["--file-selection".into(), "--directory".into(), format!("--title={prompt}")], vec![]),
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

/// The folder a [`Host::pick_folder_command`] printed: its first line without the trailing
/// separator a dialog adds, or `None` when the dialog was cancelled.
pub fn parse_folder(out: &str) -> Option<String> {
    let line = out.lines().next()?.trim();
    let line = if line.len() > 1 { line.trim_end_matches(['/', '\\']) } else { line };
    (!line.is_empty()).then(|| line.to_owned())
}

/// Starts the host's file manager with `path` selected, without waiting for it.
pub fn reveal(path: &Path) -> Result<(), String> {
    let (program, args) = HOST.reveal_command(path);
    std::process::Command::new(program).args(args).spawn().map(drop).map_err(|e| format!("{program}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_dialog_takes_its_prompt_as_one_argument() {
        for h in [Host::Macos, Host::Windows, Host::Linux] {
            let (program, args, env) = h.pick_folder_command("Choose \"it\"; rm -rf /");
            assert!(!program.is_empty() && !args.is_empty());
            let hostile = |t: &str| t.contains("rm -rf");
            match h {
                // The script is the last argument: nothing follows `-Command`'s script.
                Host::Windows => {
                    assert!(args.last().is_some_and(|a| a.contains("FolderBrowserDialog")), "{args:?}");
                    assert!(!args.iter().any(|a| hostile(a)), "{args:?}");
                    assert_eq!(env.iter().filter(|(_, v)| hostile(v)).count(), 1);
                }
                // The prompt is a separate trailing argument, outside the script.
                Host::Macos => assert!(hostile(args.last().unwrap()) && !hostile(&args[1]), "{args:?}"),
                Host::Linux => assert_eq!(args.iter().filter(|a| hostile(a)).count(), 1, "{args:?}"),
            }
        }
    }

    #[test]
    fn a_picked_folder_loses_its_separator_and_a_cancel_is_none() {
        assert_eq!(parse_folder("/Users/me/Library/Android/sdk/\n").as_deref(), Some("/Users/me/Library/Android/sdk"));
        assert_eq!(parse_folder("C:\\Android\\sdk\r\n").as_deref(), Some("C:\\Android\\sdk"));
        assert_eq!(parse_folder("/\n").as_deref(), Some("/"));
        assert_eq!(parse_folder(""), None);
        assert_eq!(parse_folder("  \n"), None);
    }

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
