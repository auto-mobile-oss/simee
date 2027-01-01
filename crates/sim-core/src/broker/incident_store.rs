//! The incidents on disk (#2469): [`Store`] as one JSON file in a directory of its own
//! (`<state dir>/incidents`), with a copy of each lost device's last frame beside it. A lock file
//! serializes the processes that write it (`simee serve`, the CLI, the desktop), and a write
//! replaces the file, so a reader never sees half of one. The output tail and the frame show what
//! was on a device, so the directory and its files are the user's alone.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use super::incident::{DeviceIncident, Open, SessionSnapshot, Store};
use crate::perf::{private_dir, private_file, replace_file};

/// The directory in simee's state directory.
pub const DIR: &str = "incidents";
const FILE: &str = "incidents.json";
const LOCK: &str = "lock";

/// The incidents kept in one directory.
#[derive(Clone, Debug)]
pub struct IncidentDir(PathBuf);

impl IncidentDir {
    pub fn new(dir: impl Into<PathBuf>) -> IncidentDir {
        IncidentDir(dir.into())
    }

    /// Opens an incident. A copy of `frame` (a PNG) is kept while the incident is.
    pub fn open(&self, input: Open, frame: Option<&Path>, now_ms: u64) -> io::Result<DeviceIncident> {
        let _lock = self.lock()?;
        let mut store = self.load()?;
        let copy = self.0.join(format!("{}.png", store.next_id()));
        // An incident without its frame still says more than none.
        let last_frame = frame.filter(|f| copy_private(f, &copy).is_ok()).map(|_| copy.to_string_lossy().into_owned());
        let incident = store.open(Open { last_frame, ..input }, now_ms);
        self.save(&store)?;
        Ok(incident)
    }

    /// Names the session that held `device` on the incident of its loss, or `None` when no
    /// incident of the device since `since_ms` is without one.
    pub fn attach_session(&self, device: &str, session: SessionSnapshot, since_ms: u64, now_ms: u64) -> io::Result<Option<DeviceIncident>> {
        let _lock = self.lock()?;
        let mut store = self.load()?;
        let Some(incident) = store.attach_session(device, session, since_ms, now_ms) else { return Ok(None) };
        self.save(&store)?;
        Ok(Some(incident))
    }

    /// Newest first: `device`'s, or every device's; `limit` 0 is nothing. Reading makes no
    /// directory.
    pub fn list(&self, device: Option<&str>, limit: Option<usize>) -> io::Result<Vec<DeviceIncident>> {
        let all = self.load()?.list(None);
        Ok(all.into_iter().filter(|i| device.is_none_or(|d| d == i.device)).take(limit.unwrap_or(usize::MAX)).collect())
    }

    fn lock(&self) -> io::Result<File> {
        private_dir(&self.0)?;
        let f = private_file().read(true).write(true).create(true).truncate(false).open(self.0.join(LOCK))?;
        f.lock()?;
        Ok(f)
    }

    fn load(&self) -> io::Result<Store> {
        let path = self.0.join(FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::other(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Store::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes the store, then removes the frames of incidents it no longer holds.
    fn save(&self, store: &Store) -> io::Result<()> {
        replace_file(&self.0.join(FILE), &serde_json::to_vec(store).map_err(io::Error::other)?)?;
        for entry in fs::read_dir(&self.0)?.flatten() {
            let path = entry.path();
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if path.extension().is_some_and(|e| e == "png") && store.get(id).is_none() {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

fn copy_private(from: &Path, to: &Path) -> io::Result<()> {
    let bytes = fs::read(from)?;
    io::Write::write_all(&mut private_file().write(true).create(true).truncate(true).open(to)?, &bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::incident::{DEFAULT_MAX_RETAINED, Detection, RecoveryPolicy, SessionState};
    use super::*;
    use crate::scratch::Scratch;

    fn open(device: &str) -> Open {
        Open {
            device: device.into(),
            avd_name: None,
            detection: Detection::DiscoveryMiss,
            process_exit: None,
            output_tail: Some("last line".into()),
            output_unavailable: None,
            last_adb_state: None,
            last_frame: None,
            session: None,
            policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
            runtime: None,
        }
    }

    fn session(name: &str) -> SessionSnapshot {
        SessionSnapshot {
            session: name.into(),
            state: SessionState::Released,
            last_heartbeat_ms: 5,
            has_received_heartbeat: true,
            heartbeat_timeout_ms: 4_000,
        }
    }

    #[test]
    fn incidents_outlive_the_process_and_list_newest_first() {
        let root = Scratch::new("incidents");
        let dir = root.join("incidents");
        assert!(IncidentDir::new(&dir).list(None, None).unwrap().is_empty());
        assert!(!dir.exists(), "reading makes nothing");
        let a = IncidentDir::new(&dir).open(open("phone"), None, 1).unwrap();
        let b = IncidentDir::new(&dir).open(open("tablet"), None, 2).unwrap();
        assert_ne!(a.id, b.id, "ids go on after the file is read back");
        let store = IncidentDir::new(&dir);
        let ids = |device, limit| store.list(device, limit).unwrap().into_iter().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(None, None), [b.id.clone(), a.id.clone()]);
        assert_eq!(ids(None, Some(1)), [b.id]);
        assert_eq!(ids(Some("phone"), Some(1)), [a.id], "the limit counts the device's own");
        assert!(ids(None, Some(0)).is_empty());
    }

    #[test]
    fn a_frame_is_copied_and_goes_with_its_incident() {
        let root = Scratch::new("incidents");
        let (dir, frame) = (root.join("incidents"), root.join("thumbnail.png"));
        fs::write(&frame, b"png").unwrap();
        let store = IncidentDir::new(&dir);
        let first = store.open(open("phone"), Some(&frame), 1).unwrap();
        let kept = PathBuf::from(first.last_frame.unwrap());
        fs::remove_file(&frame).unwrap();
        assert_eq!(fs::read(&kept).unwrap(), b"png", "a copy, not the device's own file");
        let none = store.open(open("phone"), Some(&frame), 2).unwrap();
        assert_eq!(none.last_frame, None, "a frame that can't be read is absent");
        for n in 0..DEFAULT_MAX_RETAINED as u64 {
            store.open(open("phone"), None, n + 3).unwrap();
        }
        assert!(!kept.exists());
        assert_eq!(store.list(None, None).unwrap().len(), DEFAULT_MAX_RETAINED);
    }

    #[test]
    fn a_session_is_named_on_its_devices_newest_incident_once() {
        let root = Scratch::new("incidents");
        let store = IncidentDir::new(root.join("incidents"));
        store.open(open("phone"), None, 10).unwrap();
        assert_eq!(store.attach_session("phone", session("s1"), 11, 20).unwrap(), None, "a loss from before the session");
        assert_eq!(store.attach_session("tablet", session("s1"), 0, 20).unwrap(), None);
        let got = store.attach_session("phone", session("s1"), 5, 20).unwrap().unwrap();
        assert_eq!((got.session.unwrap().session, got.updated_at_ms), ("s1".into(), 20));
        assert_eq!(store.attach_session("phone", session("s2"), 5, 21).unwrap(), None, "it has a session already");
    }

    #[test]
    #[cfg(unix)]
    fn the_directory_and_its_files_are_the_users_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = Scratch::new("incidents");
        let (dir, frame) = (root.join("incidents"), root.join("t.png"));
        fs::write(&frame, b"png").unwrap();
        let i = IncidentDir::new(&dir).open(open("phone"), Some(&frame), 1).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!((mode(&dir.join(FILE)), mode(Path::new(&i.last_frame.unwrap()))), (0o600, 0o600));
    }
}
