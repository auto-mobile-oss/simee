//! Windows named pipes as the API's endpoint (#246): which pipe a name means, who may open it.
//!
//! The device API listens on a Unix socket where there are any, and on a named pipe on Windows,
//! which has no Unix sockets in std. A pipe is named `\\.\pipe\<name>`; `SIMEE_SOCKET` and
//! `--socket` take that, or the bare `<name>`. Everything here is plain text handling with no FFI
//! and no Windows types, so it is tested on every host; `sim-api`'s `transport` makes the pipe.
//!
//! A pipe's default access control lets Everyone read it, so the server gives its pipe a
//! descriptor of its own: [`owner_only_sddl`], the one account that started it and nobody else,
//! not even the administrators. The SIDs come from `sim-winpipe`, which asks the OS.

use std::ffi::OsStr;

/// What every local named pipe's path starts with.
pub const PREFIX: &str = r"\\.\pipe\";

/// The longest a pipe's name can be (`CreateNamedPipe`'s limit on the part after the prefix).
const MAX_NAME: usize = 256;

/// The full path `endpoint` means: `\\.\pipe\<name>` as written (the prefix in any case), or a bare
/// `<name>`, which gets the prefix. A path to a file, or a pipe on another machine, is an error
/// that says what is accepted.
pub fn resolve(endpoint: &OsStr) -> Result<String, String> {
    let text = endpoint.to_str().ok_or_else(|| format!("`{}` is not a pipe name: it is not valid Unicode", endpoint.to_string_lossy()))?;
    let name = match text.get(..PREFIX.len()) {
        Some(head) if head.eq_ignore_ascii_case(PREFIX) => &text[PREFIX.len()..],
        _ => text,
    };
    if name.is_empty() || name.len() > MAX_NAME || name.contains(['\\', '/', '\0']) {
        return Err(format!(
            "`{text}` is not a pipe name: use `{PREFIX}<name>` or just `<name>` (1 to {MAX_NAME} characters, no slashes); \
             the API on Windows is a named pipe, not a file"
        ));
    }
    Ok(format!("{PREFIX}{name}"))
}

/// The default pipe, one per account so two users of a machine each have a server and neither
/// takes the other's name: `\\.\pipe\simee-<sid>`, from the account's SID, which is unique where
/// a user name is not (two domains can both have an `ann`; names in other scripts have no ASCII
/// letters to keep). With no SID (the OS wouldn't say), the user name with the characters a pipe
/// name or a shell would trip on turned to `_`, or `user` when there is none: a name that two
/// accounts can share, which costs one of them its server and nothing else, since the pipe is
/// private to whoever creates it.
pub fn default_endpoint(sid: Option<&str>, user: Option<&str>) -> String {
    if let Some(sid) = sid.filter(|sid| is_sid(sid)) {
        return format!("{PREFIX}simee-{sid}");
    }
    let user: String = user
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .take(64)
        .collect();
    let user = if user.is_empty() { "user" } else { &user };
    format!("{PREFIX}simee-{user}")
}

/// A security descriptor, as SDDL, that makes `sid` the object's owner and gives it full access
/// while everyone else gets none. The owner is named, not left to the creating token's default
/// (an elevated token's is the Administrators group), so a client can check the pipe's owner
/// against its own account (`sim-winpipe`'s `owner_sid`). The DACL is protected (`P`: nothing is
/// inherited into it) with one allow entry. Full access includes making more instances of the pipe, which the server does for each client.
///
/// An error for anything that is not a SID (`S-1-5-21-…`), so text from outside can't add entries.
pub fn owner_only_sddl(sid: &str) -> Result<String, String> {
    if !is_sid(sid) {
        return Err(format!("`{sid}` is not a SID"));
    }
    Ok(format!("O:{sid}D:P(A;;GA;;;{sid})"))
}

/// Whether `text` is a SID in its string form: `S-<revision>-<authority>` and sub-authorities,
/// all decimal.
fn is_sid(text: &str) -> bool {
    let mut parts = text.split('-');
    parts.next() == Some("S")
        && parts.clone().count() >= 2
        && parts.all(|p| !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(text: &str) -> Result<String, String> {
        resolve(OsStr::new(text))
    }

    #[test]
    fn a_pipe_path_or_a_bare_name_is_a_pipe() {
        assert_eq!(resolved(r"\\.\pipe\simee-ann").as_deref(), Ok(r"\\.\pipe\simee-ann"));
        assert_eq!(resolved(r"\\.\PIPE\Simee").as_deref(), Ok(r"\\.\pipe\Simee"), "the prefix in any case, the name kept");
        assert_eq!(resolved("simee-test").as_deref(), Ok(r"\\.\pipe\simee-test"));
        assert_eq!(resolved("with space.and.dots").as_deref(), Ok(r"\\.\pipe\with space.and.dots"));
    }

    #[test]
    fn anything_else_is_refused_with_what_is_accepted() {
        for bad in ["", r"\\.\pipe\", r"C:\Temp\simee.sock", "/tmp/simee.sock", r"\\server\pipe\simee", r"\\.\pipe\a\b", "a/b"] {
            let err = resolved(bad).expect_err(bad);
            assert!(err.contains(r"\\.\pipe\<name>") && err.contains("not a file"), "{bad}: {err}");
        }
        assert!(resolved(&"x".repeat(MAX_NAME)).is_ok());
        assert!(resolved(&"x".repeat(MAX_NAME + 1)).is_err());
    }

    #[test]
    fn the_default_pipe_is_named_for_the_sid() {
        let ann = "S-1-5-21-1004336348-1177238915-682003330-1001";
        let other = "S-1-5-21-1004336348-1177238915-682003330-1002";
        assert_eq!(default_endpoint(Some(ann), Some("ann")), format!(r"\\.\pipe\simee-{ann}"));
        // Two accounts with the same user name, or none that survive sanitizing, differ by SID.
        assert_ne!(default_endpoint(Some(ann), Some("ann")), default_endpoint(Some(other), Some("ann")));
        assert_ne!(default_endpoint(Some(ann), Some("张三")), default_endpoint(Some(other), Some("李四")));
        // Not a SID: ignored, never put in a pipe name.
        assert_eq!(default_endpoint(Some(r"..\x"), Some("ann")), r"\\.\pipe\simee-ann");
    }

    #[test]
    fn without_a_sid_the_default_pipe_is_named_for_the_user() {
        assert_eq!(default_endpoint(None, Some("ann")), r"\\.\pipe\simee-ann");
        assert_eq!(default_endpoint(None, Some("Ann Lee")), r"\\.\pipe\simee-Ann_Lee");
        assert_eq!(default_endpoint(None, Some(r"..\bob")), r"\\.\pipe\simee-.._bob");
        assert_eq!(default_endpoint(None, Some("")), r"\\.\pipe\simee-user");
        assert_eq!(default_endpoint(None, None), r"\\.\pipe\simee-user");
        assert_eq!(default_endpoint(None, Some(&"é".repeat(100))).len(), PREFIX.len() + "simee-".len() + 64);
        // What it makes is a pipe `resolve` accepts as written.
        for (sid, user) in [(Some("S-1-5-18"), None), (None, Some("a b")), (None, None)] {
            let path = default_endpoint(sid, user);
            assert_eq!(resolved(&path).as_deref(), Ok(path.as_str()));
        }
    }

    #[test]
    fn the_descriptor_names_one_sid_and_nothing_else() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";
        assert_eq!(
            owner_only_sddl(sid).as_deref(),
            Ok("O:S-1-5-21-1004336348-1177238915-682003330-1001D:P(A;;GA;;;S-1-5-21-1004336348-1177238915-682003330-1001)")
        );
        for bad in ["", "S-1", "S-1-", "S-1-5-21-x", "S-1-5-21-1)(A;;GA;;;WD", "WD", "D:P(A;;GA;;;WD)", "s-1-5-18", " S-1-5-18"] {
            assert!(owner_only_sddl(bad).is_err(), "{bad:?}");
        }
        assert!(owner_only_sddl("S-1-5-18").is_ok(), "a well-known SID is short");
    }
}
