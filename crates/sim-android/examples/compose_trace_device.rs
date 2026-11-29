//! Measures a running app's Compose updates on a running AVD, as `ui_updates`' `trace` source
//! does, and prints the summary (docs/research/compose-trace.md):
//!
//! ```text
//! cargo run -p simee-android --example compose_trace_device -- <avd> <package> <seconds> [libtracing_perfetto.so or its jni dir]
//! ```

use std::path::PathBuf;
use std::time::Duration;

use simee_android::compose_trace::Request;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [avd, package, seconds, rest @ ..] = args.as_slice() else {
        return Err("usage: compose_trace_device <avd> <package> <seconds> [tracing lib]".into());
    };
    let seconds: f64 = seconds.parse().map_err(|_| format!("{seconds} isn't a number of seconds"))?;
    let lib = rest.first().map(PathBuf::from);
    let android = simee_android::Android::new(emu_avd::Env::from_env());
    let adb = android.device(avd)?.adb(&android)?;
    let got = adb.compose_trace(&Request { package, duration: Duration::from_secs_f64(seconds), top: 12, tracing_lib: lib.as_deref() })?;
    let s = &got.summary;
    println!(
        "pid {}  window {} ms  frames {}  passes {}  updates {}  update_ms {:.2}  exact {}  named {}  trace {} bytes  own trace {} bytes",
        got.pid,
        s.duration_ms,
        s.frames,
        s.passes,
        s.updates,
        s.update_ms,
        s.exact,
        s.named,
        got.trace.len(),
        got.in_process.as_ref().map_or(0, Vec::len)
    );
    for n in &s.nodes {
        println!("{:6} {:9.2} ms  {} ({}:{})  {}", n.updates, n.total_ms, n.name, n.file, n.line, n.causes.join("; "));
    }
    if s.truncated > 0 {
        println!("... {} more", s.truncated);
    }
    for limit in &s.limits {
        println!("limit: {limit}");
    }
    Ok(())
}
