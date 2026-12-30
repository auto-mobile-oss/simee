//! What simee's API methods share, below the method table (#3380).
//!
//! `simee-api` is one crate of over a hundred modules, and nearly every one reaches back into the
//! same few: argument parsing ([`params`]), call progress and cancelation ([`progress`]), the
//! transport ([`transport`]), the signal shutdown ([`shutdown`]), a simulator launchd's inserted
//! libraries ([`launchd_env`]), child processes with a time limit ([`bounded`]) or in a group of their own
//! ([`procgroup`]), whether a process exists ([`process`]), an installed Chromium
//! ([`browser`]), files only their owner can read
//! ([`owner_files`]), where the performance store is ([`perf_store`]), the choice between a method's native
//! and stock paths ([`backend`]) and the method table's own `call` and `resolve` ([`Methods`]). They live here so that a cluster of methods can leave `simee-api`
//! without a cycle through the table: it names this crate, and the table implements the seam.
//! `simee-api` re-exports all of it, so its own paths and its callers' are unchanged.

pub mod backend;
pub mod bounded;
pub mod browser;
pub mod launchd_env;
pub mod owner_files;
pub mod params;
pub mod perf_store;
pub mod process;
pub mod procgroup;
pub mod progress;
pub mod shutdown;
pub mod transport;

use serde_json::Value;
use sim_core::platform::Platform;

/// The method table as a method sees it: the seam that lets a method call another without naming
/// the table. `simee-api`'s `Session` implements it with its own `call` and `resolve`; a crate
/// below `simee-api` takes `&mut dyn Methods`.
pub trait Methods {
    /// Runs `method` with `params` as the table does: admission, leases and routing included.
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String>;

    /// Resolves the `device` parameter to a platform and an exact id.
    fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String>;

    /// Makes the same table for another thread, for work that goes on without the caller; `None`: this
    /// one's work stays on its own.
    fn apart(&mut self) -> Option<Apart> {
        None
    }
}

/// Makes a table on the thread it is called on ([`Methods::apart`]).
pub type Apart = Box<dyn FnOnce() -> Box<dyn Methods> + Send>;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A table of one method, as a crate below `simee-api` sees the real one.
    struct Echo;

    impl Methods for Echo {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
            match method {
                "echo" => Ok(params.clone()),
                other => Err(format!("unknown method `{other}`")),
            }
        }

        fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String> {
            Ok((Platform::Android, params::str_param(params, "device").unwrap_or("booted").to_owned()))
        }
    }

    /// A method that calls another through the seam, naming neither the table nor `Session`.
    fn call_twice(table: &mut dyn Methods, params: &Value) -> Result<(Value, (Platform, String)), String> {
        Ok((table.call("echo", params)?, table.resolve(params)?))
    }

    #[test]
    fn a_method_reaches_the_table_through_the_seam() {
        let p = json!({"device": "Pixel"});
        assert_eq!(call_twice(&mut Echo, &p), Ok((p.clone(), (Platform::Android, "Pixel".to_owned()))));
        assert_eq!(Echo.call("nope", &p), Err("unknown method `nope`".to_owned()));
    }
}
