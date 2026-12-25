//! An app's keystore from the host (#2517): `keystore_cli_v2`, in every system image, run as the
//! app's uid, which is whose keys the keystore serves. No code in the app: `run-as` reaches a
//! debuggable app on any image, `su <uid>` any app on an image with root. User 0's app.
//! `sim_core::keystore::cli` reads what it prints.

use sim_core::keystore::cli::{LIST, Listing, check_deletable};

use crate::apps::{Adb, shell_quote};
use crate::files::{Access, Allow, locate};

/// How many entries one shell line deletes: a process each on the guest, under the call's deadline.
const DELETES_PER_CALL: usize = 50;

impl Adb {
    /// The aliases of `package`'s keys, sorted.
    pub fn keystore_aliases(&self, package: &str) -> Result<Vec<String>, String> {
        let access = self.keystore_access(package)?;
        Ok(self.keystore_list(&access, package)?.aliases())
    }

    /// Deletes `package`'s key `alias`, or every key it has, and lists them again: the aliases that
    /// are gone. A key that is still there after its delete is an error.
    pub fn keystore_delete(&self, package: &str, alias: Option<&str>) -> Result<Vec<String>, String> {
        let access = self.keystore_access(package)?;
        let held = self.keystore_list(&access, package)?;
        let mut wanted = held.aliases();
        if let Some(alias) = alias {
            if !wanted.iter().any(|a| a == alias) {
                return Err(format!("{package} has no key `{alias}` (it has: {})", named(&wanted)));
            }
            wanted = vec![alias.to_owned()];
        }
        let entries: Vec<&str> = wanted.iter().flat_map(|a| held.entries_of(a)).collect();
        for entry in &entries {
            check_deletable(entry).map_err(|e| format!("{e}; nothing was deleted"))?;
        }
        if entries.is_empty() {
            return Ok(wanted);
        }
        for some in entries.chunks(DELETES_PER_CALL) {
            let names = some.iter().map(|e| shell_quote(e)).collect::<Vec<_>>().join(" ");
            self.keystore_run(&access, package, &format!("for k in {names}; do keystore_cli_v2 delete --name=\"$k\"; done"))?;
        }
        let left = self.keystore_list(&access, package)?.aliases();
        let (kept, deleted): (Vec<String>, Vec<String>) = wanted.into_iter().partition(|a| left.contains(a));
        if kept.is_empty() {
            return Ok(deleted);
        }
        Err(format!(
            "still in {package}'s keystore after `keystore_cli_v2 delete`: {} (the delete failed, or the running app made it again); deleted: {}",
            named(&kept),
            named(&deleted)
        ))
    }

    fn keystore_access(&self, package: &str) -> Result<Access, String> {
        self.access(&locate(&format!("/data/data/{package}"))?, Allow::default()).map_err(|e| {
            if e.starts_with("can't reach") {
                return format!("unsupported: the keystore serves an app's keys to the app's own uid only, and simee {e}");
            }
            e
        })
    }

    fn keystore_list(&self, access: &Access, package: &str) -> Result<Listing, String> {
        Listing::parse(&self.keystore_run(access, package, LIST)?).map_err(|e| format!("can't list {package}'s keys: {e}"))
    }

    /// `script` as `package`'s uid: what it printed, whatever its exit status.
    fn keystore_run(&self, access: &Access, package: &str, script: &str) -> Result<String, String> {
        let line = match access {
            Access::Root | Access::Su => {
                let script = shell_quote(script);
                access.wrap(&format!("uid=$(stat -c %u /data/user/0/{package}) && exec su \"$uid\" sh -c {script}"))
            }
            Access::RunAs(_) | Access::Shell => access.wrap(script),
        };
        self.shell_output(&line, self.deadlines.install).map(|(_, text)| text)
    }
}

fn named(aliases: &[String]) -> String {
    if aliases.is_empty() { "none".to_owned() } else { aliases.iter().map(|a| format!("`{a}`")).collect::<Vec<_>>().join(", ") }
}

#[cfg(all(test, unix))]
mod tests {
    use sim_core::scratch::Scratch;

    use super::*;
    use crate::testing::write_keystore_guest;

    fn guest(tag: &str, api: u32, keys: &str) -> (Adb, Scratch) {
        let dir = Scratch::short(&format!("sa-keys-{tag}"));
        write_keystore_guest(&dir, api, keys);
        (Adb::bound(dir.join("adb"), "emulator-5554".into()), dir)
    }

    fn keys(dir: &Scratch) -> String {
        std::fs::read_to_string(dir.join("keys")).expect("keys")
    }

    fn calls(dir: &Scratch) -> Vec<String> {
        std::fs::read_to_string(dir.join("log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_debuggable_apps_keys_are_listed_and_deleted_through_run_as() {
        let (adb, dir) = guest("runas", 35, "session\nit's\ntwo words\n");
        assert_eq!(adb.keystore_aliases("com.example.app").expect("list"), ["it's", "session", "two words"]);
        assert_eq!(
            calls(&dir),
            ["run-as com.example.app id -u", "run-as com.example.app sh -c 'getprop ro.build.version.sdk; keystore_cli_v2 list'"]
        );
        assert_eq!(adb.keystore_delete("com.example.app", Some("it's")).expect("one"), ["it's"]);
        assert_eq!(keys(&dir), "session\ntwo words\n");
        assert_eq!(adb.keystore_delete("com.example.app", None).expect("all"), ["session", "two words"]);
        assert_eq!(keys(&dir), "");
        assert_eq!(adb.keystore_delete("com.example.app", None).expect("none left"), Vec::<String>::new());
    }

    #[test]
    fn a_release_app_needs_root_and_runs_as_its_uid() {
        let (adb, dir) = guest("su", 36, "token\n");
        let e = adb.keystore_aliases("com.example.release").expect_err("no root");
        assert!(e.starts_with("unsupported: ") && e.contains("isn't debuggable") && e.contains("userdebug"), "{e}");
        std::fs::write(dir.join("rooted"), "").expect("rooted");
        assert_eq!(adb.keystore_aliases("com.example.release").expect("as root"), ["token"]);
        let last = calls(&dir).pop().unwrap_or_default();
        assert!(last.starts_with("su 0 sh -c 'uid=$(stat -c %u /data/user/0/com.example.release) && exec su \"$uid\" sh -c "), "{last}");
        assert_eq!(std::fs::read_to_string(dir.join("uid")).expect("uid").trim(), "10456");
        let e = adb.keystore_aliases("com.example.absent").expect_err("not installed");
        assert!(e.contains("isn't installed"), "{e}");
    }

    #[test]
    fn before_api_31_every_entry_of_an_alias_goes() {
        let (adb, dir) = guest("legacy", 30, "USRPKEY_session\nUSRCERT_session\nUSRSKEY_aes\n");
        assert_eq!(adb.keystore_aliases("com.example.app").expect("list"), ["aes", "session"]);
        assert_eq!(adb.keystore_delete("com.example.app", Some("session")).expect("reset"), ["session"]);
        assert_eq!(keys(&dir), "USRSKEY_aes\n");
    }

    #[test]
    fn a_delete_that_cannot_be_done_says_so_and_what_it_left() {
        let (adb, dir) = guest("kept", 35, "session\nsticky\n");
        let e = adb.keystore_delete("com.example.app", Some("other")).expect_err("absent");
        assert_eq!(e, "com.example.app has no key `other` (it has: `session`, `sticky`)");
        std::fs::write(dir.join("sticky"), "sticky").expect("sticky");
        let e = adb.keystore_delete("com.example.app", None).expect_err("one stays");
        assert!(e.contains("delete`: `sticky` (") && e.ends_with("deleted: `session`"), "{e}");
        // A name the CLI would read as another key's: refused before any delete.
        std::fs::write(dir.join("keys"), "a\na \n").expect("keys");
        let e = adb.keystore_delete("com.example.app", None).expect_err("trailing space");
        assert!(e.ends_with("nothing was deleted") && keys(&dir) == "a\na \n", "{e}");
    }
}
