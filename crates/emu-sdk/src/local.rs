//! What an installed package says about itself: the files the SDK tools leave in its directory.
//!
//! A package archive carries `source.properties` (`Pkg.Revision=37.0.1`); sdkmanager and Android
//! Studio also write `package.xml` (`<localPackage path="..."><revision><major>37</major>...`).
//! `emu -provision` unpacks the archive and writes no `package.xml`, so a package with only
//! `source.properties` was most likely installed by simee (or by hand), one with `package.xml` by
//! the SDK's own tools.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Revision;

/// What simee records inside a package it staged ([`write_marker`]): the channel the revision came
/// from, so an update check follows the channel the package was installed from (a preview stays a
/// preview) and never offers a downgrade. sdkmanager replaces a package's directory whole, so its
/// marker goes with it.
pub const MARKER: &str = ".simee-install.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// `stable`, `beta`, `dev` or `canary`.
    pub channel: String,
    /// The revision installed, as the manifest wrote it.
    pub revision: String,
}

/// Records in `dir` that revision `revision` of a package came from `channel`.
pub fn write_marker(dir: &Path, channel: &str, revision: &str) -> crate::Result<()> {
    crate::stage::write_json(&dir.join(MARKER), &Marker { channel: channel.to_owned(), revision: revision.to_owned() })
}

/// Who installed a package, as far as its directory tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstalledBy {
    /// It has `package.xml`, which only sdkmanager and Android Studio write.
    Sdkmanager,
    /// It has `source.properties` and no `package.xml`: unpacked from the archive as
    /// `emu -provision` does.
    Simee,
}

impl InstalledBy {
    pub fn as_str(self) -> &'static str {
        match self {
            InstalledBy::Sdkmanager => "sdkmanager",
            InstalledBy::Simee => "simee",
        }
    }
}

/// An installed package's own record of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    /// Its revision: `source.properties`' `Pkg.Revision`, else `package.xml`'s `<revision>`;
    /// `None` when neither says (or says something that does not parse).
    pub revision: Option<Revision>,
    pub installed_by: InstalledBy,
    /// The channel simee installed it from, when its [`MARKER`] is there and names this revision
    /// (a marker that doesn't is left from another install and ignored).
    pub channel: Option<String>,
}

/// The package installed in `dir`, or `None` when `dir` holds neither `source.properties` nor
/// `package.xml` (not a package, as `Sdk::is_installed` sees it).
pub fn package(dir: &Path) -> Option<Local> {
    let props = std::fs::read_to_string(dir.join("source.properties")).ok();
    let xml = std::fs::read_to_string(dir.join("package.xml")).ok();
    if props.is_none() && xml.is_none() {
        return None;
    }
    let revision = props.as_deref().and_then(properties_revision).or_else(|| xml.as_deref().and_then(package_xml_revision));
    let installed_by = if xml.is_some() { InstalledBy::Sdkmanager } else { InstalledBy::Simee };
    let channel = std::fs::read_to_string(dir.join(MARKER))
        .ok()
        .and_then(|t| serde_json::from_str::<Marker>(&t).ok())
        .filter(|m| m.revision.parse::<Revision>().ok().is_some_and(|r| Some(r) == revision))
        .map(|m| m.channel);
    Some(Local { revision, installed_by, channel })
}

/// `Pkg.Revision` of a `source.properties`.
pub fn properties_revision(text: &str) -> Option<Revision> {
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "Pkg.Revision").and_then(|(_, v)| v.trim().parse().ok())
}

/// The `<revision>` of a `package.xml`'s `localPackage`: `major`, `minor`, `micro` and `preview`
/// elements, absent ones 0 (no preview).
pub fn package_xml_revision(xml: &str) -> Option<Revision> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let rev = doc.descendants().find(|n| n.has_tag_name("localPackage"))?.children().find(|n| n.has_tag_name("revision"))?;
    let part = |name: &str| rev.children().find(|n| n.has_tag_name(name)).and_then(|n| n.text()).map(|t| t.trim().parse::<u32>());
    let num = |name: &str| part(name).transpose().ok().map(|v| v.unwrap_or(0));
    Some(Revision {
        major: part("major")?.ok()?,
        minor: num("minor")?,
        micro: num("micro")?,
        preview: part("preview").and_then(Result::ok),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev(s: &str) -> Revision {
        s.parse().expect("revision")
    }

    #[test]
    fn source_properties_revision() {
        assert_eq!(properties_revision("Pkg.Desc=Android SDK Platform-Tools\nPkg.Revision=37.0.1\n"), Some(rev("37.0.1")));
        assert_eq!(properties_revision("Pkg.Revision = 8\n"), Some(rev("8")));
        assert_eq!(properties_revision("Pkg.Desc=x\n"), None);
        assert_eq!(properties_revision("Pkg.Revision=soon\n"), None);
    }

    #[test]
    fn package_xml_revision_reads_local_package() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<ns2:repository xmlns:ns2="http://schemas.android.com/repository/android/common/02">
  <localPackage path="emulator" obsolete="false">
    <revision><major>37</major><minor>2</minor><micro>13</micro></revision>
    <display-name>Android Emulator</display-name>
  </localPackage>
</ns2:repository>"#;
        assert_eq!(package_xml_revision(xml), Some(rev("37.2.13")));
        let only_major = r#"<r><localPackage path="system-images;android-36;google_apis;arm64-v8a"><revision><major>6</major></revision></localPackage></r>"#;
        assert_eq!(package_xml_revision(only_major), Some(rev("6")));
        let preview = r#"<r><localPackage path="x"><revision><major>38</major><minor>0</minor><micro>0</micro><preview>2</preview></revision></localPackage></r>"#;
        assert_eq!(package_xml_revision(preview), Some(rev("38.0.0-rc2")));
        assert_eq!(package_xml_revision("<r><localPackage path=\"x\"/></r>"), None);
        assert_eq!(package_xml_revision("not xml"), None);
    }

    #[test]
    fn package_says_who_installed_it() {
        let root = std::env::temp_dir().join(format!("emu-sdk-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (simee, studio, neither) = (root.join("a"), root.join("b"), root.join("c"));
        for d in [&simee, &studio, &neither] {
            std::fs::create_dir_all(d).expect("dir");
        }
        std::fs::write(simee.join("source.properties"), "Pkg.Revision=37.0.3\n").expect("write");
        std::fs::write(studio.join("source.properties"), "Pkg.Revision=37.0.1\n").expect("write");
        std::fs::write(studio.join("package.xml"), "<r><localPackage path=\"p\"><revision><major>99</major></revision></localPackage></r>")
            .expect("write");
        assert_eq!(package(&simee), Some(Local { revision: Some(rev("37.0.3")), installed_by: InstalledBy::Simee, channel: None }));
        assert_eq!(
            package(&studio),
            Some(Local { revision: Some(rev("37.0.1")), installed_by: InstalledBy::Sdkmanager, channel: None }),
            "source.properties wins for the revision"
        );
        assert_eq!(package(&neither), None);

        // The channel marker counts only while it names the installed revision.
        write_marker(&simee, "beta", "37.0.3").expect("marker");
        assert_eq!(package(&simee).and_then(|l| l.channel), Some("beta".into()));
        write_marker(&simee, "beta", "37.0.2").expect("marker");
        assert_eq!(package(&simee).and_then(|l| l.channel), None, "a marker for another revision is stale");
        let _ = std::fs::remove_dir_all(&root);
    }
}
