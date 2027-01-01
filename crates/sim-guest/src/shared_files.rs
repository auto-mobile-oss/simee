//! The files in an Android device's shared storage that `reset` compares (#5585): what `capture`
//! records of the folders pickers list ([`ROOTS`]), which files came since, and the commands that
//! list them, remove them and drop their media store rows. Names only: a file that was there at the
//! capture stays, whatever a session did to it.

use std::collections::BTreeSet;

use crate::media::android::{FILES_URI, STORAGE_ROOT};
use sim_core::shell::quote;

/// The folders under `/sdcard` a reset sweeps, as AutoMobile's baseline clean did.
pub const ROOTS: [&str; 5] = ["DCIM", "Pictures", "Movies", "Download", "Documents"];

/// What the listing prints last: without it the listing was cut short, and a short list must never
/// pass for "nothing was there".
const END: &str = "simee:end";

/// How many files one removal names, so its command line stays short.
const CHUNK: usize = 50;

/// The shell line that lists every file under [`ROOTS`], each name ended by a NUL. A folder is skipped only when it isn't
/// there and /sdcard's own listing doesn't have it: one that can't be read ends the listing, never passes for an empty
/// one. So does storage that isn't mounted or still encrypted: there neither `Android` nor one of the folders shows.
/// The shell matches the names itself, since `echo` may read a backslash in one and `grep` may fail to start.
pub fn list_command() -> String {
    let mounted: Vec<String> = ROOTS.iter().chain(&["Android"]).map(|d| format!("*\"${{nl}}{d}${{nl}}\"*")).collect();
    format!(
        "cd /sdcard/ && top=$(ls -1 .) || exit 1; nl='\n'; top=\"$nl$top$nl\"; \
         case \"$top\" in {}) ;; *) exit 1 ;; esac; \
         for d in {}; do here=; [ -e \"$d\" ] && here=1; case \"$top\" in *\"$nl$d$nl\"*) here=1 ;; esac; \
         if [ -n \"$here\" ]; then find \"$d\" -mindepth 1 -type f -print0 || exit 1; fi; done; ls -1 . >/dev/null && printf {END}",
        mounted.join("|"),
        ROOTS.join(" ")
    )
}

/// The files of [`list_command`]'s output (`DCIM/simee/a.jpg`), less the media provider's own.
pub fn parse_list(ok: bool, out: &str) -> Result<BTreeSet<String>, String> {
    let body = out.strip_suffix(END).filter(|b| ok && (b.is_empty() || b.ends_with('\0')));
    let Some(body) = body else {
        let said: String = out.replace('\0', " ").chars().take(200).collect();
        return Err(format!("the files under /sdcard couldn't be listed: {}", said.trim()));
    };
    let files: BTreeSet<String> = body.split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect();
    match files.iter().find(|f| !in_roots(f)) {
        // A message in the middle of the names, or a path that leads out of the folders.
        Some(odd) => Err(format!("the files under /sdcard couldn't be listed: `{odd}` isn't in {}", ROOTS.join(", "))),
        None => Ok(files.into_iter().filter(|f| !providers_own(f)).collect()),
    }
}

/// Whether `file` is a path below one of [`ROOTS`].
fn in_roots(file: &str) -> bool {
    file.split_once('/').is_some_and(|(root, rest)| ROOTS.contains(&root) && !rest.split('/').any(|p| matches!(p, "" | "." | "..")))
}

/// Thumbnails, which the media provider makes and drops on its own.
fn providers_own(file: &str) -> bool {
    file.split('/').any(|part| part == ".thumbnails")
}

/// The name `file` had before the media provider put it in the trash (`.trashed-<when>-<name>`).
fn before_trash(file: &str) -> Option<String> {
    let (dir, name) = file.rsplit_once('/')?;
    let (_, was) = name.strip_prefix(".trashed-")?.split_once('-')?;
    Some(format!("{dir}/{was}"))
}

/// The files there now that weren't at the capture. One of the capture's put in the trash, or taken out of
/// it, isn't new, nor one whose name changed only in case: `/sdcard` ignores it, so an overwritten `A.jpg` may come back as `a.jpg`.
pub fn added(was: &BTreeSet<String>, now: &BTreeSet<String>) -> Vec<String> {
    let was: BTreeSet<String> = was.iter().map(|f| untrashed(f).to_lowercase()).collect();
    let long: BTreeSet<Vec<u8>> = was.iter().filter_map(|f| cut_start(f)).collect();
    let there = |f: &String| {
        let f = untrashed(f).to_lowercase();
        was.contains(&f) || cut_start(&f).is_some_and(|start| long.contains(&start))
    };
    now.iter().filter(|f| !there(f)).cloned().collect()
}

/// `file` under the name it has outside the trash.
fn untrashed(file: &str) -> String {
    before_trash(file).unwrap_or_else(|| file.to_owned())
}

/// The start of a name so long that `.trashed-<when>-` before it passes the 255 bytes a name may have: the media
/// provider then cuts it in the middle, and it keeps the cut name when it comes back. Long names of one folder with
/// the same start may be one file, so they count as one; that can leave a session's file, never take one of the capture's.
fn cut_start(file: &str) -> Option<Vec<u8>> {
    let (dir, name) = file.rsplit_once('/')?;
    (name.len() > 220).then(|| [dir.as_bytes(), b"/", &name.as_bytes()[..80]].concat())
}

/// The shell lines that remove `files` ([`added`]'s), then their rows in the media store, which
/// lists a file until it hears that it is gone.
pub fn remove_commands(files: &[String]) -> Vec<(String, String)> {
    files
        .chunks(CHUNK)
        .map(|chunk| {
            let names: Vec<String> = chunk.iter().map(|f| quote(f)).collect();
            let rows: Vec<String> = chunk.iter().map(|f| format!("'{STORAGE_ROOT}/{}'", f.replace('\'', "''"))).collect();
            let clause = format!("_data IN ({})", rows.join(","));
            (format!("cd /sdcard/ && rm -f -- {}", names.join(" ")), format!("content delete --uri {FILES_URI} --where {}", quote(&clause)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(files: &[&str]) -> BTreeSet<String> {
        files.iter().map(|f| (*f).to_owned()).collect()
    }

    #[test]
    fn a_listing_is_read_whole_or_not_at_all() {
        let out = "DCIM/simee/a b.jpg\0Download/it's.pdf\0Pictures/.thumbnails/7.jpg\0DCIM/new\nline.png\0simee:end";
        assert_eq!(parse_list(true, out).expect("lists"), set(&["DCIM/simee/a b.jpg", "Download/it's.pdf", "DCIM/new\nline.png"]));
        assert_eq!(parse_list(true, "simee:end").expect("no files"), BTreeSet::new());
        for (ok, out) in [
            (true, "DCIM/a.jpg\0"),
            (true, ""),
            (false, "DCIM/a.jpg\0simee:end"),
            (true, "DCIM/a.jpg\0find: DCIM/x: Permission denied\nsimee:end"),
            (true, "find: DCIM/x: Permission denied\nDCIM/a.jpg\0simee:end"),
            (true, "DCIM/../Android/x\0simee:end"),
        ] {
            assert!(parse_list(ok, out).is_err(), "{ok} {out:?}");
        }
    }

    #[test]
    fn only_files_that_came_since_are_added() {
        let was = set(&["DCIM/a.jpg", "DCIM/b.jpg", "Download/c.pdf"]);
        let now = set(&["DCIM/a.jpg", "DCIM/.trashed-1799-b.jpg", "DCIM/.trashed-1799-s.jpg", "DCIM/simee/a.jpg", "Download/c.pdf"]);
        assert_eq!(added(&was, &now), ["DCIM/.trashed-1799-s.jpg", "DCIM/simee/a.jpg"], "b.jpg is the capture's, in the trash");
        assert!(added(&was, &was).is_empty());
        assert!(added(&was, &set(&["DCIM/A.JPG", "DCIM/.trashed-1799-B.jpg"])).is_empty(), "/sdcard ignores case");
        // In the trash at the capture, then restored, or trashed again.
        let trashed = set(&["DCIM/.trashed-1-b.jpg"]);
        assert!(added(&trashed, &set(&["DCIM/b.jpg"])).is_empty() && added(&trashed, &set(&["DCIM/.trashed-2-b.jpg"])).is_empty());
    }

    #[test]
    fn a_long_name_the_media_provider_cut_is_still_the_captures() {
        let was = set(&[&format!("DCIM/{}.jpg", "n".repeat(246))]);
        let cut = format!("{}...{}.jpg", "n".repeat(113), "n".repeat(112));
        for now in [format!("DCIM/.trashed-1799999999-{cut}"), format!("DCIM/{cut}")] {
            assert!(added(&was, &set(&[&now])).is_empty(), "{now}");
        }
        for new in [format!("DCIM/{}.jpg", "m".repeat(246)), format!("Movies/{cut}"), "DCIM/nnn.jpg".to_owned()] {
            assert_eq!(added(&was, &set(&[&new])), [new]);
        }
    }

    #[test]
    fn names_are_quoted_for_the_shell_and_for_the_media_store() {
        let commands = remove_commands(&["Download/it's $(x).pdf".to_owned()]);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].0, r"cd /sdcard/ && rm -f -- 'Download/it'\''s $(x).pdf'");
        assert!(commands[0].1.contains(r"/storage/emulated/0/Download/it'\'''\''s $(x).pdf"), "{}", commands[0].1);
        let many: Vec<String> = (0..CHUNK + 1).map(|n| format!("DCIM/{n}.jpg")).collect();
        assert_eq!(remove_commands(&many).len(), 2);
        assert!(remove_commands(&[]).is_empty());
    }

    /// Listing and removal in a real shell: odd names go exactly, and nothing a link leads to is listed or removed.
    #[cfg(unix)]
    #[test]
    fn odd_names_are_removed_exactly_and_links_are_not_followed() {
        let dir = sim_core::scratch::Scratch::short("shared-odd");
        let sh = |line: &str| {
            let line = line.replace("/sdcard/", &quote(&dir.display().to_string()));
            std::process::Command::new("/bin/sh").args(["-c", &line]).output().expect("sh")
        };
        let listed = || {
            let out = sh(&list_command());
            parse_list(out.status.success(), &String::from_utf8_lossy(&out.stdout))
        };
        std::fs::create_dir_all(dir.join("DCIM")).expect("dirs");
        std::fs::create_dir_all(dir.join("private")).expect("dirs");
        std::fs::write(dir.join("private/keep"), b"x").expect("file");
        std::fs::write(dir.join("DCIM/before.jpg"), b"x").expect("file");
        let was = listed().expect("lists");
        let odd = ["-rf", "a b.jpg", "it's.jpg", "\"q\".jpg", "new\nline.jpg", "$(touch x).jpg", "*"];
        for name in odd {
            std::fs::write(dir.join("DCIM").join(name), b"x").expect("file");
        }
        // A name beside the folders that `echo` would read as an escape hides none of them.
        std::fs::write(dir.join("A\\cB"), b"x").expect("file");
        assert!(listed().expect("lists").contains("DCIM/before.jpg"));
        // A folder that is there but can't be read isn't an empty one.
        let refuse = "find() { return 1; }; ";
        let out = sh(&format!("{refuse}{}", list_command()));
        assert!(parse_list(out.status.success(), &String::from_utf8_lossy(&out.stdout)).is_err());
        std::os::unix::fs::symlink(dir.join("private"), dir.join("DCIM/out")).expect("link");
        std::os::unix::fs::symlink(dir.join("private/keep"), dir.join("DCIM/out.jpg")).expect("link");
        std::os::unix::fs::symlink(dir.join("private"), dir.join("Movies")).expect("link");
        let new = added(&was, &listed().expect("lists"));
        assert_eq!(new.iter().cloned().collect::<BTreeSet<_>>(), odd.iter().map(|n| format!("DCIM/{n}")).collect());
        for (remove, _) in remove_commands(&new) {
            assert!(sh(&remove).status.success(), "{remove}");
        }
        assert_eq!(listed().expect("lists"), was);
        assert!(dir.join("private/keep").exists() && dir.join("DCIM/out.jpg").exists());
    }

    /// Storage that isn't mounted, or shows only encrypted names, isn't storage without files.
    #[cfg(unix)]
    #[test]
    fn storage_that_is_not_there_yet_is_not_listed_as_empty() {
        let dir = sim_core::scratch::Scratch::short("shared-unmounted");
        let list = || {
            let line = list_command().replace("/sdcard/", &quote(&dir.display().to_string()));
            let out = std::process::Command::new("/bin/sh").args(["-c", &line]).output().expect("sh");
            parse_list(out.status.success(), &String::from_utf8_lossy(&out.stdout))
        };
        assert!(list().is_err(), "empty");
        std::fs::create_dir(dir.join("x9Qm,AAAA")).expect("dir");
        assert!(list().is_err(), "encrypted names");
        std::fs::create_dir(dir.join("Android")).expect("dir");
        assert_eq!(list().expect("lists"), BTreeSet::new());
    }

    /// The listing against a real shell and real files.
    #[cfg(unix)]
    #[test]
    fn the_listing_runs_in_a_shell() {
        let dir = sim_core::scratch::Scratch::short("shared-files");
        std::fs::create_dir_all(dir.join("DCIM/simee")).expect("dirs");
        std::fs::write(dir.join("DCIM/simee/a b.jpg"), b"x").expect("file");
        std::fs::write(dir.join("elsewhere"), b"x").expect("file");
        let line = list_command().replace("/sdcard/", &quote(&dir.display().to_string()));
        let out = std::process::Command::new("/bin/sh").args(["-c", &line]).output().expect("sh");
        let files = parse_list(out.status.success(), &String::from_utf8_lossy(&out.stdout)).expect("lists");
        assert_eq!(files, set(&["DCIM/simee/a b.jpg"]));
    }
}
