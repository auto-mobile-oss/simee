//! An app's keys through `keystore_cli_v2`, the keystore client every system image ships in
//! `/system/bin` (#2517). The keystore serves the caller's uid its own keys, so run as the app's uid
//! (`run-as` for a debuggable app, `su <uid>` on an image with root) it lists and deletes that app's
//! keys with no code in the app. `sim_android::keystore` runs it; this reads what it prints.

use std::collections::BTreeSet;

/// The guest's API level, then the caller's keystore entries: what [`Listing::parse`] reads.
pub const LIST: &str = "getprop ro.build.version.sdk; keystore_cli_v2 list";

/// Before API 31 `AndroidKeyStore` kept an alias as up to three entries (a private key, its
/// certificate and the chain above it, or a secret key), each named with its kind first
/// (`android.security.Credentials`).
const KINDS: [&str; 4] = ["USRPKEY_", "USRSKEY_", "USRCERT_", "CACERT_"];

/// The entries of one app's keystore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    /// Whether entries are named with their kind (API 30 and older).
    kinds: bool,
    entries: Vec<String>,
}

impl Listing {
    /// Reads [`LIST`]'s output. An error is the last line it printed. An alias with a line break in
    /// it reads as its first line.
    pub fn parse(out: &str) -> Result<Listing, String> {
        let mut lines = out.lines();
        let api = lines.next().and_then(|l| l.trim().parse::<u32>().ok());
        let (Some(api), true) = (api, lines.any(|l| l == "Keys:")) else {
            return Err(out.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output").to_owned());
        };
        Ok(Listing { kinds: api < 31, entries: lines.filter_map(|l| l.strip_prefix("  ")).map(str::to_owned).collect() })
    }

    fn alias<'a>(&self, entry: &'a str) -> &'a str {
        KINDS.iter().filter(|_| self.kinds).find_map(|k| entry.strip_prefix(k)).unwrap_or(entry)
    }

    /// The aliases as the app names them, sorted.
    pub fn aliases(&self) -> Vec<String> {
        self.entries.iter().map(|e| self.alias(e)).collect::<BTreeSet<_>>().into_iter().map(str::to_owned).collect()
    }

    /// The entries that make up `alias`.
    pub fn entries_of<'a>(&'a self, alias: &'a str) -> impl Iterator<Item = &'a str> {
        self.entries.iter().map(String::as_str).filter(move |e| self.alias(e) == alias)
    }
}

/// Refuses a name `keystore_cli_v2 delete --name=` would read as another one: its argument parser
/// trims whitespace off the end and reads a value that isn't ASCII as empty.
pub fn check_deletable(entry: &str) -> Result<(), String> {
    if entry.is_ascii() && !entry.is_empty() && !entry.ends_with(|c: char| c.is_ascii_whitespace() || c == '\u{b}') {
        return Ok(());
    }
    Err(format!("`{entry}` can't be named to `keystore_cli_v2`, which takes ASCII names with no space at the end"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_keystore2_listing_is_the_apps_own_aliases() {
        let l = Listing::parse("35\nKeys:\n  session\n  USRPKEY_odd\n  _androidx_security_master_key_\n  two words\n").unwrap();
        assert_eq!(l.aliases(), ["USRPKEY_odd", "_androidx_security_master_key_", "session", "two words"]);
        assert_eq!(l.entries_of("session").collect::<Vec<_>>(), ["session"]);
        assert_eq!(l.entries_of("odd").count(), 0);
        assert_eq!(Listing::parse("36\nKeys:\n").unwrap().aliases(), Vec::<String>::new());
    }

    #[test]
    fn before_api_31_an_alias_is_several_entries() {
        let l = Listing::parse("30\nKeys:\n  USRCERT_session\n  USRPKEY_session\n  USRSKEY_aes\n  native\n").unwrap();
        assert_eq!(l.aliases(), ["aes", "native", "session"]);
        assert_eq!(l.entries_of("session").collect::<Vec<_>>(), ["USRCERT_session", "USRPKEY_session"]);
        assert_eq!(l.entries_of("native").collect::<Vec<_>>(), ["native"]);
    }

    #[test]
    fn a_failed_listing_is_never_an_empty_one() {
        let says = |out: &str| Listing::parse(out).unwrap_err();
        assert_eq!(
            says("35\nListKeys failed: Status(-8, EX_SERVICE_SPECIFIC): '6: '\n"),
            "ListKeys failed: Status(-8, EX_SERVICE_SPECIFIC): '6: '"
        );
        assert_eq!(says("35\nsh: keystore_cli_v2: inaccessible or not found\n"), "sh: keystore_cli_v2: inaccessible or not found");
        assert_eq!(
            says("stat: '/data/user/0/com.example': No such file or directory\n"),
            "stat: '/data/user/0/com.example': No such file or directory"
        );
        assert_eq!(says(""), "no output");
    }

    #[test]
    fn a_name_the_cli_would_read_as_another_is_refused() {
        for ok in ["session", "two words", " leading", "a'b", "--name=x"] {
            assert_eq!(check_deletable(ok), Ok(()), "{ok}");
        }
        for bad in ["", "clé", "trailing ", "tab\t"] {
            assert!(check_deletable(bad).unwrap_err().contains("ASCII"), "{bad}");
        }
    }
}
