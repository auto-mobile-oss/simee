//! The head unit's certificate and key: the user's. The phone's Android Auto app only completes a
//! handshake with a certificate that chains to its own trust anchor, and simee ships none (no
//! Google key material, no key published with another project). `car_start` says so when these
//! are missing (docs/research/car-head-unit-protocol.md).

use std::path::PathBuf;

/// Names a PEM file holding the head unit's certificate chain.
pub const CERT_VAR: &str = "SIMEE_CAR_CERT";
/// Names a PEM file holding the matching private key.
pub const KEY_VAR: &str = "SIMEE_CAR_KEY";

/// Where the user's certificate and key are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// What is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    Both,
    Cert,
    Key,
}

impl Source {
    /// From the environment (`get` is `std::env::var(..).ok()` in the caller); an empty value is
    /// unset.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Self, Missing> {
        let var = |name| get(name).filter(|v| !v.trim().is_empty()).map(PathBuf::from);
        match (var(CERT_VAR), var(KEY_VAR)) {
            (Some(cert), Some(key)) => Ok(Self { cert, key }),
            (None, None) => Err(Missing::Both),
            (None, Some(_)) => Err(Missing::Cert),
            (Some(_), None) => Err(Missing::Key),
        }
    }
}

impl Missing {
    /// What `car_start` tells the user.
    pub fn explain(self) -> String {
        let what = match self {
            Self::Both => format!("{CERT_VAR} and {KEY_VAR} aren't set"),
            Self::Cert => format!("{CERT_VAR} isn't set"),
            Self::Key => format!("{KEY_VAR} isn't set"),
        };
        format!(
            "simee's own head unit needs a certificate and key for the phone to accept: {what}. Android Auto trusts only certificates that chain to \
             Google's Automotive Link root, and simee ships none: supply your own (PEM files, by path in {CERT_VAR} and {KEY_VAR}). \
             Without them, use the Desktop Head Unit (`emu -provision-dhu -accept-licenses`)"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_string())
    }

    #[test]
    fn both_variables_make_a_source() {
        let s = Source::from_env(env(&[(CERT_VAR, "/c.pem"), (KEY_VAR, "/k.pem")])).unwrap();
        assert_eq!((s.cert, s.key), (PathBuf::from("/c.pem"), PathBuf::from("/k.pem")));
    }

    #[test]
    fn says_which_is_missing() {
        assert_eq!(Source::from_env(env(&[])), Err(Missing::Both));
        assert_eq!(Source::from_env(env(&[(KEY_VAR, "/k")])), Err(Missing::Cert));
        assert_eq!(Source::from_env(env(&[(CERT_VAR, "/c"), (KEY_VAR, "  ")])), Err(Missing::Key));
    }

    #[test]
    fn the_explanation_names_the_variables_and_the_way_out() {
        let text = Missing::Both.explain();
        for needle in [CERT_VAR, KEY_VAR, "Automotive Link", "-provision-dhu"] {
            assert!(text.contains(needle), "{needle}: {text}");
        }
        assert!(Missing::Key.explain().contains(&format!("{KEY_VAR} isn't set")));
    }
}
