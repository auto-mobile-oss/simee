//! The [`Host`] of this crate's tests: no method table, and `owner.sock` spoken in the API's JSON lines.
//! `simee-api`'s `record_tests.rs` checks that its own host answers `declared` and `read_only` the same.

use std::io::{BufRead, BufReader, Write};

use sim_core::backend::{Declared, Support};

use super::*;
use crate::transport::Stream;

pub(crate) struct TestHost;

pub(crate) static HOST: TestHost = TestHost;

impl Host for TestHost {
    fn lookup(&self, _: &Value, _: bool) -> Result<Target, String> {
        Err("no devices under test".into())
    }

    fn screen(&self, _: &Target) -> Option<Screen> {
        Some(Screen { width: 96, height: 160, scale: 2.0, extra: Default::default() })
    }

    fn frame_sampler(&self) -> Box<FrameSampler> {
        Box::new(|_, _, _, _, _| {})
    }

    fn build(&self) -> String {
        "0.0.0+test".into()
    }

    fn connect(&self, socket: &std::path::Path) -> std::io::Result<Box<dyn Peer>> {
        Ok(Box::new(Lines(BufReader::new(Stream::connect(socket)?))))
    }

    fn serve(&self, stream: Stream, answer: &mut dyn FnMut(&str, &Value) -> Result<Value, String>) {
        let Ok(mut writer) = stream.try_clone() else { return };
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let request: Value = serde_json::from_str(&line).expect("a request");
            let reply = match answer(request["method"].as_str().expect("a method"), &request["params"]) {
                Ok(result) => json!({"ok": true, "result": result}),
                Err(error) => json!({"ok": false, "error": error}),
            };
            if writeln!(writer, "{reply}").is_err() {
                return;
            }
        }
    }

    fn holds_across_calls(&self) -> bool {
        true
    }

    fn read_only(&self, method: &str, p: &Value) -> bool {
        method == "keyboard" && p["hide"] != true
    }

    fn declared(&self, method: &str, _: Platform) -> Declared {
        assert!(["record_start", "record_stop"].contains(&method), "`{method}` has one path");
        Declared { native: Support::All, stock: Support::All, mutating: true }
    }

    fn hermetic(&self) -> bool {
        true
    }
}

struct Lines(BufReader<Stream>);

impl Peer for Lines {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        writeln!(self.0.get_mut(), "{}", json!({"method": method, "params": params})).map_err(|e| e.to_string())?;
        let mut line = String::new();
        if self.0.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("the owner closed the connection".into());
        }
        let mut reply: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        match reply["error"].as_str() {
            Some(error) => Err(error.to_owned()),
            None => Ok(reply["result"].take()),
        }
    }
}

/// The two methods with a native and a stock path run through the shared runner, which says which ran.
#[test]
fn the_methods_with_two_backends_run_through_the_shared_runner() {
    let source = include_str!("lib.rs");
    for method in ["record_start", "record_stop"] {
        assert!(source.contains(&format!("sim_api_core::backend::run(\n            \"{method}\",")), "{method} doesn't call backend::run");
    }
}
