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
        #[cfg(test)]
        return self.fake_state_dir.clone();
        #[cfg(not(test))]
        return crate::state_dir();
    }

    fn fake_processes(&self) -> Option<Option<Vec<(i32, String)>>> {
        #[cfg(test)]
        return self.fake_processes.clone();
        #[cfg(not(test))]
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

#[cfg(test)]
mod os_tests {
    use serde_json::{Value, json};

    use super::*;

    /// #6185: each method reads `os`, and refuses before it reads the host.
    #[test]
    fn the_tooling_methods_refuse_an_os_that_doesnt_fit_the_call() {
        let refused = |method: &str, p: Value| {
            crate::schema::check_params(method, &p).expect("a parameter the method takes");
            sim_api_tooling::tooling::call(&mut Session::default(), method, &p).expect_err(method)
        };
        for method in ["tooling_stage", "tooling_inventory", "tooling_check", "tooling_setup_plan", "tooling_setup"] {
            let e = refused(method, json!({"platform": "android", "os": ["ios"]}));
            assert!(e.contains("platform: android"), "{method}: {e}");
            let e = refused(method, json!({"platform": "ios", "os": ["ipados"]}));
            assert!(e.contains("ipados"), "{method}: {e}");
        }
        let e = refused("tooling_stage", json!({"platform": "ios", "os": ["ios"], "items": ["tvos:24K122"]}));
        assert!(e.contains("tvos:24K122") && e.contains("(ios)"), "{e}");
        let e = refused("tooling_setup_plan", json!({"os": ["ios"], "runtimes": ["tvOS"]}));
        assert!(e.contains("tvOS") && e.contains("(ios)"), "{e}");
    }
}
