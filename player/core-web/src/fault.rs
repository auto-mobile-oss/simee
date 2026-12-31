//! Why something of a recording can't be read: a kind for the program, the file, and the reason in words.

use std::fmt;

use sim_recording::untrusted::Error;

/// See the module's comment. The file and the reason may quote the recording: show them as text alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// [`Error::kind`]: `missing`, `format`, `version`, `limit` or `changed`.
    pub kind: &'static str,
    /// The file's path in the recording, when it is about one.
    pub file: Option<String>,
    pub reason: String,
}

impl Fault {
    pub fn new(error: &Error, file: &str) -> Fault {
        Fault { kind: error.kind(), file: Some(file.to_owned()), reason: error.to_string() }
    }

    /// One that is about no file.
    pub fn plain(error: &Error) -> Fault {
        Fault { kind: error.kind(), file: None, reason: error.to_string() }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Fault {}

/// Refuses more than `max` bytes for `file`, before anything is copied.
pub fn within(len: u64, max: usize, file: &str) -> Result<(), Fault> {
    if len <= max as u64 {
        return Ok(());
    }
    Err(Fault::new(&Error::Limit(format!("{file}: {len} bytes at once, and at most {max} are read")), file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_has_its_kind_its_file_and_its_reason() {
        let fault = Fault::new(&Error::Version("made by a newer simee".into()), "manifest.json");
        assert_eq!(
            (fault.kind, fault.file.as_deref(), fault.to_string().as_str()),
            ("version", Some("manifest.json"), "made by a newer simee")
        );
        assert_eq!(Fault::plain(&Error::Missing("x".into())).file, None);
        assert_eq!((within(5, 5, "a"), within(6, 5, "a").map_err(|f| f.kind)), (Ok(()), Err("limit")));
    }
}
