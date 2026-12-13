//! `sdk_add`'s pure side (#3892, slice 1): what adding the in-app SDK to an Android or iOS project
//! would change, worked out from the project's files and planned as text edits with a unified-diff
//! preview. No file is read or written here: [`plan`] takes the project's files as inputs
//! ([`Files`], relative paths with `/`) and answers with one [`Answer`]:
//!
//! - [`Answer::Plan`]: the edits (a `debugImplementation` dependency and a debug-source-set
//!   initializer on Android; a Swift package dependency and an `#if DEBUG` initialize call on
//!   iOS), plus the lines to add by hand where a piece can't be planned safely.
//! - [`Answer::AlreadyAdded`]: every piece is already there. A plan applied to the project it was
//!   made for always answers this, so a second run changes nothing.
//! - [`Answer::Choose`]: several application modules or targets; the caller names one.
//! - [`Answer::Manual`]: the shape isn't recognized; the exact lines and where they go, never a
//!   guess. An `.xcodeproj` always answers this: `project.pbxproj` is never edited.
//! - [`Answer::NoProject`]: no Gradle or Xcode project at the root.
//!
//! Detection reads Kotlin and Groovy DSL build files, a `libs.versions.toml` catalog,
//! `mavenCentral()` and `minSdk` on Android, and `Package.swift`, XcodeGen's `project.yml` and
//! `.xcodeproj` on iOS.

mod android;
mod diff;
mod ios;
mod scan;
mod swift;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

pub use scan::TextEdit;

/// Where the SDK is published and how it starts: the one place these are named.
///
/// The names are the owner's phase 1 decision (#3893, 2026-12-13): `dev.simee:simee-sdk`, the
/// package `dev.simee.sdk` with entry point `Simee`, the Swift package `simee-sdk` with module
/// `SimeeSDK`. The versions, `minSdk` and the Swift package's URL stay placeholders until #3203 (the
/// Android SDK) and #3304 (the iOS SDK) publish. The SDK on Maven Central today talks to CtrlProxy,
/// not to simee's channel, so nothing here may name it.
pub mod coords {
    /// The Maven group (owner decision, #3893).
    pub const ANDROID_GROUP: &str = "dev.simee";
    /// The Maven artifact (owner decision, #3893).
    pub const ANDROID_ARTIFACT: &str = "simee-sdk";
    /// The version matching this simee (placeholder until #3203).
    pub const ANDROID_VERSION: &str = "0.1.0";
    /// The lowest `minSdk` the SDK supports (placeholder until #3203).
    pub const ANDROID_MIN_SDK: u32 = 24;
    /// The class the debug initializer imports (owner decision, #3893).
    pub const ANDROID_INIT_IMPORT: &str = "dev.simee.sdk.Simee";
    /// The statement that starts the SDK in a `ContentProvider.onCreate` (owner decision, #3893).
    pub const ANDROID_INIT_STATEMENT: &str = "Simee.initialize(context!!)";
    /// The catalog entry's name, `libs.simee.sdk` in a build file.
    pub const ANDROID_CATALOG_ALIAS: &str = "simee-sdk";

    /// The Swift package's URL (placeholder until #3304).
    pub const IOS_PACKAGE_URL: &str = "https://github.com/auto-mobile-oss/simee-sdk";
    /// The package's name as `.product(package:)` and XcodeGen's `packages:` key spell it
    /// (owner decision, #3893).
    pub const IOS_PACKAGE_NAME: &str = "simee-sdk";
    /// The version matching this simee (placeholder until #3304).
    pub const IOS_PACKAGE_VERSION: &str = "0.1.0";
    /// The package's library product (owner decision, #3893).
    pub const IOS_PRODUCT: &str = "SimeeSDK";
    /// The module the initialize call imports (owner decision, #3893).
    pub const IOS_IMPORT: &str = "SimeeSDK";
    /// The statement that starts the SDK (owner decision, #3893).
    pub const IOS_INIT_STATEMENT: &str = "Simee.initialize()";
}

/// A project's files: relative path (with `/`) to contents. Text only; binary files are left out.
pub type Files = BTreeMap<String, String>;

/// Which platform a project is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Android,
    Ios,
}

/// What the caller asks for.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Plan for this platform; `None` detects it (both present is a [`Answer::Choose`]).
    pub platform: Option<Platform>,
    /// The Gradle module (`app`, `:app`, `apps/shop`) or the Xcode target to add to.
    pub module: Option<String>,
}

/// One file's planned change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Relative path with `/`.
    pub path: String,
    /// The file's current contents; `None` when the plan creates it.
    pub before: Option<String>,
    /// Insertions into `before` (into the empty text for a new file).
    pub edits: Vec<TextEdit>,
}

impl FileChange {
    /// The file after the change.
    pub fn after(&self) -> String {
        scan::apply_edits(self.before.as_deref().unwrap_or(""), &self.edits)
    }

    /// The change as a unified diff.
    pub fn diff(&self) -> String {
        diff::unified(&self.path, self.before.as_deref(), &self.after())
    }
}

/// Lines to add by hand, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The file or place (`app/build.gradle.kts`, `Xcode`).
    pub file: String,
    /// Where in it the lines go.
    pub place: String,
    /// The exact lines.
    pub lines: Vec<String>,
}

/// Why a project's shape isn't planned, with what to do by hand instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manual {
    pub reason: String,
    pub steps: Vec<Step>,
}

/// A planned addition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub platform: Platform,
    /// The Gradle module path or the Xcode target the plan edits.
    pub module: String,
    pub changes: Vec<FileChange>,
    /// Pieces to do by hand beside the edits (a missing `mavenCentral()`, an entry point not found).
    pub manual: Vec<Step>,
    /// Things worth knowing (a `minSdk` below the SDK's).
    pub warnings: Vec<String>,
}

impl Plan {
    /// Every change's unified diff, in file order.
    pub fn diff(&self) -> String {
        self.changes.iter().map(FileChange::diff).collect()
    }

    /// Writes the plan into `files` (what `--apply` writes to disk).
    pub fn apply_to(&self, files: &mut Files) {
        for c in &self.changes {
            files.insert(c.path.clone(), c.after());
        }
    }
}

/// The answer to [`plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Plan(Plan),
    /// Nothing to change; the text says what was found.
    AlreadyAdded(String),
    /// The caller must pick one of `options` (`module`); `reason` says why.
    Choose {
        reason: String,
        options: Vec<String>,
    },
    Manual(Manual),
    /// No Gradle or Xcode project at the root; the text says what was looked for.
    NoProject(String),
}

/// Plans adding the SDK to the project in `files`.
pub fn plan(files: &Files, opts: &Options) -> Answer {
    let android = android::detected(files);
    let ios = ios::detected(files);
    let platform = match (opts.platform, android, ios) {
        (Some(p), ..) => p,
        (None, true, false) => Platform::Android,
        (None, false, true) => Platform::Ios,
        (None, true, true) => {
            return Answer::Choose {
                reason: "the project has both a Gradle build and an Xcode project; pass the platform".into(),
                options: vec!["android".into(), "ios".into()],
            };
        }
        (None, false, false) => {
            return Answer::NoProject(
                "no settings.gradle(.kts), build.gradle(.kts), Package.swift, project.yml or .xcodeproj at the project root".into(),
            );
        }
    };
    match platform {
        Platform::Android if android => android::plan(files, opts),
        Platform::Ios if ios => ios::plan(files, opts),
        Platform::Android => Answer::NoProject("no settings.gradle(.kts) or build.gradle(.kts) at the project root".into()),
        Platform::Ios => Answer::NoProject("no Package.swift, project.yml or .xcodeproj at the project root".into()),
    }
}
