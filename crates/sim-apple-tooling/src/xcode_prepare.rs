//! The one privileged part of an Xcode's setup as a script an administrator (or an image build)
//! runs once (#6016), for a host whose service user can't use sudo: accept the license, install the
//! first-launch components and, when asked, point `xcode-select` at it. The script is safe to
//! repeat, changes nothing (and needs no root) when all of it is done, and accepts the agreement it
//! names only with [`ACCEPT`]. Whether a user can use sudo is told from who they are, never by trying
//! sudo. Pure: the caller reads the host and saves or prints the text.

use sim_core::shell::quote;

use crate::apple_setup::XCODE_LICENSE;

/// The flag that accepts the agreement; without it the script stops before it changes anything.
pub const ACCEPT: &str = "--accept-license";

/// The script's name in `<state dir>/tooling/setup/`.
pub const FILE: &str = "xcode-prepare.sh";

/// Whether an Xcode still needs a privileged step; `None`: neither known done nor known missing.
pub fn needs_root(license_accepted: Option<bool>, first_launch_done: Option<bool>) -> Option<bool> {
    match (license_accepted, first_launch_done) {
        (Some(true), Some(true)) => Some(false),
        (Some(false), _) | (_, Some(false)) => Some(true),
        _ => None,
    }
}

/// Whether the user with this numeric id and these groups (`id -u`, `id -Gn`) can use sudo by
/// macOS's own sudoers: root and the `admin` group can. A rule an administrator added for another
/// user can't be read without root, so such a user counts as one who can't.
pub fn can_sudo(uid: &str, groups: &str) -> Option<bool> {
    match uid.trim().parse::<u32>().ok()? {
        0 => Some(true),
        _ if groups.trim().is_empty() => None,
        _ => Some(groups.split_whitespace().any(|g| g == "admin")),
    }
}

/// How an administrator runs the script at `path`.
pub fn run_line(path: &str) -> String {
    format!("sudo /bin/sh {} {ACCEPT}", quote(path))
}

/// The script for the Xcode at `app`, whose agreement is `license_id`.
pub fn script(app: &str, license_id: Option<&str>, select: bool) -> String {
    // Only an identifier's characters go into the text; the app, any path, last and quoted.
    let id = license_id.filter(|i| i.bytes().all(|b| b.is_ascii_alphanumeric())).unwrap_or_default();
    let named = if id.is_empty() { "version unknown".to_owned() } else { format!("licenseID {id}") };
    TEMPLATE
        .replace("@SELECT@", if select { SELECT } else { "" })
        .replace("@AGREEMENT@", &format!("{XCODE_LICENSE} ({named})"))
        .replace("@ID@", &quote(id))
        .replace("@APP@", &quote(app))
}

const SELECT: &str = r#"
if [ "$(/usr/bin/xcode-select -p 2>/dev/null)" = "$DEVELOPER_DIR" ]; then
    echo "xcode-select: already $DEVELOPER_DIR"
else
    need_root
    /usr/bin/xcode-select -s "$DEVELOPER_DIR"
    echo "xcode-select: now $DEVELOPER_DIR"
fi
"#;

const TEMPLATE: &str = r#"#!/bin/sh
# Prepares an Xcode for users who can't use sudo. Written by simee for an administrator to read and
# run once, as root; it is safe to run again, and in an image build or configuration management.
#
#   sudo /bin/sh <this file> --accept-license
#
# --accept-license accepts, for this Mac, the @AGREEMENT@.
# Its text is License.rtf in the app's Contents/Resources. Without the flag, an Xcode whose license
# isn't accepted yet is left as it is.
set -eu

XCODE=@APP@
LICENSE_ID=@ID@
DEVELOPER_DIR="$XCODE/Contents/Developer"
export DEVELOPER_DIR
XCODEBUILD="$DEVELOPER_DIR/usr/bin/xcodebuild"

accept=no
for arg in "$@"; do
    case "$arg" in
        --accept-license) accept=yes ;;
        *)
            echo "unknown argument: $arg (only --accept-license)" >&2
            exit 64
            ;;
    esac
done

need_root() {
    if [ "$(/usr/bin/id -u)" -ne 0 ]; then
        echo "this step needs root: run this script with sudo" >&2
        exit 77
    fi
}

if [ ! -x "$XCODEBUILD" ]; then
    echo "no Xcode at $XCODE" >&2
    exit 69
fi

if "$XCODEBUILD" -license check >/dev/null 2>&1; then
    echo "license: already accepted"
else
    # The agreement named above, not the one of an Xcode that replaced it since.
    now="$(/usr/bin/plutil -extract licenseID raw -o - "$XCODE/Contents/Resources/LicenseInfo.plist" 2>/dev/null)" || now=""
    if [ -n "$LICENSE_ID" ] && [ "$now" != "$LICENSE_ID" ]; then
        echo "this Xcode's license is now '$now', not $LICENSE_ID: make a new script" >&2
        exit 65
    fi
    if [ "$accept" != yes ]; then
        echo "not accepted: the @AGREEMENT@." >&2
        echo "Read $XCODE/Contents/Resources/License.rtf; if you agree, run this again with --accept-license" >&2
        exit 2
    fi
    need_root
    "$XCODEBUILD" -license accept
    echo "license: accepted the @AGREEMENT@"
fi

if "$XCODEBUILD" -checkFirstLaunchStatus >/dev/null 2>&1; then
    echo "first launch: already done"
else
    need_root
    "$XCODEBUILD" -runFirstLaunch
    echo "first launch: done"
fi
@SELECT@"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_can_use_sudo_is_told_from_who_they_are() {
        assert_eq!(can_sudo("0\n", ""), Some(true));
        assert_eq!(can_sudo("501\n", "staff everyone admin _lpadmin\n"), Some(true));
        assert_eq!(can_sudo("502\n", "staff everyone _lpadmin\n"), Some(false));
        assert_eq!((can_sudo("502", ""), can_sudo("", "admin")), (None, None), "not told: not guessed");
    }

    #[test]
    fn root_is_needed_until_both_steps_are_done() {
        assert_eq!(needs_root(Some(true), Some(true)), Some(false));
        assert_eq!((needs_root(Some(false), None), needs_root(Some(true), Some(false))), (Some(true), Some(true)));
        assert_eq!((needs_root(None, Some(true)), needs_root(Some(true), None)), (None, None));
    }

    #[test]
    fn the_script_names_the_agreement_and_quotes_the_app() {
        let s = script("/Applications/My Xcode's.app", Some("EA2002"), false);
        assert!(s.contains("Xcode and Apple SDKs Agreement (licenseID EA2002)") && s.contains("LICENSE_ID=EA2002"), "{s}");
        assert!(s.contains(&format!("XCODE={}\n", quote("/Applications/My Xcode's.app"))), "{s}");
        assert!(!s.contains("xcode-select") && !s.contains("@APP") && !s.contains("@ID") && !s.contains("@AGREEMENT"), "{s}");
        assert!(script("/A.app", None, true).contains("xcode-select -s"));
        // What a damaged plist holds doesn't reach a script that runs as root.
        let odd = script("/A.app", Some("x$(touch /tmp/y)\n`z`"), false);
        assert!(odd.contains("LICENSE_ID=''\n") && odd.contains("(version unknown)") && !odd.contains("touch"), "{odd}");
        assert_eq!(run_line("/s d/x.sh"), "sudo /bin/sh '/s d/x.sh' --accept-license");
    }

    /// The script run by `/bin/sh` on a fake Xcode: `xcodebuild`, `id`, `plutil` and `xcode-select`
    /// are scripts here, so nothing of the host's is touched.
    #[cfg(unix)]
    mod runs {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        use std::process::Command;

        use super::*;

        struct Mac {
            root: sim_core::scratch::Scratch,
        }

        fn tool(path: &Path, body: &str) {
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("tool");
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
        }

        impl Mac {
            fn new(name: &str) -> Mac {
                let root = sim_core::scratch::Scratch::new(&format!("simee-xcode-prepare-{name}"));
                let d = root.display();
                tool(
                    &root.join("X.app/Contents/Developer/usr/bin/xcodebuild"),
                    &format!(
                        "echo \"$*\" >> '{d}/ran'\ncase \"$*\" in\n'-license check') test -e '{d}/licensed' ;;\n'-license accept') : > '{d}/licensed' ;;\n\
                         -checkFirstLaunchStatus) test -e '{d}/launched' ;;\n-runFirstLaunch) : > '{d}/launched' ;;\nesac"
                    ),
                );
                tool(&root.join("bin/id"), &format!("cat '{d}/uid'"));
                tool(&root.join("bin/plutil"), &format!("cat '{d}/license_id'"));
                tool(
                    &root.join("bin/xcode-select"),
                    &format!("case $1 in -p) cat '{d}/selected' ;; -s) echo \"$2\" > '{d}/selected' ;; esac"),
                );
                fs::write(root.join("license_id"), "EA2002\n").expect("id");
                fs::write(root.join("selected"), "/Library/Developer/CommandLineTools\n").expect("selected");
                let mac = Mac { root };
                mac.uid("502");
                mac
            }

            fn uid(&self, uid: &str) {
                fs::write(self.root.join("uid"), uid).expect("uid");
            }

            /// Its exit code, what it printed, and the commands that changed something.
            fn run(&self, args: &[&str]) -> (Option<i32>, String, Vec<String>) {
                let app = self.root.join("X.app").display().to_string();
                let bin = self.root.join("bin").display().to_string();
                let mut text = script(&app, Some("EA2002"), true);
                for t in ["id", "plutil", "xcode-select"] {
                    text = text.replace(&format!("/usr/bin/{t}"), &format!("'{bin}/{t}'"));
                }
                let file = self.root.join(FILE);
                fs::write(&file, text).expect("script");
                let _ = fs::remove_file(self.root.join("ran"));
                let out = Command::new("/bin/sh").arg(&file).args(args).output().expect("sh");
                let ran = fs::read_to_string(self.root.join("ran")).unwrap_or_default();
                let changed = ran.lines().filter(|l| ["-license accept", "-runFirstLaunch"].contains(l)).map(str::to_owned).collect();
                let printed = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                (out.status.code(), printed, changed)
            }
        }

        #[test]
        fn it_accepts_only_with_the_flag_then_repeats_without_root() {
            let mac = Mac::new("flow");
            mac.uid("0");
            let (code, said, changed) = mac.run(&[]);
            assert_eq!((code, changed.len()), (Some(2), 0), "{said}");
            assert!(said.contains("Xcode and Apple SDKs Agreement (licenseID EA2002)") && said.contains("--accept-license"), "{said}");
            let (code, said, changed) = mac.run(&["--accept-license"]);
            assert_eq!(code, Some(0), "{said}");
            assert_eq!(changed, ["-license accept", "-runFirstLaunch"]);
            assert!(fs::read_to_string(mac.root.join("selected")).expect("selected").contains("X.app/Contents/Developer"));
            // Again, as a user who isn't root and without the flag: nothing to do.
            mac.uid("502");
            let (code, said, changed) = mac.run(&[]);
            assert_eq!((code, changed.len()), (Some(0), 0), "{said}");
            assert_eq!(said.matches("already").count(), 3, "{said}");
        }

        #[test]
        fn it_stops_without_root_and_for_another_agreement() {
            let mac = Mac::new("stops");
            let (code, said, changed) = mac.run(&["--accept-license"]);
            assert_eq!((code, changed.len()), (Some(77), 0), "{said}");
            mac.uid("0");
            fs::write(mac.root.join("license_id"), "EA2100\n").expect("id");
            let (code, said, changed) = mac.run(&["--accept-license"]);
            assert_eq!((code, changed.len()), (Some(65), 0), "{said}");
            assert!(said.contains("EA2100"), "{said}");
            assert_eq!(mac.run(&["--yes"]).0, Some(64));
            fs::remove_dir_all(mac.root.join("X.app")).expect("remove");
            assert_eq!(mac.run(&["--accept-license"]).0, Some(69));
        }
    }
}
