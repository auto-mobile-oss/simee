//! Which installed packages have a newer revision in the repository (`tooling_check`, #860).
//!
//! The rules: a package is compared with the newest revision in the channels it follows, which is
//! the channel simee installed it from ([`crate::local::MARKER`]) and every more conservative one,
//! else the caller's setting; a revision older than the installed one is never an update (a preview
//! image newer than stable is [`Status::Ahead`], not something to downgrade to); a package the
//! manifests don't list, or an installed revision nobody can read, is [`Status::Unknown`], never
//! "up to date". [`Sdk::repository_manifests`] reads the manifests (cached, or fetched when
//! older than a day); nothing here downloads an archive.

use std::time::Duration;

use crate::{Download, Error, Host, License, Manifest, Result, Revision, Sdk, channels_up_to, manifest, parse_site_list, repository_base};

/// Where the channel a package is compared against came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelFrom {
    /// Recorded when simee installed it.
    Marker,
    /// The caller's setting: installed by sdkmanager or Android Studio, or before the marker.
    Setting,
}

impl ChannelFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelFrom::Marker => "install",
            ChannelFrom::Setting => "setting",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    UpToDate,
    /// A strictly newer revision exists in the channels followed.
    Update,
    /// The installed revision is newer than anything in the channels followed.
    Ahead,
    /// Can't tell: see [`Check::reason`].
    Unknown,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::UpToDate => "up_to_date",
            Status::Update => "update",
            Status::Ahead => "ahead",
            Status::Unknown => "unknown",
        }
    }
}

/// One package's comparison.
#[derive(Clone, Debug)]
pub struct Check {
    pub status: Status,
    pub installed: Option<Revision>,
    /// The highest channel followed: it and the ones before it were searched.
    pub channel: String,
    pub channel_from: ChannelFrom,
    /// The newest revision in those channels for the host; `None` when unknown.
    pub newest: Option<Download>,
    /// What the package is licensed under, with its text, when the manifest says.
    pub license: Option<License>,
    pub reason: Option<String>,
}

/// Compares `installed` revision of package `path` with `manifests`. `marker` is the channel the
/// package was installed from, `setting` the one to follow without it (both a name in
/// [`crate::CHANNELS`]; an unknown `marker` counts as none).
pub fn compare(path: &str, installed: Option<Revision>, marker: Option<&str>, setting: &str, manifests: &[Manifest], host: Host) -> Check {
    let (channel, channel_from) = match marker.filter(|m| channels_up_to(m).is_some()) {
        Some(m) => (m, ChannelFrom::Marker),
        None => (setting, ChannelFrom::Setting),
    };
    let followed = channels_up_to(channel).unwrap_or(&manifest::CHANNELS[..1]);
    let mut check =
        Check { status: Status::Unknown, installed, channel: channel.to_owned(), channel_from, newest: None, license: None, reason: None };
    let listed: Vec<&Manifest> = manifests.iter().filter(|m| m.packages.iter().any(|p| p.path == path)).collect();
    if listed.is_empty() {
        check.reason = Some("no repository manifest lists it (obsolete, or the manifest that carries it isn't cached)".into());
        return check;
    }
    check.license = listed.iter().find_map(|m| m.license_of(path)).cloned();
    let Some(newest) = listed.iter().filter_map(|m| m.resolve_in(path, host, followed).ok()).max_by_key(|d| d.revision) else {
        check.reason =
            Some(format!("no {host} archive in the {} channel{}", followed.join(", "), if followed.len() > 1 { "s" } else { "" }));
        return check;
    };
    let Some(have) = installed else {
        check.newest = Some(newest);
        check.reason = Some("its installed revision can't be read".into());
        return check;
    };
    check.status = match newest.revision.cmp(&have) {
        std::cmp::Ordering::Greater => Status::Update,
        std::cmp::Ordering::Equal => Status::UpToDate,
        std::cmp::Ordering::Less => {
            check.reason = Some(format!("installed {have} is newer than {} in {channel}: never downgraded", newest.revision));
            Status::Ahead
        }
    };
    check.newest = Some(newest);
    check
}

/// A manifest read for a check, and how old its cached copy is.
#[derive(Clone, Debug)]
pub struct Source {
    pub url: String,
    /// `None`: not cached (a fetch just failed, or an offline check).
    pub age: Option<Duration>,
}

/// Every manifest that could be read, where from, and what couldn't be.
#[derive(Clone, Debug, Default)]
pub struct Gathered {
    pub manifests: Vec<Manifest>,
    pub sources: Vec<Source>,
    pub errors: Vec<String>,
}

impl Gathered {
    /// The oldest cached copy read; `None` when none was.
    pub fn oldest(&self) -> Option<Duration> {
        self.sources.iter().filter_map(|s| s.age).max()
    }
}

impl Sdk {
    /// The main repository manifest and every system-image manifest the site list names, as the
    /// settings of `self` ([`Sdk::offline`], [`Sdk::refresh`], [`Sdk::manifest_max_age`]) read them.
    /// One that can't be read is in `errors`, never fatal: its packages read as unknown.
    pub fn repository_manifests(&self) -> Gathered {
        let mut g = Gathered::default();
        let read = |g: &mut Gathered, url: String| {
            match self.manifest(&url) {
                Ok(m) => g.manifests.push(m),
                Err(e) => g.errors.push(e.to_string()),
            }
            let age = self.cache_age(&url);
            g.sources.push(Source { url, age });
        };
        read(&mut g, crate::repository_url());
        let sites = crate::sites_url();
        match self.fetch_cached(&sites).and_then(|t| parse_site_list(&t, &repository_base())) {
            Ok(urls) => urls.into_iter().for_each(|u| read(&mut g, u)),
            Err(e) => g.errors.push(e.to_string()),
        }
        g.sources.push(Source { age: self.cache_age(&sites), url: sites });
        g
    }
}

/// Parses a channel name given by a caller.
pub fn parse_channel(name: &str) -> Result<&'static str> {
    manifest::CHANNELS
        .iter()
        .find(|c| **c == name)
        .copied()
        .ok_or_else(|| Error::InvalidArgument(format!("`channel` is one of {}, not '{name}'", manifest::CHANNELS.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: Host = Host::MACOS_ARM64;
    const BASE: &str = "https://dl.google.com/android/repository/";

    /// Recorded manifests: platform-tools stable 37 and dev 38, the emulator package, and the XR
    /// images with google-xr at stable 7 and dev 8.
    fn manifests() -> Vec<Manifest> {
        vec![
            Manifest::parse(include_str!("../testdata/repository2-3.xml"), BASE).expect("repository"),
            Manifest::parse(include_str!("../testdata/sys-img-google_xr.xml"), BASE).expect("xr"),
        ]
    }

    fn rev(s: &str) -> Option<Revision> {
        Some(s.parse().expect("revision"))
    }

    fn check(path: &str, installed: &str, marker: Option<&str>, setting: &str) -> Check {
        compare(path, rev(installed), marker, setting, &manifests(), HOST)
    }

    const XR: &str = "system-images;android-34;google-xr;arm64-v8a";

    #[test]
    fn an_older_install_has_an_update_in_its_channel() {
        let c = check("platform-tools", "36", None, "stable");
        assert_eq!(c.status, Status::Update);
        assert_eq!(c.newest.as_ref().map(|d| d.revision.to_string()), Some("37.0.3".into()), "stable's, not the dev 38");
        assert_eq!((c.channel.as_str(), c.channel_from), ("stable", ChannelFrom::Setting));
        assert_eq!(check("platform-tools", "37.0.3", None, "stable").status, Status::UpToDate);
    }

    #[test]
    fn a_package_follows_the_channel_it_was_installed_from() {
        // Installed from dev (marker): the dev revision is newest, and 8 is current.
        let c = check(XR, "8", Some("dev"), "stable");
        assert_eq!((c.status, c.channel.as_str(), c.channel_from), (Status::UpToDate, "dev", ChannelFrom::Marker));
        // A preview stays a preview: dev's 8 is an update to 7 for a package installed from dev,
        // though the setting says stable.
        assert_eq!(check(XR, "7", Some("dev"), "stable").status, Status::Update);
        // Installed from stable, it is not moved to dev even when the setting would allow it.
        let c = check(XR, "7", Some("stable"), "dev");
        assert_eq!((c.status, c.channel_from), (Status::UpToDate, ChannelFrom::Marker));
        // A marker naming no channel is no marker.
        assert_eq!(check(XR, "7", Some("nightly"), "stable").channel_from, ChannelFrom::Setting);
    }

    #[test]
    fn a_newer_install_is_never_downgraded() {
        // sdkmanager installed the dev r8; compared with stable's r7 it is ahead, not outdated.
        let c = check(XR, "8", None, "stable");
        assert_eq!(c.status, Status::Ahead);
        assert!(c.reason.expect("reason").contains("never downgraded"));
        assert_eq!(check(XR, "8", None, "dev").status, Status::UpToDate, "following dev, it is current");
    }

    #[test]
    fn what_cant_be_compared_is_unknown_never_up_to_date() {
        let c = check("system-images;android-99;default;arm64-v8a", "1", None, "stable");
        assert_eq!((c.status, c.newest.is_none()), (Status::Unknown, true));
        assert!(c.reason.expect("reason").contains("no repository manifest lists it"));
        // Listed, but not for this host or channel.
        let c = compare("x86-only", rev("1"), None, "stable", &manifests(), HOST);
        assert_eq!(c.status, Status::Unknown);
        assert!(c.reason.expect("reason").contains("no macosx/aarch64 archive"));
        // No manifests at all (offline, nothing cached).
        assert_eq!(compare("platform-tools", rev("36"), None, "stable", &[], HOST).status, Status::Unknown);
        // An installed revision nobody can read.
        let c = compare("platform-tools", None, None, "stable", &manifests(), HOST);
        assert_eq!(c.status, Status::Unknown);
        assert!(c.newest.is_some(), "the newest is still said");
    }

    #[test]
    fn channel_names_are_checked() {
        assert_eq!(parse_channel("beta").expect("beta"), "beta");
        // An unknown name is the caller's argument, not a bad manifest (#4205): it lists the channels.
        let e = parse_channel("banana").expect_err("unknown").to_string();
        assert_eq!(e, format!("invalid argument: `channel` is one of {}, not 'banana'", manifest::CHANNELS.join(", ")));
        assert!(!e.contains("manifest"));
        assert!(parse_channel("nightly").is_err());
        assert_eq!(channels_up_to("beta"), Some(&["stable", "beta"][..]));
        assert_eq!(channels_up_to("nightly"), None);
    }

    #[test]
    fn gathering_reads_the_cache_and_reports_what_is_missing() {
        let dir = std::env::temp_dir().join(format!("emu-sdk-gather-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut sdk = Sdk::new(&dir).expect("sdk");
        sdk.quiet = true;
        sdk.offline = true;
        // Nothing cached: every source fails and the check has nothing to compare with.
        let g = sdk.repository_manifests();
        assert!(g.manifests.is_empty() && !g.errors.is_empty() && g.oldest().is_none());
        // The main manifest cached, the site list not: its packages read, no image does.
        std::fs::create_dir_all(sdk.downloads()).expect("downloads");
        let name: String =
            crate::repository_url().chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
        std::fs::write(sdk.downloads().join(name), include_str!("../testdata/repository2-3.xml")).expect("cache");
        let g = sdk.repository_manifests();
        assert_eq!(g.manifests.len(), 1);
        assert_eq!(g.errors.len(), 1, "the site list isn't cached: {:?}", g.errors);
        assert!(g.oldest().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
