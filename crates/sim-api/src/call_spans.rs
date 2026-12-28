//! An opt-in record of where a call's time goes: with `SIMEE_CALL_SPANS` naming a file, every request on the socket
//! appends one JSON line, `{"method", "spans": [{name, start_ns, end_ns, cpu_ns, thread, process}]}`, from the moment
//! its line was read to the moment its answer was ready to send ([`sim_core::spans`]). `prototype_stamp` and `host_app`
//! name their steps, the app's process on host ART included. `scripts/bench/prototype-frame.py` reads it. No parameter,
//! result or error text is written.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::json;
use sim_core::spans::{self, Clocks};

/// The file to append to.
const ENV: &str = "SIMEE_CALL_SPANS";

fn file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os(ENV).filter(|v| !v.is_empty()).map(PathBuf::from)).as_ref()
}

/// The clocks a call's spans are stamped with.
pub(crate) const CLOCKS: Clocks = Clocks { wall: sim_hostclock::mono_ns, cpu: sim_hostclock::thread_cpu_ns };

/// Answers a request with `call`, which says the method's name, and writes its spans when that was asked for.
pub(crate) fn request<T>(call: impl FnOnce(&mut String) -> T) -> T {
    let mut method = String::new();
    let Some(file) = file() else { return call(&mut method) };
    let (answer, spans) = spans::record(CLOCKS, || spans::span("request", || call(&mut method)));
    // One write, so lines of two connections don't mix. A file that can't be written is never the call's failure.
    let line = format!("{}\n", json!({"method": method, "spans": spans}));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = f.write_all(line.as_bytes());
    }
    answer
}
