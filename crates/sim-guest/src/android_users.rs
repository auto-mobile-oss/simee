//! `users` (#2474): Android's users from `pm list users` and `am get-current-user`.
//!
//! `pm` and `am` exit 0 when they fail, so the output is what says whether it worked: a list
//! with no `UserInfo{...}` row (an `Error:`, an exception, a service that isn't up) is an error,
//! never an empty list. A row reads `UserInfo{10:Work profile:1030} running`: the id, the name
//! (which may hold colons), the flags in hex, and `running` when the user is started.
//!
//! The native path (simee's guest agent, `{"op": "users"}`) reads the same fields from
//! IUserManager and ActivityManager; [`from_agent`] reads its reply into the same [`User`]s, so
//! both paths build one result with [`to_json`].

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

/// `pm list users`' rows. An error when none parse, quoting what `pm` printed. A `UserInfo{` row
/// that doesn't parse is skipped; [`parse_list_exact`] is for a caller that can't miss a user.
pub fn parse_list(out: &str) -> Result<Vec<User>, String> {
    let users: Vec<User> = out.lines().filter_map(parse_row).collect();
    non_empty(users, out)
}

/// [`parse_list`] for a caller that must see every user (an app can still be installed for the
/// one it skipped): a `UserInfo{` row that doesn't parse is an error naming the row.
pub fn parse_list_exact(out: &str) -> Result<Vec<User>, String> {
    let mut users = Vec::new();
    for line in out.lines() {
        match parse_row(line) {
            Some(user) => users.push(user),
            None if line.trim().starts_with("UserInfo{") => {
                return Err(format!("`pm list users` printed a user row simee can't read: {}", line.trim()));
            }
            None => {}
        }
    }
    non_empty(users, out)
}

fn non_empty(users: Vec<User>, out: &str) -> Result<Vec<User>, String> {
    if users.is_empty() {
        let said = out.trim();
        let said = if said.is_empty() { "nothing" } else { said };
        return Err(format!("`pm list users` listed no users (a device always has user 0): {}", said.lines().next().unwrap_or(said)));
    }
    Ok(users)
}

fn parse_row(line: &str) -> Option<User> {
    let rest = line.trim().strip_prefix("UserInfo{")?;
    // A name may hold `}` as well as `:`: the row ends at the last `}`, and `running` follows it.
    let (inner, after) = rest.rsplit_once('}')?;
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

/// The guest agent's request for the users.
pub fn agent_request() -> Value {
    json!({"op": "users"})
}

/// The guest agent's reply to [`agent_request`] (`{users: [{id, name, flags, running}], current}`):
/// the users and the current one. A reply with no user is an error, as `pm list users`' is.
pub fn from_agent(reply: &Value) -> Result<(Vec<User>, Option<u32>), String> {
    let rows = reply["users"].as_array().ok_or("the guest agent's users reply has no `users` list")?;
    let users = rows
        .iter()
        .map(|u| {
            let num = |k: &str| u[k].as_u64().and_then(|n| u32::try_from(n).ok());
            Some(User {
                id: num("id")?,
                name: u["name"].as_str()?.to_owned(),
                flags: num("flags")
                    .or_else(|| u["flags"].as_i64().and_then(|n| i32::try_from(n).ok()).map(|n| u32::from_ne_bytes(n.to_ne_bytes())))?,
                running: u["running"].as_bool()?,
            })
        })
        .collect::<Option<Vec<User>>>()
        .ok_or_else(|| format!("the guest agent sent a user row simee can't read: {reply}"))?;
    if users.is_empty() {
        return Err("the guest agent listed no users (a device always has user 0)".to_owned());
    }
    let current = reply["current"].as_u64().and_then(|n| u32::try_from(n).ok());
    Ok((users, current))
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

    /// `UserInfo.toString()` prints `UserInfo{id:name:flags}`; `pm list users` adds ` running`.
    #[test]
    fn a_name_with_a_closing_brace_is_one_user() {
        let users = parse_list("Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{10:a}b:10}\n").expect("list");
        assert_eq!(
            users.iter().map(|u| (u.id, u.name.as_str(), u.flags, u.running)).collect::<Vec<_>>(),
            [(0, "Owner", 0xc13, true), (10, "a}b", 0x10, false)]
        );
        assert_eq!(parse_list_exact("\tUserInfo{11:}:4} running\n").expect("list")[0].name, "}");
    }

    #[test]
    fn the_exact_list_refuses_a_user_row_it_cannot_read() {
        let err = parse_list_exact("Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{x:Bad:1}\n").expect_err("unreadable row");
        assert!(err.contains("UserInfo{x:Bad:1}"), "{err}");
        // The lenient list keeps skipping it, and other lines are no rows.
        assert_eq!(parse_list("\tUserInfo{0:Owner:c13}\n\tUserInfo{x:Bad:1}\n").expect("list").len(), 1);
        assert_eq!(parse_list_exact("Users:\n\tUserInfo{0:Owner:c13}\n").expect("list").len(), 1);
        assert!(parse_list_exact("Error: x\n").is_err());
    }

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

    /// The agent's reply reads into the same users and result as `pm list users`' rows; a Java
    /// `int` with the top bit set (a negative flags field) is the same bits.
    #[test]
    fn the_agents_reply_builds_the_same_result_as_pm() {
        let reply = json!({"ok": true, "current": 10, "users": [
            {"id": 0, "name": "Owner", "flags": 0xc13, "running": true},
            {"id": 10, "name": "Work: profile", "flags": 0x1030, "running": true},
            {"id": 11, "name": "Guest", "flags": 4, "running": false}]});
        let (users, current) = from_agent(&reply).expect("reply");
        assert_eq!(users, parse_list(LIST).expect("list"));
        assert_eq!(to_json(&users, current), to_json(&parse_list(LIST).expect("list"), Some(10)));
        let negative = json!({"current": 0, "users": [{"id": 0, "name": "x", "flags": -2147483648i64, "running": true}]});
        assert_eq!(from_agent(&negative).expect("reply").0[0].flags, 0x8000_0000);
        assert_eq!(agent_request(), json!({"op": "users"}));
    }

    #[test]
    fn an_agent_reply_with_no_user_or_a_bad_row_is_an_error() {
        assert!(from_agent(&json!({"users": [], "current": 0})).expect_err("empty").contains("listed no users"));
        assert!(from_agent(&json!({"current": 0})).is_err());
        assert!(
            from_agent(&json!({"users": [{"id": "0", "name": "x", "flags": 0, "running": true}]})).expect_err("bad").contains("can't read")
        );
        assert_eq!(from_agent(&json!({"users": [{"id": 0, "name": "x", "flags": 0, "running": true}]})).expect("no current").1, None);
    }
}
