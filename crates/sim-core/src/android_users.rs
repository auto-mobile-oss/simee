//! `users` (#2474): Android's users from `pm list users` and `am get-current-user`.
//!
//! `pm` and `am` exit 0 when they fail, so the output is what says whether it worked: a list
//! with no `UserInfo{...}` row (an `Error:`, an exception, a service that isn't up) is an error,
//! never an empty list. A row reads `UserInfo{10:Work profile:1030} running`: the id, the name
//! (which may hold colons), the flags in hex, and `running` when the user is started.

use serde_json::{Value, json};

/// `UserInfo`'s flags (`android.content.pm.UserInfo`), lowest bit first.
const FLAGS: &[(u32, &str)] = &[
    (0x1, "primary"),
    (0x2, "admin"),
    (0x4, "guest"),
    (0x8, "restricted"),
    (0x10, "initialized"),
    (0x20, "managed_profile"),
    (0x40, "disabled"),
    (0x80, "quiet_mode"),
    (0x100, "ephemeral"),
    (0x200, "demo"),
    (0x400, "full"),
    (0x800, "system"),
    (0x1000, "profile"),
    (0x4000, "main"),
];

/// One user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: u32,
    pub name: String,
    pub flags: u32,
    /// Started (`running` after the row).
    pub running: bool,
}

impl User {
    /// The names of the flags that are set.
    pub fn flag_names(&self) -> Vec<&'static str> {
        FLAGS.iter().filter(|(bit, _)| self.flags & bit != 0).map(|(_, name)| *name).collect()
    }

    /// `guest`, `profile` (a work or clone profile), `restricted`, `demo`, `system` (user 0 on a
    /// headless build is only the system), or `full`.
    pub fn kind(&self) -> &'static str {
        let has = |f: u32| self.flags & f != 0;
        if has(0x4) {
            "guest"
        } else if has(0x20) || has(0x1000) {
            "profile"
        } else if has(0x8) {
            "restricted"
        } else if has(0x200) {
            "demo"
        } else if has(0x800) && !has(0x400) {
            "system"
        } else {
            "full"
        }
    }

    fn to_json(&self, current: Option<u32>) -> Value {
        json!({"id": self.id, "name": self.name, "kind": self.kind(), "flags": self.flags, "flag_names": self.flag_names(),
            "running": self.running, "current": current == Some(self.id)})
    }
}

/// `pm list users`' rows. An error when none parse, quoting what `pm` printed.
pub fn parse_list(out: &str) -> Result<Vec<User>, String> {
    let users: Vec<User> = out.lines().filter_map(parse_row).collect();
    if users.is_empty() {
        let said = out.trim();
        let said = if said.is_empty() { "nothing" } else { said };
        return Err(format!("`pm list users` listed no users (a device always has user 0): {}", said.lines().next().unwrap_or(said)));
    }
    Ok(users)
}

fn parse_row(line: &str) -> Option<User> {
    let rest = line.trim().strip_prefix("UserInfo{")?;
    let (inner, after) = rest.split_once('}')?;
    let (id, rest) = inner.split_once(':')?;
    // The flags are after the last colon; a name may have colons of its own.
    let (name, flags) = rest.rsplit_once(':')?;
    Some(User {
        id: id.parse().ok()?,
        name: name.to_owned(),
        flags: u32::from_str_radix(flags, 16).ok()?,
        running: after.split_whitespace().any(|w| w == "running"),
    })
}

/// `am get-current-user`'s number. `None` for anything else (an `Error:`, an old `am` with no such
/// command that prints its usage).
pub fn parse_current(out: &str) -> Option<u32> {
    let line = out.trim();
    if line.contains('\n') { None } else { line.parse().ok() }
}

/// `users`' result: `{count, current, users: [..]}`. `current` is null when `am` couldn't say.
pub fn to_json(users: &[User], current: Option<u32>) -> Value {
    json!({"count": users.len(), "current": current, "users": users.iter().map(|u| u.to_json(current)).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// API 34's output, with a work profile and a user whose name has a colon in it.
    const LIST: &str = "Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{10:Work: profile:1030} running\n\tUserInfo{11:Guest:4}\n";

    #[test]
    fn rows_have_id_name_flags_and_running() {
        let users = parse_list(LIST).expect("list");
        assert_eq!(users.len(), 3);
        assert_eq!((users[0].id, users[0].name.as_str(), users[0].flags, users[0].running), (0, "Owner", 0xc13, true));
        assert_eq!(users[1].name, "Work: profile");
        assert_eq!((users[1].kind(), users[1].running), ("profile", true));
        assert_eq!((users[2].kind(), users[2].running), ("guest", false));
        assert_eq!(users[0].kind(), "full");
        assert_eq!(users[0].flag_names(), ["primary", "admin", "initialized", "full", "system"]);
    }

    #[test]
    fn older_releases_print_no_running_marker_for_stopped_users() {
        let users = parse_list("Users:\n\tUserInfo{0:Owner:13} running\n\tUserInfo{10:Second:10}\n").expect("list");
        assert_eq!(users.iter().map(|u| u.running).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn a_list_with_no_rows_is_an_error_even_though_pm_exited_zero() {
        for out in ["", "Error: java.lang.IllegalStateException: system server is dead\n", "cmd: Can't find service: package\n"] {
            let e = parse_list(out).expect_err(out);
            assert!(e.contains("listed no users"), "{e}");
        }
        assert!(parse_list("Error: boom\n").expect_err("e").contains("Error: boom"));
        // A malformed row (flags not hex) isn't a user.
        assert!(parse_list("\tUserInfo{0:Owner:zz}\n").is_err());
    }

    #[test]
    fn the_current_user_is_one_number() {
        assert_eq!(parse_current("10\n"), Some(10));
        assert_eq!(parse_current("Error: Can't find service\n"), None);
        assert_eq!(parse_current("usage: am\n  get-current-user\n"), None);
        assert_eq!(parse_current(""), None);
    }

    #[test]
    fn the_result_marks_the_current_user() {
        let users = parse_list(LIST).expect("list");
        let v = to_json(&users, Some(10));
        assert_eq!((v["count"].as_u64(), v["current"].as_u64()), (Some(3), Some(10)));
        assert_eq!(v["users"][1]["current"], true);
        assert_eq!(v["users"][0]["current"], false);
        assert_eq!(to_json(&users, None)["current"], Value::Null);
    }
}
