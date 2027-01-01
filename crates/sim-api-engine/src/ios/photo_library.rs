//! `add_media`'s read-back on iOS (#5590): the assets the device's Photos library gained, read from
//! its database on the host, and which of them is each file. The library keeps a file's name and
//! size as they were (measured for every format on iOS 27.2) and takes a file again as a new asset, so
//! an asset newer than the call with a file's name and size is that file. A path named twice in one
//! call is taken once, and both entries name that asset.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sim_guest::app_state::{Clock, Poll, wait};

use crate::android_media::{HostFile, describe};

/// How long the library may take to list what the service said it took: both paths return once the
/// import is over (measured), so this is for a loaded host.
const LISTED: Duration = Duration::from_secs(10);

/// The same after the service reported a failure: the files it took are listed by then.
const LISTED_AFTER_FAILURE: Duration = Duration::from_secs(2);

const POLL: Duration = Duration::from_millis(100);

/// How long a read waits for a writer in the device.
const BUSY: Duration = Duration::from_secs(2);

/// An asset of the library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Asset {
    uuid: String,
    /// The imported file's name and size.
    name: String,
    bytes: u64,
    /// The library read a picture from it: it has a width.
    pictured: bool,
}

/// A device's library, and the newest asset it had when a call began.
pub(super) struct Library {
    db: PathBuf,
    newest: Result<i64, String>,
}

impl Library {
    /// The library of the device whose data directory is `data`, as it is now.
    pub(super) fn at(data: &Path) -> Library {
        let db = data.join("Media/PhotoData/Photos.sqlite");
        let newest = open(&db).and_then(|c| {
            c.query_row("SELECT coalesce(max(Z_PK), 0) FROM ZASSET", [], |r| r.get(0)).map_err(|e| format!("{}: {e}", db.display()))
        });
        Library { db, newest }
    }

    /// The assets added since, oldest first.
    pub(super) fn gained(&self) -> Result<Vec<Asset>, String> {
        let newest = self.newest.clone()?;
        let why = |e: rusqlite::Error| format!("{}: {e}", self.db.display());
        let conn = open(&self.db)?;
        let mut stmt = conn
            .prepare(
                "SELECT a.ZUUID, x.ZORIGINALFILENAME, x.ZORIGINALFILESIZE, a.ZWIDTH FROM ZASSET a \
                 JOIN ZADDITIONALASSETATTRIBUTES x ON x.ZASSET = a.Z_PK WHERE a.Z_PK > ?1 AND a.ZUUID IS NOT NULL ORDER BY a.Z_PK",
            )
            .map_err(why)?;
        let rows = stmt
            .query_map([newest], |r| {
                Ok(Asset {
                    uuid: r.get(0)?,
                    name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    bytes: r.get::<_, Option<i64>>(2)?.and_then(|n| u64::try_from(n).ok()).unwrap_or(0),
                    pictured: r.get::<_, Option<i64>>(3)?.unwrap_or(0) > 0,
                })
            })
            .map_err(why)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(why)
    }
}

fn open(db: &Path) -> Result<Connection, String> {
    let why = |e: rusqlite::Error| format!("{}: {e}", db.display());
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(why)?;
    conn.busy_timeout(BUSY).map_err(why)?;
    Ok(conn)
}

/// The asset of each of `files` (name and size), each asset for one file: by both, else by the size
/// alone, for a name the library wrote in another Unicode form.
fn matched(files: &[(String, u64)], mut assets: Vec<Asset>) -> Vec<Option<Asset>> {
    let mut found = vec![None; files.len()];
    for by_name in [true, false] {
        for ((name, bytes), slot) in files.iter().zip(&mut found).filter(|(_, slot)| slot.is_none()) {
            let at = assets.iter().position(|a| a.bytes == *bytes && (!by_name || a.name == *name));
            *slot = at.map(|i| assets.remove(i));
        }
    }
    found
}

/// What `simctl addmedia` ended with: its first line that says why, as for some videos it is itself
/// ended by an exception and prints a stack.
pub(super) fn simctl_said(ok: bool, stderr: &str) -> Result<(), String> {
    if ok {
        return Ok(());
    }
    let why = stderr.lines().map(str::trim).find(|l| l.starts_with("***")).unwrap_or(stderr.trim());
    Err(format!("simctl addmedia: {why}"))
}

/// `add_media`'s answer after the service took `files`, or said why not (`sent`): each file with
/// `indexed`, whether the library lists it (null when `read`, the assets it gained, can't tell), and
/// its `asset_id`. A failure that left nothing in the library is an error.
pub(super) fn confirm(
    clock: &mut impl Clock,
    files: &[HostFile],
    sent: Result<(), String>,
    mut read: impl FnMut() -> Result<Vec<Asset>, String>,
) -> Result<Value, String> {
    let mut once: Vec<&Path> = Vec::new();
    // Where each file is in `once`.
    let place: Vec<usize> = files
        .iter()
        .map(|f| {
            once.iter().position(|p| *p == f.path).unwrap_or_else(|| {
                once.push(&f.path);
                once.len() - 1
            })
        })
        .collect();
    let names: Vec<(String, u64)> = once
        .iter()
        .map(|path| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (name, std::fs::metadata(path).map_or(0, |m| m.len()))
        })
        .collect();
    let limit = if sent.is_ok() { LISTED } else { LISTED_AFTER_FAILURE };
    // A read that fails is an answer too: the library can't tell, which more reads won't change.
    let mut look = || Ok(read().map(|assets| matched(&names, assets)));
    let over = |r: &Result<Vec<Option<Asset>>, String>| {
        r.as_ref().map_or(true, |found| found.iter().all(Option::is_some)) || crate::progress::call_canceled()
    };
    let (found, ..) = wait(clock, Poll { limit, interval: POLL }, |_| look(), over)?;
    if crate::progress::call_canceled() {
        return Err("canceled: the files were handed to the device, but its library wasn't read back".into());
    }
    let (found, unread) = match found {
        Ok(found) => (place.iter().map(|&i| found[i].clone()).collect(), None),
        Err(why) => (vec![None; files.len()], Some(why)),
    };
    if let Err(e) = &sent
        && found.iter().all(Option::is_none)
    {
        return Err(match &unread {
            None => format!("{e}. No file was added. {REFUSED}"),
            Some(why) => format!("{e}. Which files were added isn't known: {why}"),
        });
    }
    let mut added = Vec::new();
    for (f, asset) in files.iter().zip(&found) {
        let mut v = describe(f);
        v["indexed"] = if unread.is_some() { Value::Null } else { json!(asset.is_some()) };
        // `PHAsset.localIdentifier`.
        v["asset_id"] = json!(asset.as_ref().map(|a| format!("{}/L0/001", a.uuid)));
        match (asset, &unread, &sent) {
            (Some(a), ..) if !a.pictured => {
                v["warning"] = json!("the library took the file but read no picture from it, so it shows blank: it is probably damaged");
            }
            (Some(_), ..) => {}
            (None, Some(why), _) => v["reason"] = json!(format!("the device's Photos library can't be read: {why}")),
            (None, None, Err(e)) => v["reason"] = json!(format!("{e}. {REFUSED}")),
            (None, None, Ok(())) => {
                v["reason"] = json!(format!("the service took the file, but the library didn't list it within {} s", LISTED.as_secs()));
            }
        }
        added.push(v);
    }
    let missing = found.iter().filter(|a| a.is_none()).count();
    let note = match (missing, &unread) {
        (0, _) => "each file is in the device's Photos library; the photo picker lists it".to_owned(),
        (_, Some(_)) => "the service reported no failure, but the device's Photos library couldn't be read to confirm it".to_owned(),
        (n, None) => format!("{n} of {} files aren't in the device's Photos library: see each one's `reason`", files.len()),
    };
    Ok(json!({"added": added, "note": note}))
}

/// Why the library refuses a file whose name and first bytes were right.
const REFUSED: &str = "The device refuses a file that is damaged or in a codec it can't read (a VP9 video, for one)";

#[cfg(test)]
#[path = "photo_library_tests.rs"]
mod tests;
