//! App preferences on both platforms (docs/ios.md "App preferences", docs/android.md): the
//! methods and both backends are `simee-prefs-links`' (#3424); this module re-exports them and
//! adds what needs the iOS session.

pub use sim_prefs_links::prefs::*;

/// What `simee-api`'s [`crate::ios::Session`] adds to the preferences' session.
pub(crate) trait SessionExt {
    /// The backend for a device of `platform` in the iOS device set `ios`'s call uses (#409): a
    /// set of its own keeps its devices' preference files in its own directory, and connects to
    /// the simulator service on that set.
    fn backend_on(&mut self, platform: sim_core::platform::Platform, ios: &crate::ios::Session) -> Result<&mut dyn Backend, String>;
}

impl SessionExt for Session {
    fn backend_on(&mut self, platform: sim_core::platform::Platform, ios: &crate::ios::Session) -> Result<&mut dyn Backend, String> {
        #[cfg(target_os = "macos")]
        if platform == sim_core::platform::Platform::Ios
            && let Some(set) = ios.set()?
        {
            return self.backend_in_set(set, ios.opener());
        }
        #[cfg(not(target_os = "macos"))]
        let _ = ios;
        Ok(self.backend(platform))
    }
}
