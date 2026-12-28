//! The drive a running device's files are on (#5615): when it is unplugged or unmounted, the machine
//! stops and says so, instead of running on with a disk that answers every write with an error.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sim_core::mounts::{Watch, missing};

const LOOK: Duration = Duration::from_secs(1);

/// Refuses to start while a drive that emu's directories should be on isn't mounted.
pub fn check() -> anyhow::Result<()> {
    use sim_core::mounts::{OWN, PLACES, refuse};
    refuse(OWN).and_then(|()| refuse(PLACES)).map_err(anyhow::Error::msg)
}

/// The volume of one AVD.
pub struct Drive {
    watch: Option<Watch>,
    seen_gone: Arc<AtomicBool>,
}

impl Drive {
    /// Watches the volume `avd_dir` is on; `stop` is called once when it is gone. A device on the
    /// system's own volume needs no watching.
    pub fn start(avd_dir: &Path, stop: impl FnOnce() + Send + 'static) -> Drive {
        // Also remembers where it is mounted, for a start without it.
        let _ = missing(avd_dir);
        let watch = Watch::of(avd_dir);
        let seen_gone = Arc::new(AtomicBool::new(false));
        if let Some(watch) = watch.clone() {
            let seen = seen_gone.clone();
            let look = move || {
                while !watch.gone() {
                    std::thread::sleep(LOOK);
                }
                seen.store(true, Ordering::SeqCst);
                stop();
            };
            // Without the thread, the guest's own errors stop it, and `lost` still says why.
            let _ = std::thread::Builder::new().name("drive-watch".into()).spawn(look);
        }
        Drive { watch, seen_gone }
    }

    /// Why the machine stopped, when its drive is gone.
    pub fn lost(&self) -> Option<String> {
        let watch = self.watch.as_ref()?;
        (self.seen_gone.load(Ordering::SeqCst) || watch.gone()).then(|| {
            format!(
                "volume_missing: the drive at {} is gone, so the device stopped. Connect or mount it and boot the device again",
                watch.point.display()
            )
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_device_on_the_systems_volume_is_not_watched() {
        let home = std::env::var_os("HOME").expect("HOME");
        let drive = Drive::start(Path::new(&home), || panic!("stopped"));
        assert!(drive.watch.is_none() && drive.lost().is_none());
    }

    /// `scripts/check-volumes.sh` names a mounted volume and the command that takes it away.
    #[test]
    #[ignore = "needs a volume it may unmount"]
    fn a_drive_that_goes_away_stops_the_device() {
        let dir = std::env::var("SIMEE_TEST_LOSE_DRIVE").expect("SIMEE_TEST_LOSE_DRIVE");
        let away = std::env::var("SIMEE_TEST_LOSE_WITH").expect("SIMEE_TEST_LOSE_WITH");
        let avd = Path::new(&dir).join("avd");
        std::fs::create_dir_all(&avd).expect("avd");
        let (said, stopped) = std::sync::mpsc::channel();
        let drive = Drive::start(&avd, move || said.send(()).expect("test"));
        assert!(stopped.recv_timeout(LOOK * 2).is_err() && drive.lost().is_none(), "it is there");
        let done = std::process::Command::new("sh").args(["-c", &away]).status().expect("sh");
        assert!(done.success());
        stopped.recv_timeout(LOOK * 5).expect("the drive is gone");
        assert!(drive.lost().expect("lost").contains(&dir));
        assert!(!avd.exists(), "nothing was written at the mount point");
    }
}
