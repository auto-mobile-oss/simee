//! The Android method modules that name neither the method table nor a session (#2633). `simee-api`
//! re-exports each under its old path; their tests that need the table stay there.

use sim_api_base::{app_state, ios_hang, ios_logs};
use sim_api_core::{params, progress};

pub mod android_app_ops;
pub mod android_app_state;
pub mod android_audio_event;
pub mod android_background;
pub mod android_compat;
pub mod android_connectivity;
pub mod android_content;
pub mod android_crash;
pub mod android_display_profile;
pub mod android_fault;
pub mod android_hang;
pub mod android_haptics;
pub mod android_ime;
pub mod android_intent;
pub mod android_keystore;
pub mod android_logs;
pub mod android_media_session;
pub mod android_method_trace;
pub mod android_motion;
pub mod android_push_readiness;
pub mod android_resources;
pub mod android_screen_lock;
pub mod android_settings;
pub mod android_settings_provider;
pub mod android_stand_ins;
pub mod android_system;
pub mod android_transfer;
pub mod backend;
// The ledgers are written and read by the iOS backend only: elsewhere only the check remains.
pub mod android_users;
pub mod android_vm_profile;
pub mod android_wake_unlock;
pub mod integrity;
pub mod kill_profile;

/// A test's own store, in a directory removed when it drops (`simee-api`'s `TestStore`, #2754).
#[cfg(test)]
pub(crate) struct TestStore<S> {
    store: S,
    dir: std::path::PathBuf,
}

#[cfg(test)]
impl<S> TestStore<S> {
    pub(crate) fn new(tag: &str, at: impl FnOnce(std::path::PathBuf) -> S) -> TestStore<S> {
        let dir = std::env::temp_dir().join(format!("simee-{tag}-{}-{}", std::process::id(), sim_core::entropy::hex(6).expect("random")));
        std::fs::create_dir(&dir).expect("a private dir for the test");
        TestStore { store: at(dir.join("store")), dir }
    }
}

#[cfg(test)]
impl<S> Drop for TestStore<S> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
impl<S: AsRef<std::path::Path>> AsRef<std::path::Path> for TestStore<S> {
    fn as_ref(&self) -> &std::path::Path {
        self.store.as_ref()
    }
}

#[cfg(test)]
impl<S> std::ops::Deref for TestStore<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.store
    }
}
