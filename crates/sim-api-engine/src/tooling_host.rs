//! What `simee-api-tooling` asks of this crate (#3425): the session it calls through
//! ([`Ctx`]). The tooling and storage methods sit below this crate, so what they read of a
//! session is a trait they take and this module fills in.

use std::path::PathBuf;

use sim_api_tooling::Ctx;
use sim_recording::recording::RecordingStore;

use crate::methods::Session;

impl Ctx for Session {
    fn android_env(&mut self) -> emu_avd::Env {
        self.android.backend().env.clone()
    }

    fn state_dir(&self) -> Option<PathBuf> {
        // Under test the real state directory is never used, so a test that creates devices can't
        // append its temp homes to the user's tooling registry (#951); `None` records nothing.
        #[cfg(any(test, feature = "testing"))]
        return self.fake_state_dir.clone();
        #[cfg(not(any(test, feature = "testing")))]
        return crate::state_dir();
    }

    fn fake_processes(&self) -> Option<Option<Vec<(i32, String)>>> {
        #[cfg(any(test, feature = "testing"))]
        return self.fake_processes.clone();
        #[cfg(not(any(test, feature = "testing")))]
        return None;
    }

    fn recordings_root(&self) -> Result<PathBuf, String> {
        Ok(crate::perf::host_store()?.root().join("recordings"))
    }

    fn has_live_owner(&self, store: &RecordingStore, device: &str, id: &str) -> bool {
        crate::record::has_live_owner(store, device, id)
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_apple_kind_with_no_platform_says_it_is_only_on_macos_elsewhere() {
        let mut s = Session::default();
        let out = sim_api_tooling::tooling::call(&mut s, "tooling_inventory", &json!({"kind": "sim_runtime", "sizes": false}))
            .expect("inventory");
        assert!(out["apple"]["error"].as_str().is_some_and(|e| e.contains("only on macOS")), "{out}");
        // No kind: the Android half stands alone, with no Apple error beside it.
        let all = sim_api_tooling::tooling::call(&mut s, "tooling_inventory", &json!({"sizes": false})).expect("inventory");
        assert!(all.get("apple").is_none(), "{all}");
    }
}
