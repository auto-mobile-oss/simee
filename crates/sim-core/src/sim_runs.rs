//! The iOS simulators simee booted and hasn't stopped (#6422): one file each in `<state dir>/simulators`, written
//! once a boot is over and removed before simee asks the device to stop. A device that is off with its file still
//! there went away by itself, or somebody outside simee stopped it: CoreSimulator doesn't say which. Whoever
//! removes the file reports it, so a loss is reported once. The Android twin is `simee-android`'s `loss`.

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::perf::{private_dir, replace_file};

/// The directory in simee's state directory.
pub const DIR: &str = "simulators";

/// One simulator simee booted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub udid: String,
    pub runtime: String,
    /// The runtime's folder as the device booted: the service no longer names it once the image is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    pub booted_at_ms: u64,
}

/// The runs kept in one directory.
#[derive(Clone, Debug)]
pub struct Runs(PathBuf);

impl Runs {
    pub fn new(dir: impl Into<PathBuf>) -> Runs {
        Runs(dir.into())
    }

    /// `None` for a name that is no UDID: it never becomes a path.
    fn file(&self, udid: &str) -> Option<PathBuf> {
        crate::device::is_udid(udid).then(|| self.0.join(format!("{udid}.json")))
    }

    /// Says that `run` has booted.
    pub fn booted(&self, run: &Run) -> io::Result<()> {
        let file = self.file(&run.udid).ok_or_else(|| io::Error::other(format!("`{}` is no UDID", run.udid)))?;
        private_dir(&self.0)?;
        replace_file(&file, &serde_json::to_vec(run).map_err(io::Error::other)?)
    }

    pub fn get(&self, udid: &str) -> Option<Run> {
        let run: Run = serde_json::from_slice(&std::fs::read(self.file(udid)?).ok()?).ok()?;
        (run.udid == udid).then_some(run)
    }

    /// Ends the run of `udid`: whether this call is the one that did.
    pub fn end(&self, udid: &str) -> bool {
        self.file(udid).is_some_and(|f| std::fs::remove_file(f).is_ok())
    }

    /// Whether any is kept: what a listing asks before it looks at each device.
    pub fn any(&self) -> bool {
        std::fs::read_dir(&self.0).is_ok_and(|mut d| d.next().is_some())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn a_run_is_kept_until_one_caller_ends_it() {
        let dir = Scratch::new("sim-runs");
        let runs = Runs::new(dir.join("simulators"));
        let udid = "2EC68143-19D1-4FEC-AC4F-DACC200FE9A9";
        assert!(!runs.any() && runs.get(udid).is_none() && !runs.end(udid));
        let run = Run { udid: udid.into(), runtime: "iOS-27-2".into(), root: Some("/r".into()), booted_at_ms: 5 };
        runs.booted(&run).unwrap();
        assert_eq!((runs.any(), runs.get(udid)), (true, Some(run.clone())));
        assert!(runs.end(udid) && !runs.end(udid) && !runs.any());
        assert!(runs.booted(&Run { udid: "../x".into(), ..run }).is_err());
    }
}
