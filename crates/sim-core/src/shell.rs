//! Words for a POSIX shell: [`quote`] leaves a plain word as is and single-quotes anything else,
//! for the command lines simee prints or hands to a shell (`apple_setup`'s plans, the guest's
//! `settings` command).

/// `text` for a POSIX shell: as is when it is plain, else in single quotes.
pub fn quote(text: &str) -> String {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./=:@%+-,".contains(&b));
    if plain { text.to_owned() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_is_posix() {
        assert_eq!(quote("/opt/homebrew/bin/brew"), "/opt/homebrew/bin/brew");
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
    }
}
