//! Device providers (#4122): a hosted Android device a session leases through a provider instead
//! of matching a local one. A provider reserves the device, gives the adb address it is reached
//! at, reports its health and releases it. Two kinds to start:
//!
//! - `adb`: a fixed address the user configures (`adb connect <address>`; nothing to reserve).
//! - `command`: a configured start argv that prints `{"id": "...", "address": "host:port"}` as its
//!   last line of JSON on stdout, and a stop argv that gets the reservation in its environment.
//!
//! Nothing is configured by default: a hosted device can cost money, so `session_open` reaches a
//! provider only by name and only for a name the user wrote into `<state dir>/broker/providers.json`
//! ([`Config::parse`]). The side effects (running `adb` and the commands) go through [`Host`], so
//! the logic here runs against a fake on any platform.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a provider reserved: the id its stop command is given, and where adb reaches the device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub id: String,
    pub address: String,
}

/// A reserved device as the provider last saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    Up,
    /// Unreachable or gone, with why.
    Lost(String),
}

/// A provider: reserve, connect, health, release. Release is safe to call again and after a
/// restart (it takes the stored [`Reservation`]).
pub trait Provider {
    /// Reserves a device for `session`.
    fn reserve(&mut self, session: &str) -> Result<Reservation, String>;
    /// Makes the reserved device reachable over adb.
    fn connect(&mut self, r: &Reservation) -> Result<(), String>;
    fn health(&mut self, r: &Reservation) -> Health;
    /// Disconnects and gives the device back.
    fn release(&mut self, r: &Reservation) -> Result<(), String>;
}

/// The configured providers by name.
pub trait Providers {
    fn get(&mut self, name: &str) -> Option<&mut dyn Provider>;
}

/// Runs a program: its argv, the extra environment, and what it printed on stdout.
pub trait Host {
    fn run(&mut self, argv: &[String], env: &[(&str, &str)]) -> Result<String, String>;
}

/// One provider as the user configured it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spec {
    Adb { address: String },
    Command { start: Vec<String>, stop: Vec<String> },
}

/// `providers.json`: `{"providers": {"<name>": {"kind": "adb", "address": "host:5555"}, ...}}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub providers: BTreeMap<String, Spec>,
}

impl Config {
    pub fn parse(v: &Value) -> Result<Config, String> {
        let table = v.get("providers").and_then(Value::as_object).ok_or("providers.json needs a `providers` object")?;
        let mut providers = BTreeMap::new();
        for (name, spec) in table {
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Err(format!("provider name `{name}` must be letters, digits, `-` and `_`"));
            }
            let spec = match spec["kind"].as_str() {
                Some("adb") => Spec::Adb {
                    address: valid_address(spec["address"].as_str().unwrap_or_default()).map_err(|e| format!("provider `{name}`: {e}"))?,
                },
                Some("command") => Spec::Command {
                    start: argv(spec, "start").map_err(|e| format!("provider `{name}`: {e}"))?,
                    stop: argv(spec, "stop").map_err(|e| format!("provider `{name}`: {e}"))?,
                },
                other => return Err(format!("provider `{name}`: kind must be `adb` or `command`, not {other:?}")),
            };
            providers.insert(name.clone(), spec);
        }
        Ok(Config { providers })
    }
}

fn argv(spec: &Value, key: &str) -> Result<Vec<String>, String> {
    let v: Vec<String> = spec[key].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect();
    if v.is_empty() || v.len() != spec[key].as_array().map_or(0, Vec::len) || v[0].is_empty() {
        return Err(format!("`{key}` must be an argv array of strings (no shell)"));
    }
    Ok(v)
}

/// `host:port` with a port, and nothing adb would read as another argument.
pub fn valid_address(a: &str) -> Result<String, String> {
    let (host, port) = a.rsplit_once(':').ok_or_else(|| format!("address `{a}` must be host:port"))?;
    let ok_host = !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
    if !ok_host || port.parse::<u16>().is_err() {
        return Err(format!("address `{a}` must be host:port"));
    }
    Ok(a.to_owned())
}

/// Whether `adb connect`'s answer says it connected: adb exits 0 either way.
fn connected(out: &str) -> bool {
    let out = out.to_ascii_lowercase();
    (out.contains("connected to") || out.contains("already connected")) && !out.contains("failed") && !out.contains("cannot")
}

fn adb(args: &[&str]) -> Vec<String> {
    std::iter::once("adb").chain(args.iter().copied()).map(str::to_owned).collect()
}

fn connect(host: &mut dyn Host, r: &Reservation) -> Result<(), String> {
    let out = host.run(&adb(&["connect", &r.address]), &[])?;
    if connected(&out) { Ok(()) } else { Err(format!("adb connect {}: {}", r.address, out.trim())) }
}

/// How many times a health check reconnects an `offline`, `unauthorized` or missing device
/// before it counts as lost.
const RECONNECTS: usize = 2;

fn state(host: &mut dyn Host, r: &Reservation) -> Health {
    match host.run(&adb(&["-s", &r.address, "get-state"]), &[]) {
        Ok(out) if out.trim() == "device" => Health::Up,
        Ok(out) => Health::Lost(format!("adb state `{}`", out.trim())),
        Err(e) => Health::Lost(e),
    }
}

/// A transport that dropped (`offline`, `unauthorized`, not found) is often back after one more
/// `adb connect`: try that, bounded, before saying the device is lost.
fn health(host: &mut dyn Host, r: &Reservation) -> Health {
    let mut seen = state(host, r);
    for _ in 0..RECONNECTS {
        if seen == Health::Up {
            break;
        }
        let _ = connect(host, r);
        seen = state(host, r);
    }
    seen
}

/// A fixed adb address.
pub struct AdbProvider<H: Host> {
    pub address: String,
    pub host: H,
}

impl<H: Host> Provider for AdbProvider<H> {
    fn reserve(&mut self, _session: &str) -> Result<Reservation, String> {
        Ok(Reservation { id: self.address.clone(), address: self.address.clone() })
    }
    fn connect(&mut self, r: &Reservation) -> Result<(), String> {
        connect(&mut self.host, r)
    }
    fn health(&mut self, r: &Reservation) -> Health {
        health(&mut self.host, r)
    }
    fn release(&mut self, r: &Reservation) -> Result<(), String> {
        // The device isn't ours to stop: disconnect only. A device already gone is released.
        let _ = self.host.run(&adb(&["disconnect", &r.address]), &[]);
        Ok(())
    }
}

/// A start and a stop command.
pub struct CommandProvider<H: Host> {
    pub start: Vec<String>,
    pub stop: Vec<String>,
    pub host: H,
}

impl<H: Host> Provider for CommandProvider<H> {
    fn reserve(&mut self, session: &str) -> Result<Reservation, String> {
        let out = self.host.run(&self.start, &[("SIMEE_SESSION", session)])?;
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or("the start command printed no JSON object")?;
        let v: Value = serde_json::from_str(line).map_err(|e| format!("the start command's JSON: {e}"))?;
        let address = valid_address(v["address"].as_str().unwrap_or_default()).map_err(|e| format!("the start command's {e}"))?;
        let id = v["id"].as_str().filter(|s| !s.is_empty()).map_or_else(|| address.clone(), str::to_owned);
        Ok(Reservation { id, address })
    }
    fn connect(&mut self, r: &Reservation) -> Result<(), String> {
        connect(&mut self.host, r)
    }
    fn health(&mut self, r: &Reservation) -> Health {
        health(&mut self.host, r)
    }
    fn release(&mut self, r: &Reservation) -> Result<(), String> {
        let _ = self.host.run(&adb(&["disconnect", &r.address]), &[]);
        self.host.run(&self.stop, &[("SIMEE_RESERVATION", &r.id), ("SIMEE_ADDRESS", &r.address)]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use serde_json::json;

    use super::*;

    /// Records each run and answers from a script keyed by the argv's first words.
    type Run = (Vec<String>, Vec<(String, String)>);

    #[derive(Clone, Default)]
    struct Fake {
        log: Rc<RefCell<Vec<Run>>>,
        state: Rc<RefCell<String>>,
        start_out: Rc<RefCell<String>>,
        /// An `adb connect` brings a dropped device back.
        revive: Rc<RefCell<bool>>,
    }

    impl Host for Fake {
        fn run(&mut self, argv: &[String], env: &[(&str, &str)]) -> Result<String, String> {
            self.log.borrow_mut().push((argv.to_vec(), env.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()));
            match argv.get(1).map(String::as_str) {
                Some("connect") => {
                    if *self.revive.borrow() {
                        *self.state.borrow_mut() = "device\n".into();
                    }
                    Ok(format!("connected to {}\n", argv[2]))
                }
                Some("-s") => Ok(self.state.borrow().clone()),
                _ if argv[0] == "start" => Ok(self.start_out.borrow().clone()),
                _ => Ok(String::new()),
            }
        }
    }

    #[test]
    fn config_parses_both_kinds_and_refuses_the_rest() {
        let c = Config::parse(&json!({"providers": {
            "lab": {"kind": "adb", "address": "10.0.0.5:5555"},
            "farm": {"kind": "command", "start": ["start", "--json"], "stop": ["stop"]}}}))
        .expect("parses");
        assert_eq!(c.providers["lab"], Spec::Adb { address: "10.0.0.5:5555".into() });
        assert!(matches!(&c.providers["farm"], Spec::Command { start, .. } if start == &["start", "--json"]));
        for bad in [
            json!({}),
            json!({"providers": {"a b": {"kind": "adb", "address": "h:1"}}}),
            json!({"providers": {"a": {"kind": "adb", "address": "nohost"}}}),
            json!({"providers": {"a": {"kind": "adb", "address": "-s:5555"}}}),
            json!({"providers": {"a": {"kind": "adb", "address": "h:99999"}}}),
            json!({"providers": {"a": {"kind": "command", "start": "run it", "stop": ["x"]}}}),
            json!({"providers": {"a": {"kind": "command", "start": ["x"], "stop": []}}}),
            json!({"providers": {"a": {"kind": "gdc"}}}),
        ] {
            assert!(Config::parse(&bad).is_err(), "{bad}");
        }
        assert!(Config::parse(&json!({"providers": {}})).expect("empty is fine").providers.is_empty());
    }

    #[test]
    fn adb_provider_reserves_connects_reports_health_and_disconnects() {
        let host = Fake::default();
        *host.state.borrow_mut() = "device\n".into();
        let mut p = AdbProvider { address: "h:5555".into(), host: host.clone() };
        let r = p.reserve("s1").expect("reserve");
        assert_eq!(r.address, "h:5555");
        p.connect(&r).expect("connect");
        assert_eq!(p.health(&r), Health::Up);
        *host.state.borrow_mut() = "offline\n".into();
        assert!(matches!(p.health(&r), Health::Lost(why) if why.contains("offline")));
        p.release(&r).expect("release");
        p.release(&r).expect("release twice");
        let log = host.log.borrow();
        assert_eq!(log.iter().filter(|(a, _)| a[1] == "disconnect").count(), 2);
    }

    #[test]
    fn health_reconnects_a_dropped_device_before_calling_it_lost() {
        for dropped in ["offline\n", "unauthorized\n", ""] {
            let host = Fake::default();
            *host.state.borrow_mut() = dropped.into();
            *host.revive.borrow_mut() = true;
            let mut p = AdbProvider { address: "h:5555".into(), host: host.clone() };
            let r = p.reserve("s").expect("reserve");
            assert_eq!(p.health(&r), Health::Up, "{dropped:?}");
            assert_eq!(host.log.borrow().iter().filter(|(a, _)| a[1] == "connect").count(), 1);
        }
        // Healthy: no reconnect. Stubborn: bounded attempts, then lost.
        let host = Fake::default();
        *host.state.borrow_mut() = "device\n".into();
        let mut p = AdbProvider { address: "h:5555".into(), host: host.clone() };
        let r = p.reserve("s").expect("reserve");
        assert_eq!(p.health(&r), Health::Up);
        assert!(host.log.borrow().iter().all(|(a, _)| a[1] != "connect"));
        *host.state.borrow_mut() = "offline\n".into();
        assert!(matches!(p.health(&r), Health::Lost(_)));
        assert_eq!(host.log.borrow().iter().filter(|(a, _)| a[1] == "connect").count(), RECONNECTS);
    }

    #[test]
    fn a_failed_adb_connect_is_an_error_though_adb_exits_zero() {
        assert!(connected("connected to h:5555"));
        assert!(connected("already connected to h:5555"));
        assert!(!connected("failed to connect to 'h:5555': Connection refused"));
        assert!(!connected("cannot connect to h:5555: timed out"));
        assert!(!connected(""));
    }

    #[test]
    fn command_provider_reads_the_address_and_passes_the_reservation_to_stop() {
        let host = Fake::default();
        *host.start_out.borrow_mut() = "booting...\n{\"id\": \"vm-9\", \"address\": \"vm9.example:5555\"}\n".into();
        let mut p = CommandProvider { start: vec!["start".into()], stop: vec!["stop".into()], host: host.clone() };
        let r = p.reserve("ses-1").expect("reserve");
        assert_eq!(r, Reservation { id: "vm-9".into(), address: "vm9.example:5555".into() });
        p.release(&r).expect("release");
        let log = host.log.borrow();
        assert_eq!(log[0].1, vec![("SIMEE_SESSION".to_owned(), "ses-1".to_owned())]);
        let stop = log.last().expect("stop ran");
        assert_eq!(stop.0, vec!["stop".to_owned()]);
        assert!(stop.1.contains(&("SIMEE_RESERVATION".to_owned(), "vm-9".to_owned())));
    }

    #[test]
    fn command_provider_refuses_output_without_a_usable_address() {
        for out in ["", "no json here", "{\"id\": \"x\"}", "{\"address\": \"-bad:1\"}", "{not json"] {
            let host = Fake::default();
            *host.start_out.borrow_mut() = out.into();
            let mut p = CommandProvider { start: vec!["start".into()], stop: vec!["stop".into()], host };
            assert!(p.reserve("s").is_err(), "{out:?}");
        }
    }
}
