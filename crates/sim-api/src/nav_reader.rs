//! The iOS navigation reader (#4038, #4086): `launch {nav_reader: true}` inserts
//! `native/navreader.m` into a simulator app, built on first use for the device's simulator SDK
//! (cached by source hash, as the SwiftUI tracer is). The library appends a JSON line to
//! `$TMPDIR/simee-nav/<pid>.jsonl` each time the front window's controller tree changes, and
//! `sim_core::ios_screen::Reader` turns those lines into screens with a key that is the same in
//! every language (docs/research/ios-screen-identity.md).
//!
//! The methods that read it (`app_nav`, a cursor form, `nav_graph` from it) are #4036's design and
//! #4038's; until then `launch` names the file in its result (`nav_report`).

use std::path::{Path, PathBuf};

use sim_core::ios_screen::{DIR, Reader, Reading};

/// The library's source.
pub(crate) const SOURCE: &str = include_str!("../native/navreader.m");
/// Its name in the build cache and in a process's `DYLD_INSERT_LIBRARIES`.
pub(crate) const BUILD_NAME: &str = "navreader";
/// What its build needs: Objective-C with ARC, and UIKit.
pub(crate) const BUILD_FLAGS: &[&str] = &["-fobjc-arc", "-framework", "UIKit"];

/// The report of the app `pid` whose `TMPDIR` is `tmpdir`.
pub(crate) fn report_path(tmpdir: &str, pid: i32) -> PathBuf {
    Path::new(tmpdir).join(DIR).join(format!("{pid}.jsonl"))
}

/// Every screen a report has recorded, in order; a report not written yet is none. #4038's
/// methods read it; the tests do now.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn read(path: &Path) -> Result<Vec<Reading>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Reader::new().read_all(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_library_writes_the_version_and_directory_the_reader_reads() {
        let version = format!("#define PROTOCOL {}\n", sim_core::ios_screen::VERSION);
        assert!(SOURCE.contains(&version), "navreader.m's PROTOCOL is sim_core::ios_screen::VERSION");
        assert!(SOURCE.contains(&format!("\"%s%s{DIR}\"")), "navreader.m writes under {DIR}");
        // No hook in Swift's error path: the spike's crashed an app (#4086).
        assert!(!SOURCE.contains("swift_willThrow"));
        assert_eq!(report_path("/data/tmp/", 42), PathBuf::from("/data/tmp/simee-nav/42.jsonl"));
    }

    #[test]
    fn a_report_reads_back_and_a_missing_one_is_empty() {
        let dir = sim_core::scratch::Scratch::new("simee-nav-reader-test");
        let path = dir.path().join("1.jsonl");
        assert!(read(&path).unwrap().is_empty());
        std::fs::write(
            &path,
            "{\"kind\":\"hello\",\"v\":1,\"executable\":\"App\",\"modules\":[\"App\"]}\n\
             {\"kind\":\"state\",\"seq\":1,\"t\":2.5,\"read_us\":40,\"root\":{\"role\":\"root\",\"class\":\"App.HomeViewController\",\"title\":\"Home\"}}\n",
        )
        .unwrap();
        let screens = read(&path).unwrap();
        assert_eq!(screens.len(), 1);
        assert_eq!((screens[0].screen.key.as_str(), screens[0].screen.name.as_deref()), ("App.HomeViewController", Some("Home")));
    }

    /// A live report, read the way #4038's methods will: `SIMEE_NAV_REPORT=<nav_report> cargo test
    /// -p simee-api nav_reader -- --ignored --nocapture` prints each screen's key, source and name.
    #[test]
    #[ignore = "reads a report from a running simulator app"]
    fn print_a_live_report() {
        let path = std::env::var("SIMEE_NAV_REPORT").expect("SIMEE_NAV_REPORT names a report");
        for r in read(Path::new(&path)).unwrap() {
            let s = &r.screen;
            let over = r
                .presented
                .as_ref()
                .map(|p| format!(" over {} ({})", p.over.key, p.style.as_deref().unwrap_or("modal")))
                .unwrap_or_default();
            println!(
                "{:>3} {:<60} {:<12} stable={} {:?}{over} read_us={:?}",
                r.seq,
                s.key,
                format!("{:?}", s.source),
                s.stable,
                s.name,
                r.read_us
            );
        }
    }
}
