//! The screen-lock credential type of each Android user, read from `dumpsys lock_settings`
//! (#3787, part of #2447).
//!
//! Ported from AutoMobile's `parseLockSettingsCredentialType`. Each user's block under
//! `User State:` prints a `CredentialType:` line: API 30 prints `None`/`Pin`, API 34 and later
//! print `NONE`/`PIN`, and Android 10 prints the raw constant, where `2` is a PIN or a password
//! and so only says the lock is secure. Automotive keeps user 0 at `NONE` while the driver user
//! (10) holds the PIN, so a reader names the user it wants.

#[cfg(test)]
mod tests;

/// The kind of credential a user has set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialType {
    None,
    Pin,
    Password,
    Pattern,
    /// A value this reader doesn't know, or a PIN-or-password constant that doesn't say which.
    Unknown,
}

/// One user's lock: its kind and whether it is secure, when the dump says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockReading {
    pub kind: CredentialType,
    /// `None` when the dump's value says nothing about it.
    pub secure: Option<bool>,
}

/// The `CredentialType:` of `user`, or `None` when the dump has no such user or no type line.
pub fn credential(dump: &str, user: u32) -> Option<LockReading> {
    users(dump).into_iter().find_map(|(id, reading)| (id == user).then_some(reading))
}

/// Every user's reading, in dump order. A user whose block has no `CredentialType:` line is left out.
pub fn users(dump: &str) -> Vec<(u32, LockReading)> {
    let mut out = Vec::new();
    let mut current: Option<u32> = None;
    for line in dump.lines() {
        if let Some(id) = user_header(line) {
            current = Some(id);
        } else if !line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
            // A section at column 0 (`Storage:`, `StrongAuth:`) ends the user's block.
            current = None;
        } else if let Some(id) = current
            && let Some(value) = type_value(line)
            && !out.iter().any(|(seen, _)| *seen == id)
        {
            out.push((id, reading(value)));
        }
    }
    out
}

/// `  User 10` and nothing else: `User 0 [/data/system_de/0/spblob]:` is the storage section.
fn user_header(line: &str) -> Option<u32> {
    let digits = line.trim().strip_prefix("User ")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn type_value(line: &str) -> Option<&str> {
    line.trim_start().strip_prefix("CredentialType:")?.split_whitespace().next()
}

fn reading(value: &str) -> LockReading {
    let kind = match value.to_ascii_lowercase().as_str() {
        "none" | "-1" => CredentialType::None,
        "pin" | "3" => CredentialType::Pin,
        "password" | "4" => CredentialType::Password,
        "pattern" | "1" => CredentialType::Pattern,
        // Android 10's secure constant: a PIN or a password, which the dump doesn't tell apart.
        "2" => {
            return LockReading { kind: CredentialType::Unknown, secure: Some(true) };
        }
        _ => {
            return LockReading { kind: CredentialType::Unknown, secure: None };
        }
    };
    LockReading { kind, secure: Some(kind != CredentialType::None) }
}
