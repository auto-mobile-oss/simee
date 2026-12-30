//! The one privileged part of an Xcode's setup as a script an administrator (or an image build)
//! runs once (#6016), for a host whose service user can't use sudo: accept the license, install the
//! first-launch components and, when asked, point `xcode-select` at it. The script is safe to
//! repeat, changes nothing (and needs no root) when all of it is done, and accepts the agreement it
//! names only with [`ACCEPT`]. As root it runs nothing of an app that anyone but root or the
//! administrator running it can change, and it is run from a copy only root can change
//! ([`hand_over`]). Whether a user can use sudo is told from who they are, never by trying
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

/// Where an administrator's own copy goes: a directory only root can read or change.
const COPY: &str = "/private/var/root/simee-xcode-prepare.sh";

/// What an administrator types, in this order: copy the script where only root can change it, read
/// that copy, run that copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandOver {
    pub copy: String,
    pub read: String,
    pub run: String,
}

/// What [`hand_over`] names in place of a path that isn't plain.
pub const PLACEHOLDER: &str = "FILE";

/// The commands for the script at `path`. They are to be pasted, so a path with anything but letters,
/// digits, spaces and `/._+-` isn't put in one: [`PLACEHOLDER`] stands for it.
pub fn hand_over(path: &str) -> HandOver {
    let plain = path.bytes().all(|b| b.is_ascii_alphanumeric() || b" /._+-".contains(&b));
    let path = if plain { path } else { PLACEHOLDER };
    HandOver {
        copy: format!("sudo /usr/bin/install -o root -g wheel -m 0600 {} {COPY}", quote(path)),
        read: format!("sudo /bin/cat -v {COPY}"),
        run: format!("sudo /bin/sh {COPY} {ACCEPT}"),
    }
}

/// Where Apple's own installs go, and the only place the script takes an Xcode from.
const APPS: &str = "/Applications/";

/// Why the script would refuse the Xcode at `app` for where it is, links followed; None when it is in
/// `/Applications`.
pub fn elsewhere(app: &str) -> Option<String> {
    let real = std::fs::canonicalize(app).unwrap_or_else(|_| app.into());
    let up = real.components().any(|c| c == std::path::Component::ParentDir);
    if !up && real.to_str().is_some_and(|p| p.len() > APPS.len() && p.starts_with(APPS)) {
        return None;
    }
    Some(format!(
        "{} isn't in /Applications, the only place the administrator's script takes an Xcode from: an administrator installs a fresh copy of Xcode from Apple (the App Store or developer.apple.com) in /Applications, then simee makes a script for it",
        real.display().to_string().escape_debug()
    ))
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
    printf '%s\n' "xcode-select: already $(show "$DEVELOPER_DIR")"
else
    need_root
    /usr/bin/xcode-select -s "$DEVELOPER_DIR"
    printf '%s\n' "xcode-select: now $(show "$DEVELOPER_DIR")"
fi
"#;

const TEMPLATE: &str = r#"#!/bin/sh
# Prepares an Xcode for users who can't use sudo. Written by simee for an administrator to read and
# run once, as root; it is safe to run again, and in an image build or configuration management.
#
#   sudo /usr/bin/install -o root -g wheel -m 0600 <this file> /private/var/root/simee-xcode-prepare.sh
#   sudo /bin/cat -v /private/var/root/simee-xcode-prepare.sh
#   sudo /bin/sh /private/var/root/simee-xcode-prepare.sh --accept-license
#
# --accept-license accepts, for this Mac, the @AGREEMENT@.
# Its text is License.rtf in the app's Contents/Resources. Without the flag, an Xcode whose license
# isn't accepted yet is left as it is. As root it takes only an Xcode in /Applications, and first checks
# that only root, or the administrator who runs it, can change it and the folders it is in.
set -eu
LC_ALL=C
export LC_ALL

APPS=/Applications/
XCODE=@APP@
LICENSE_ID=@ID@
DEVELOPER_DIR="$XCODE/Contents/Developer"
export DEVELOPER_DIR
XCODEBUILD="$DEVELOPER_DIR/usr/bin/xcodebuild"

# $1 for a message: a "?" for each control or non-ASCII character.
show() { printf '%s' "$1" | /usr/bin/tr -c '[:print:]' '?'; }

accept=no
for arg in "$@"; do
    case "$arg" in
        --accept-license) accept=yes ;;
        *)
            printf '%s\n' "unknown argument: $(show "$arg") (only --accept-license)" >&2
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
    printf '%s\n' "no Xcode at $(show "$XCODE")" >&2
    exit 69
fi

refuse() {
    printf '%s\n' "nothing was changed: $1" >&2
    echo "An administrator installs a fresh copy of Xcode from Apple (the App Store or developer.apple.com)" >&2
    echo "in /Applications, then makes a new script for it." >&2
    exit 78
}
if [ "$(/usr/bin/id -u)" -eq 0 ]; then
    # Trusted owners: root, and the user running sudo when that is an administrator (group 80).
    admin="${SUDO_UID:-0}"
    case "$admin" in *[!0-9]*) admin=0 ;; esac
    case " $(/usr/bin/id -G "$admin" 2>/dev/null) " in *" 80 "*) ;; *) admin=0 ;; esac
    # The first file or folder with another owner, or that others or a group but wheel (0) and admin may change.
    untrusted() {
        /usr/bin/find "$@" ! -type l \( ! \( -user 0 -o -user "$admin" \) -o -perm -0002 -o \
            \( -perm -0020 ! \( -group 0 -o -group 80 \) \) \) -print -quit
    }

    XCODE="$(cd -P "$XCODE" && pwd -P)"
    DEVELOPER_DIR="$XCODE/Contents/Developer"
    XCODEBUILD="$DEVELOPER_DIR/usr/bin/xcodebuild"
    case "$XCODE" in "$APPS"?*) ;; *) refuse "$(show "$XCODE") isn't in $APPS" ;; esac
    case "$XCODE" in *[![:print:]]*) refuse "an unusual character in the path $(show "$XCODE")" ;; esac

    # 1. The folders the app is in.
    parent="$XCODE"
    while [ "$parent" != / ]; do
        parent="$(/usr/bin/dirname "$parent")"
        found="$(untrusted "$parent" -prune)"
        [ -z "$found" ] || refuse "others can change the folder $(show "$found")"
        acl="$(/bin/ls -lde "$parent")"
        case "$acl" in *" allow "*) refuse "an access list lets others change the folder $(show "$parent")" ;; esac
    done
    # 2. Each folder of the app, its volume and owner read together: that of /Applications, a trusted owner.
    volume="$(/usr/bin/stat -f %d "$APPS")" || refuse "the volume of $APPS couldn't be read"
    folders="$(/usr/bin/find "$XCODE" -type d -exec /usr/bin/stat -f '%d %u' {} +)" ||
        refuse "the folders of the app couldn't all be read"
    printf '%s\n' "$folders" | /usr/bin/awk -v volume="$volume" -v admin="$admin" '
        NF != 2 || $1 != volume || ($2 != 0 && $2 != admin) { bad = 1 }
        END { exit bad }' || refuse "a folder of the app is on another volume than $APPS, or has another owner"
    # 3. Everything in the app.
    found="$(untrusted "$XCODE")"
    [ -z "$found" ] || refuse "others can change $(show "$found")"
    found="$(/usr/bin/find "$XCODE" -acl -print -quit)"
    [ -z "$found" ] || refuse "there is an access list on $(show "$found")"
    # 4. Its links, which may only lead to a place in the app: none absolute, ".." only at the start...
    found="$(/usr/bin/find "$XCODE" -type l \( -lname '/*' -o -lname '*[!./]*/..*' -o -lname '*...*' \) -print -quit)"
    [ -z "$found" ] || refuse "a link may lead out of the app: $(show "$found")"
    # ...and no more ".." than the link has folders of the app above it.
    # shellcheck disable=SC2016
    found="$(/usr/bin/find "$XCODE" -type l -lname '*..*' -exec /bin/sh -c '
        app="$1"
        shift
        for link; do
            folder="${link%/*}"
            to="$(/usr/bin/readlink "$link")"
            while [ "$to" != "${to#*..}" ]; do
                [ "$folder" != "$app" ] || { printf "%s\n" "$link"; exit; }
                folder="${folder%/*}"
                to="${to#*..}"
            done
        done' sh "$XCODE" {} +)"
    [ -z "$found" ] || refuse "a link leads out of the app: $(show "$found")"
fi

if "$XCODEBUILD" -license check >/dev/null 2>&1; then
    echo "license: already accepted"
else
    # The agreement named above, not the one of an Xcode that replaced it since.
    now="$(/usr/bin/plutil -extract licenseID raw -o - "$XCODE/Contents/Resources/LicenseInfo.plist" 2>/dev/null)" || now=""
    if [ -z "$LICENSE_ID" ]; then
        refuse "this script names no license: simee couldn't read which version of the agreement this Xcode has"
    fi
    if [ "$now" != "$LICENSE_ID" ]; then
        printf '%s\n' "this Xcode's license is now '$(show "$now")', not $LICENSE_ID: make a new script" >&2
        exit 65
    fi
    if [ "$accept" != yes ]; then
        printf '%s\n' "not accepted: the @AGREEMENT@." >&2
        printf '%s\n' "Read License.rtf in $(show "$XCODE")/Contents/Resources; if you agree, run this again with --accept-license" >&2
        exit 2
    fi
    need_root
    "$XCODEBUILD" -license accept
    printf '%s\n' "license: accepted the @AGREEMENT@"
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
        let h = hand_over("/s d/x.sh");
        assert_eq!(h.copy, format!("sudo /usr/bin/install -o root -g wheel -m 0600 '/s d/x.sh' {COPY}"));
        assert_eq!((h.read, h.run), (format!("sudo /bin/cat -v {COPY}"), format!("sudo /bin/sh {COPY} --accept-license")));
        assert!(s.contains(COPY) && !s.contains("sudo /bin/sh /s"), "the script's own usage runs the copy");
    }

    #[test]
    fn only_an_xcode_in_applications_is_taken() {
        assert!(script("/Applications/X.app", Some("EA2002"), false).contains("\nAPPS=/Applications/\n"));
        assert_eq!((elsewhere("/Applications/No such X.app"), elsewhere("/Applications/no/such/X.app")), (None, None));
        for app in
            ["/Applications", "/Applications/", "/ApplicationsX/X.app", "/Volumes/V/Applications/X.app", "/Applications/../no/X.app", ""]
        {
            assert!(elsewhere(app).is_some_and(|w| w.contains("isn't in /Applications") && w.contains("fresh copy")), "{app}");
        }
        let odd = elsewhere("/no/a\n\u{1b}[2J.app").expect("elsewhere");
        assert!(!odd.contains(char::is_control), "{odd}");
    }

    /// The script run by `/bin/sh` on a fake Xcode: `xcodebuild`, `id`, `plutil` and `xcode-select`
    /// are scripts here, so nothing of the host's is touched.
    #[cfg(unix)]
    mod runs {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::{Path, PathBuf};
        use std::process::Command;

        use super::*;

        struct Mac {
            _scratch: sim_core::scratch::Scratch,
            /// Its real path, as the script resolves the app's.
            root: PathBuf,
        }

        fn mode(path: &Path, mode: u32) {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode");
        }

        fn tool(path: &Path, body: &str) {
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("tool");
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
        }

        impl Mac {
            fn new(name: &str) -> Mac {
                let scratch = sim_core::scratch::Scratch::new(&format!("simee-xcode-prepare-{name}"));
                let root = fs::canonicalize(scratch.join(".")).expect("real path");
                let d = root.display();
                tool(
                    &root.join("X.app/Contents/Developer/usr/bin/xcodebuild"),
                    &format!(
                        "echo \"$*\" >> '{d}/ran'\ncase \"$*\" in\n'-license check') test -e '{d}/licensed' ;;\n'-license accept') : > '{d}/licensed' ;;\n\
                         -checkFirstLaunchStatus) test -e '{d}/launched' ;;\n-runFirstLaunch) : > '{d}/launched' ;;\nesac"
                    ),
                );
                tool(&root.join("bin/id"), &format!("case $1 in -u) cat '{d}/uid' ;; -G) cat '{d}/groups' ;; esac"));
                tool(&root.join("bin/ls"), "echo 'drwxr-xr-x@ 3 root wheel 96 a folder'");
                fs::write(root.join("groups"), "20 12 80 702\n").expect("groups");
                // The host's own answers, but volume 99 for the path in `volume`, and a failure for the one in `unread`.
                let flag = if cfg!(target_os = "macos") { "-f" } else { "-c" };
                tool(
                    &root.join("bin/stat"),
                    &format!(
                        "format=$2\nshift 2\nfor p; do\n[ \"$p\" != \"$(cat '{d}/unread')\" ] || exit 1\n\
                         if [ \"$p\" = \"$(cat '{d}/volume')\" ]; then echo '99 0'; else stat {flag} \"$format\" \"$p\"; fi\ndone"
                    ),
                );
                fs::write(root.join("volume"), "").expect("volume");
                fs::write(root.join("unread"), "").expect("unread");
                tool(&root.join("bin/plutil"), &format!("cat '{d}/license_id'"));
                tool(
                    &root.join("bin/xcode-select"),
                    &format!("case $1 in -p) cat '{d}/selected' ;; -s) echo \"$2\" > '{d}/selected' ;; esac"),
                );
                fs::write(root.join("license_id"), "EA2002\n").expect("id");
                fs::write(root.join("selected"), "/Library/Developer/CommandLineTools\n").expect("selected");
                // Whatever the umask is: folders as an install leaves them.
                for d in [
                    "",
                    "X.app",
                    "X.app/Contents",
                    "X.app/Contents/Developer",
                    "X.app/Contents/Developer/usr",
                    "X.app/Contents/Developer/usr/bin",
                ] {
                    mode(&root.join(d), 0o755);
                }
                let mac = Mac { _scratch: scratch, root };
                mac.uid("502");
                mac
            }

            fn uid(&self, uid: &str) {
                fs::write(self.root.join("uid"), uid).expect("uid");
            }

            /// Its exit code, what it printed, and the commands that changed something.
            fn run(&self, args: &[&str]) -> (Option<i32>, String, Vec<String>) {
                // Run with sudo by the user who owns the files here.
                let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&self.root).expect("root"));
                self.run_as(owner, Some("EA2002"), args)
            }

            fn run_as(&self, sudo_uid: u32, id: Option<&str>, args: &[&str]) -> (Option<i32>, String, Vec<String>) {
                self.run_text(&self.text(id), sudo_uid, args)
            }

            /// `/Applications/` in a script, and this Mac's own folder in its place.
            fn apps(&self) -> (&'static str, String) {
                ("\nAPPS=/Applications/\n", format!("\nAPPS='{}/'\n", self.root.display()))
            }

            /// The script with this Mac's tools and folders in place of the host's.
            fn text(&self, id: Option<&str>) -> String {
                let app = self.root.join("X.app").display().to_string();
                let bin = self.root.join("bin").display().to_string();
                let mut text = script(&app, id, true);
                // Folders above the test's own are the host's: a /tmp anyone may write to.
                let all = "[ \"$parent\" != / ]";
                assert!(text.contains(all), "{text}");
                text = text.replace(all, &format!("[ \"$parent\" != '{}' ]", self.root.display()));
                let (applications, ours) = self.apps();
                assert!(text.contains(applications), "{text}");
                text = text.replace(applications, &ours).replace("/usr/bin/stat", &format!("'{bin}/stat'"));
                for t in ["id", "plutil", "xcode-select"] {
                    text = text.replace(&format!("/usr/bin/{t}"), &format!("'{bin}/{t}'"));
                }
                // Only macOS has access lists: its own `find` and `ls` are asked there.
                if !cfg!(target_os = "macos") {
                    text = text.replace("-acl", "-false").replace("/bin/ls", &format!("'{bin}/ls'"));
                }
                text
            }

            fn run_text(&self, text: &str, sudo_uid: u32, args: &[&str]) -> (Option<i32>, String, Vec<String>) {
                let file = self.root.join(FILE);
                fs::write(&file, text).expect("script");
                let _ = fs::remove_file(self.root.join("ran"));
                let out = Command::new("/bin/sh").arg(&file).args(args).env("SUDO_UID", sudo_uid.to_string()).output().expect("sh");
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

        /// Everything the fake xcodebuild was asked, reads included.
        fn asked(mac: &Mac) -> String {
            fs::read_to_string(mac.root.join("ran")).unwrap_or_default()
        }

        #[test]
        fn root_runs_nothing_of_an_app_others_can_change() {
            let mac = Mac::new("trust");
            mac.uid("0");
            let app = mac.root.join("X.app");
            let xcodebuild = app.join("Contents/Developer/usr/bin/xcodebuild");
            let library = app.join("Contents/Library");
            fs::write(&library, "loaded by it").expect("library");
            mode(&library, 0o644);
            let refused = |path: &Path| {
                let (code, said, _) = mac.run(&["--accept-license"]);
                assert_eq!(code, Some(78), "{said}");
                assert!(said.contains(&path.display().to_string()) && said.contains("fresh copy of Xcode from Apple"), "{said}");
                assert!(!said.contains("sudo") && !said.contains("chown"), "no way around it is offered: {said}");
                assert_eq!(asked(&mac), "", "not even a status was read");
            };
            // The app, its xcodebuild, a file it loads, and the folder the app is in.
            for (path, was) in [(&app, 0o755), (&xcodebuild, 0o755), (&library, 0o644), (&mac.root, 0o755)] {
                mode(path, 0o777);
                refused(path);
                mode(path, was);
            }
            // A group that isn't wheel or admin (this user's own, on any host that runs the tests).
            let gid = std::os::unix::fs::MetadataExt::gid(&fs::metadata(&app).expect("app"));
            if ![0, 80].contains(&gid) {
                mode(&app, 0o775);
                refused(&app);
                mode(&app, 0o755);
            }
            // The app belongs to another user than the administrator who runs the script.
            let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&app).expect("app"));
            if owner != 0 {
                for other in [0, owner + 1] {
                    let (code, said, _) = mac.run_as(other, Some("EA2002"), &["--accept-license"]);
                    assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{said}");
                }
            }
            // The user running sudo owns it but is no administrator.
            if owner != 0 {
                fs::write(mac.root.join("groups"), "20 12 702\n").expect("groups");
                refused(&mac.root);
                fs::write(mac.root.join("groups"), "20 12 80 702\n").expect("groups");
            }
            // As it was: the administrator's own Xcode, in a folder of theirs or root's.
            let (code, said, changed) = mac.run(&["--accept-license"]);
            assert_eq!((code, changed.len()), (Some(0), 2), "{said}");
        }

        #[test]
        fn root_takes_only_an_app_in_applications() {
            let mac = Mac::new("place");
            mac.uid("0");
            let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&mac.root).expect("root"));
            let ours = mac.apps().1;
            let text = mac.text(Some("EA2002"));
            let refused = |text: &str, why: &str| {
                let (code, said, _) = mac.run_text(text, owner, &["--accept-license"]);
                assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{said}");
                assert!(said.contains(why) && said.contains("fresh copy of Xcode from Apple"), "{said}");
            };
            // As generated: this app is in a scratch folder.
            refused(&text.replace(&ours, mac.apps().0), "isn't in /Applications/");
            // Reached through a link in the folder, it is where the link leads.
            let folder = mac.root.join("in");
            fs::create_dir(&folder).expect("dir");
            std::os::unix::fs::symlink(mac.root.join("X.app"), folder.join("X.app")).expect("link");
            let app = mac.root.join("X.app").display().to_string();
            let linked = text
                .replace(&format!("XCODE={}\n", quote(&app)), &format!("XCODE={}\n", quote(&folder.join("X.app").display().to_string())))
                .replace(&ours, &format!("\nAPPS='{}/'\n", folder.display()));
            assert!(linked.contains("/in/X.app"), "{linked}");
            refused(&linked, "isn't in ");
            // The app, or one folder in it, on another volume, though root owns it there; and one that can't be read.
            for at in [app.clone(), format!("{app}/Contents/Developer")] {
                fs::write(mac.root.join("volume"), &at).expect("volume");
                refused(&text, "on another volume");
                fs::write(mac.root.join("volume"), "").expect("volume");
                fs::write(mac.root.join("unread"), &at).expect("unread");
                refused(&text, "couldn't all be read");
                fs::write(mac.root.join("unread"), "").expect("unread");
            }
            fs::write(mac.root.join("unread"), format!("{}/", mac.root.display())).expect("unread");
            refused(&text, "the volume of");
            fs::write(mac.root.join("unread"), "").expect("unread");
            // The ordinary case: all of it on the folder's own volume.
            assert_eq!(mac.run_text(&text, owner, &["--accept-license"]).0, Some(0));
        }

        #[test]
        fn an_app_reached_through_a_link_is_judged_where_it_is() {
            let mac = Mac::new("link");
            mac.uid("0");
            let real = mac.root.join("open");
            fs::create_dir(&real).expect("dir");
            fs::rename(mac.root.join("X.app"), real.join("X.app")).expect("move");
            std::os::unix::fs::symlink(real.join("X.app"), mac.root.join("X.app")).expect("link");
            mode(&real, 0o777);
            let (code, said, _) = mac.run(&["--accept-license"]);
            assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{said}");
            mode(&real, 0o755);
            assert_eq!(mac.run(&["--accept-license"]).0, Some(0));
        }

        #[test]
        fn a_link_may_only_lead_to_a_place_in_the_app() {
            let mac = Mac::new("links");
            mac.uid("0");
            let app = mac.root.join("X.app");
            let link = |at: &str, to: &str| std::os::unix::fs::symlink(to, app.join(at)).expect("link");
            // As Xcode's own are: beside it, down, up and down again, through another link, and one to nothing.
            link("Contents/Current", "Developer");
            link("Contents/Developer/usr/bin/up", "../../../Developer/usr");
            link("Contents/Developer/usr/chain", "../../Current/usr/bin");
            link("Contents/top", "../Contents");
            link("Contents/gone", "nothing");
            let (code, said, _) = mac.run(&["--accept-license"]);
            assert_eq!(code, Some(0), "{said}");
            let inside = app.join("Contents/Developer").display().to_string();
            for to in [
                "/usr/bin",
                // Absolute, though it leads into the app.
                inside.as_str(),
                "../..",
                "../../bin",
                "./../.././bin",
                // Out and in again.
                "../../X.app/Contents",
                // Up again after a name, which may be a link itself.
                "Current/../../..",
                "Developer/usr/../..",
            ] {
                link("Contents/out", to);
                let (code, said, _) = mac.run(&["--accept-license"]);
                assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{to}: {said}");
                assert!(said.contains("Contents/out"), "{to}: {said}");
                fs::remove_file(app.join("Contents/out")).expect("unlink");
            }
            assert_eq!(mac.run(&[]).0, Some(0));
        }

        /// Access lists, set and read by macOS's own tools on scratch folders.
        #[cfg(target_os = "macos")]
        #[test]
        fn an_access_list_that_lets_others_in_is_refused() {
            /// Clears the lists as the test ends, however it does: the `deny` keeps the folder from being removed.
            struct Clear(PathBuf);
            impl Drop for Clear {
                fn drop(&mut self) {
                    let _ = Command::new("/bin/chmod").arg("-RN").arg(&self.0).status();
                }
            }
            let mac = Mac::new("acl");
            let _clear = Clear(mac.root.clone());
            mac.uid("0");
            let acl = |change: &str, entry: &str, at: &Path| {
                let done = Command::new("/bin/chmod").args([change, entry]).arg(at).status().expect("chmod");
                assert!(done.success());
            };
            let (allow, deny) = ("everyone allow add_file,delete_child", "everyone deny delete");
            // A folder above it: home folders have the `deny`.
            acl("+a", deny, &mac.root);
            let (code, said, _) = mac.run(&["--accept-license"]);
            assert_eq!(code, Some(0), "{said}");
            acl("+a", allow, &mac.root);
            let (code, said, _) = mac.run(&["--accept-license"]);
            assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{said}");
            acl("-a", allow, &mac.root);
            // In the app, any.
            let inside = mac.root.join("X.app/Contents/Developer");
            for entry in [allow, deny] {
                acl("+a", entry, &inside);
                let (code, said, _) = mac.run(&["--accept-license"]);
                assert_eq!((code, asked(&mac).as_str()), (Some(78), ""), "{said}");
                assert!(said.contains("access list on") && said.contains("Developer"), "{said}");
                acl("-a", entry, &inside);
            }
            assert_eq!(mac.run(&[]).0, Some(0));
        }

        #[test]
        fn an_odd_path_is_in_nothing_to_paste() {
            let odd = "a'b\"$(touch x)\n\u{1b}[2Jz";
            let h = hand_over(&format!("/s/{odd}/{FILE}"));
            for line in [&h.copy, &h.read, &h.run] {
                assert!(!line.contains("touch") && !line.contains('\n') && !line.contains('\''), "{line}");
            }
            assert!(h.copy.contains(" FILE "), "{}", h.copy);
            // The script runs with such an app, names it with control characters replaced, and offers no command.
            let mac = Mac::new("odd");
            mac.uid("0");
            let app = mac.root.join(format!("{odd}.app"));
            fs::rename(mac.root.join("X.app"), &app).expect("rename");
            let text = script(&app.display().to_string(), Some("EA2002"), true)
                .replace(mac.apps().0, &mac.apps().1)
                .replace("/usr/bin/id", &format!("'{}'", mac.root.join("bin/id").display()));
            let head = text.split("set -eu").next().expect("head");
            assert!(!head.contains("touch"), "its usage names no app: {head}");
            let file = mac.root.join(FILE);
            fs::write(&file, text).expect("script");
            let out = Command::new("/bin/sh").arg(&file).current_dir(&mac.root).output().expect("sh");
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(78), "{said}");
            assert!(said.contains("unusual character") && said.contains("$(touch x)??[2Jz.app"), "{said}");
            assert!(!said.contains('\u{1b}') && !said.contains("sudo"), "{said}");
            assert!(!mac.root.join("x").exists() && asked(&mac).is_empty(), "nothing in the path was run");
        }

        #[test]
        fn an_agreement_it_cannot_name_is_not_accepted() {
            let mac = Mac::new("unnamed");
            mac.uid("0");
            let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&mac.root).expect("root"));
            let (code, said, changed) = mac.run_as(owner, None, &["--accept-license"]);
            assert_eq!((code, changed.len()), (Some(78), 0), "{said}");
            assert!(said.contains("names no license") && said.contains("fresh copy of Xcode from Apple"), "{said}");
            assert!(!said.contains("sudo"), "{said}");
        }
    }
}
