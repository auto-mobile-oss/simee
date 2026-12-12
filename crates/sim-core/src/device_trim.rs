//! A shut-down simulator's regenerable data (#2751): what `reclaim {trim: true}` removes from a
//! device instead of deleting it. Pure: which pieces exist, which a device may lose (by the launchd
//! profile it runs) and whether its `device.plist` says it is shut down. `sim-api` reads the host
//! into these, measures the pieces and removes what a reviewed plan named.
//!
//! Each piece is under the device's `data` directory and comes back by itself, or not at all where
//! nothing needs it (measured on iOS 27.2, the issue's experiment):
//!
//! - `diagnostics` (`var/db/diagnostics`): the unified log's store. logd starts a new one; the
//!   device's log history before the trim is gone.
//! - `caches` (`Library/Caches`): written again on demand.
//! - `poster_store` (`Library/Application Support/PRBPosterExtensionDataStore`): the wallpapers
//!   PosterBoard rendered. Rendered again unless `slim` turns PosterBoard off: only then (on a
//!   slim clone of a long-used device it stayed empty for 10 minutes after the boot).
//!
//! Left alone: `var/db/uuidtext` (the log's string tables, shared by every log), and the UAF model
//! assets (`private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_UAF_*`, 1-2 GB a device). Those
//! come back even on a slim device once it has subscribed to them: `assetsubscriptiond`, which
//! `slim` keeps, downloaded 2.1 GB of them again within 10 minutes of the boot (iOS 27.2, a slim
//! clone of a long-used device whose subscriptions were in its `UAFAssetSubscriptions.db`).

/// How a piece's entries are found in its directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entries {
    /// Every entry of the directory; the directory itself stays.
    All,
    /// The entries whose name starts with this.
    Prefixed(&'static str),
}

/// One kind of regenerable data on a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// Its name in a plan (`diagnostics`, `caches`, `poster_store`).
    pub name: &'static str,
    /// Its directory, relative to the device's `data` directory.
    pub dir: &'static str,
    pub entries: Entries,
    /// Removed only from a device that runs the `slim` profile: on any other it comes back.
    pub slim_only: bool,
    /// What happens after it is removed.
    pub comes_back: &'static str,
}

/// Every piece, in the order a plan lists them.
pub const PIECES: [Piece; 3] = [
    Piece {
        name: "diagnostics",
        dir: "var/db/diagnostics",
        entries: Entries::All,
        slim_only: false,
        comes_back: "the unified log starts a new store; the log history before the trim is gone",
    },
    Piece { name: "caches", dir: "Library/Caches", entries: Entries::All, slim_only: false, comes_back: "written again on demand" },
    Piece {
        name: "poster_store",
        dir: "Library/Application Support/PRBPosterExtensionDataStore",
        entries: Entries::All,
        slim_only: true,
        comes_back: "not on a slim device, whose PosterBoard is off",
    },
];

/// The profile whose devices lose every piece.
pub const SLIM: &str = "slim";

/// The pieces a device may lose: all of them when it runs `slim`, else those that come back.
pub fn pieces(slim: bool) -> impl Iterator<Item = &'static Piece> {
    PIECES.iter().filter(move |p| slim || !p.slim_only)
}

/// Whether simee's launchd ledger of a device (its text, `None` when there is none) has `slim`
/// applied: `create`, `boot` or `profile` with it, not undone since.
pub fn runs_slim(ledger: Option<&str>) -> bool {
    ledger.is_some_and(|text| crate::launchd::Ledger::parse(text).applied.iter().any(|a| a == SLIM))
}

/// Whether an entry named `name` of `piece`'s directory is one of its entries.
pub fn is_entry(piece: &Piece, name: &str) -> bool {
    match piece.entries {
        Entries::All => !name.is_empty() && name != "." && name != "..",
        Entries::Prefixed(p) => name.len() > p.len() && name.starts_with(p),
    }
}

/// Whether a device whose `device.plist` says `state` (CoreSimulator's raw number) is shut down:
/// only Shutdown; creating, booting, booted, shutting down or unreadable (`None`) is not.
pub fn is_shut_down(state: Option<u64>) -> bool {
    state.is_some_and(|n| crate::device::DeviceState::from_raw(n) == crate::device::DeviceState::Shutdown)
}

/// The names of the pieces `planned` that `now` still allows, in `planned`'s order: a run removes
/// only what its plan named and the device still may lose (a profile undone since the plan takes
/// the slim-only pieces out; one applied since adds nothing the plan didn't show).
pub fn still_allowed(planned: &[String], slim_now: bool) -> Vec<&str> {
    planned.iter().map(String::as_str).filter(|n| pieces(slim_now).any(|p| p.name == *n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(slim: bool) -> Vec<&'static str> {
        pieces(slim).map(|p| p.name).collect()
    }

    #[test]
    fn a_slim_device_loses_every_piece_and_any_other_only_what_comes_back() {
        assert_eq!(names(true), ["diagnostics", "caches", "poster_store"]);
        assert_eq!(names(false), ["diagnostics", "caches"]);
    }

    #[test]
    fn slim_is_read_from_the_ledger_and_an_undone_profile_is_not_slim() {
        assert!(runs_slim(Some("# simee's launchd profiles\napplied slim\nprior com.apple.PosterBoard -\n")));
        assert!(runs_slim(Some("applied automobile\napplied slim\n")));
        assert!(!runs_slim(Some("applied automobile\nprior com.apple.PosterBoard -\n")), "automobile's regrowth wasn't measured");
        assert!(!runs_slim(Some("")), "every profile undone");
        assert!(!runs_slim(None), "no ledger: never profiled by simee");
        assert!(!runs_slim(Some("applied slimmer\n")));
    }

    #[test]
    fn entries_are_named_entries_of_the_directory_and_a_prefix_narrows_them() {
        let prefixed = Piece { entries: Entries::Prefixed("com_apple_"), ..PIECES[0] };
        assert!(is_entry(&prefixed, "com_apple_x"));
        assert!(!is_entry(&prefixed, "com_apple_"), "the prefix alone");
        assert!(!is_entry(&prefixed, "other"));
        let caches = &PIECES[1];
        assert!(is_entry(caches, "com.apple.Safari"));
        assert!(!is_entry(caches, ".."));
        assert!(!is_entry(caches, ""));
    }

    #[test]
    fn only_a_device_that_says_shut_down_is_shut_down() {
        assert!(is_shut_down(Some(1)));
        for state in [Some(0), Some(2), Some(3), Some(4), Some(99), None] {
            assert!(!is_shut_down(state), "{state:?}");
        }
    }

    #[test]
    fn a_run_removes_only_what_the_plan_named_and_the_device_still_allows() {
        let planned: Vec<String> = ["diagnostics", "poster_store"].map(String::from).to_vec();
        assert_eq!(still_allowed(&planned, true), ["diagnostics", "poster_store"]);
        assert_eq!(still_allowed(&planned, false), ["diagnostics"], "slim undone since the plan");
        let only_logs = vec!["diagnostics".to_owned()];
        assert_eq!(still_allowed(&only_logs, true), ["diagnostics"], "slim applied since adds nothing unplanned");
        assert_eq!(still_allowed(&["something_else".to_owned()], true), Vec::<&str>::new());
    }

    #[test]
    fn every_piece_is_a_relative_path_inside_the_data_directory() {
        for p in PIECES {
            assert!(!p.dir.starts_with('/') && !p.dir.split('/').any(|c| c == ".." || c.is_empty()), "{}", p.dir);
        }
    }
}
