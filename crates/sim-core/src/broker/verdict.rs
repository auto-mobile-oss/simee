//! The host's admission verdict, shared by `sim-host` (which decides it) and the broker's pure
//! policies (pool, admission), which only read it. It lives here because `sim-host` depends on
//! `sim-core`, not the other way round; `sim_host::Verdict` is a re-export of this type.

use serde::{Deserialize, Serialize};

/// The admission decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// The host can take another job.
    Admit,
    /// Wait: busy or short of memory, but not in trouble.
    Hold,
    /// Shed work: memory is critically short.
    Backoff,
}

impl Verdict {
    /// `spectra load`'s exit status for the verdict.
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::Admit => 0,
            Verdict::Hold => 3,
            Verdict::Backoff => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_names() {
        assert_eq!(Verdict::Admit.exit_code(), 0);
        assert_eq!(Verdict::Hold.exit_code(), 3);
        assert_eq!(Verdict::Backoff.exit_code(), 4);
        assert_eq!(serde_json::to_string(&Verdict::Backoff).expect("serializes"), "\"backoff\"");
        assert_eq!(serde_json::from_str::<Verdict>("\"hold\"").expect("parses"), Verdict::Hold);
    }
}
