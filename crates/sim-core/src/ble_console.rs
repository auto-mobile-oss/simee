//! emu's `ble` console command (#2524), both ways: the words that start a simulated BLE peripheral
//! ([`crate::ble_peripheral`]), change a value, read it and stop it, and the one line of JSON it
//! answers. Pure: `emu-vmm`'s `bt/ble.rs` runs the command, `sim-android` sends it.

use serde::{Deserialize, Serialize};

use crate::ble_peripheral::{MAX_DESCRIPTION, MAX_VALUE, Peripheral, Service, Uuid, parse_hex, to_hex};

/// What the console says to words it can't read.
pub const USAGE: &str = "usage: ble start <description, JSON as hex> | ble set <characteristic uuid> [value, hex] | ble status | ble stop";

/// One `ble` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start(Peripheral),
    /// A characteristic's new value, which a subscribed central is notified of.
    Set {
        characteristic: Uuid,
        value: Vec<u8>,
    },
    Status,
    Stop,
}

impl Command {
    /// The words after `ble`. The description is hex, as the console splits a line at whitespace.
    pub fn words(&self) -> Result<String, String> {
        Ok(match self {
            Command::Start(p) => {
                p.validate()?;
                let json = serde_json::to_vec(p).map_err(|e| e.to_string())?;
                if json.len() > MAX_DESCRIPTION {
                    return Err(too_long(json.len()));
                }
                format!("start {}", to_hex(&json))
            }
            Command::Set { characteristic, value } => format!("set {characteristic} {}", to_hex(value)),
            Command::Status => "status".into(),
            Command::Stop => "stop".into(),
        })
    }

    /// Reads [`words`](Self::words), checking what they describe.
    pub fn parse(words: &[&str]) -> Result<Command, String> {
        match words {
            ["start", hex] => {
                if hex.len() / 2 > MAX_DESCRIPTION {
                    return Err(too_long(hex.len() / 2));
                }
                let p: Peripheral = serde_json::from_slice(&parse_hex(hex)?).map_err(|e| format!("the description doesn't read: {e}"))?;
                p.validate()?;
                Ok(Command::Start(p))
            }
            ["set", uuid, value @ ..] if value.len() <= 1 => {
                Command::set(uuid, value.first().copied().unwrap_or_default())
            }
            ["status"] => Ok(Command::Status),
            ["stop"] => Ok(Command::Stop),
            _ => Err(USAGE.into()),
        }
    }

    /// `characteristic`'s new `value` (hex), within the size a characteristic holds.
    pub fn set(characteristic: &str, value: &str) -> Result<Command, String> {
        let value = parse_hex(value)?;
        if value.len() > MAX_VALUE {
            return Err(format!("value is {} bytes, over {MAX_VALUE}", value.len()));
        }
        Ok(Command::Set { characteristic: Uuid::parse(characteristic)?, value })
    }
}

fn too_long(len: usize) -> String {
    format!("the description is {len} bytes of JSON, over {MAX_DESCRIPTION}")
}

/// What the peripheral is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// None runs.
    #[default]
    Off,
    /// Its controller is coming up.
    Starting,
    Advertising,
    /// A central is connected; advertising resumes when it leaves.
    Connected,
    /// netsimd went away: it joins again when one answers.
    Rejoining,
    /// The controller refused it: stop it and start another.
    Failed,
}

/// What `ble` answers: the peripheral as it is now, or `state: off` alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    pub name: Option<String>,
    pub address: Option<String>,
    /// The netsim group it is in: every device in the group can see it.
    pub group: Option<String>,
    /// The connected central's address.
    pub central: Option<String>,
    /// The characteristics that central subscribed to.
    pub subscribed: Vec<String>,
    /// The services with each characteristic's value now, a central's writes included.
    pub services: Vec<Service>,
}

impl Status {
    /// The reply's one line.
    pub fn line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads the reply's lines.
    pub fn parse(lines: &[String]) -> Result<Status, String> {
        let line = lines.last().ok_or("emu answered `ble` with nothing")?;
        serde_json::from_str(line).map_err(|e| format!("emu's answer to `ble` doesn't read: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble_peripheral::Characteristic;

    fn lock() -> Peripheral {
        Peripheral {
            // Spaces and quotes: neither may split the console's words.
            name: "Front \"door\" lock".into(),
            address: Some("F0:F1:F2:F3:F4:F5".into()),
            services: vec![Service {
                uuid: "180F".into(),
                characteristics: vec![Characteristic { uuid: "2A19".into(), properties: vec!["read".into()], value: "5a".into() }],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_command_is_read_as_it_was_written() {
        let battery = Uuid::parse("2A19").expect("uuid");
        for c in [
            Command::Start(lock()),
            Command::Set { characteristic: battery, value: vec![0, 0xff] },
            Command::Set { characteristic: battery, value: vec![] },
            Command::Status,
            Command::Stop,
        ] {
            let words = c.words().expect("words");
            assert_eq!(Command::parse(&words.split_whitespace().collect::<Vec<_>>()), Ok(c), "{words}");
        }
    }

    #[test]
    fn words_that_describe_nothing_valid_are_refused() {
        let hex = |s: &str| to_hex(s.as_bytes());
        for (words, why) in [
            (vec![], "usage"),
            (vec!["start".to_owned()], "usage"),
            (vec!["status".into(), "now".into()], "usage"),
            (vec!["start".into(), "7b7".into()], "not hex"),
            (vec!["start".into(), hex("{")], "doesn't read"),
            (vec!["start".into(), hex(r#"{"name": "x"}"#)], "at least one service"),
            (vec!["start".into(), "20".repeat(MAX_DESCRIPTION + 1)], "over 1048576"),
            (vec!["set".into(), "battery".into(), "00".into()], "not a UUID"),
            (vec!["set".into(), "2A19".into(), "zz".into()], "not hex"),
            (vec!["set".into(), "2A19".into(), "00".repeat(MAX_VALUE + 1)], "over 512"),
            (vec!["set".into(), "2A19".into(), "00".into(), "01".into()], "usage"),
        ] {
            let e = Command::parse(&words.iter().map(String::as_str).collect::<Vec<_>>()).expect_err("refused");
            assert!(e.contains(why), "{e}");
        }
        assert!(Command::Start(Peripheral::default()).words().is_err(), "checked before it is sent too");
    }

    /// Even with more service UUIDs than an advertisement holds.
    #[test]
    fn the_largest_description_the_limits_allow_fits_a_command() {
        use crate::ble_peripheral::{MAX_CHARACTERISTICS, MAX_SERVICES};
        let props = ["read", "write", "write_no_response", "notify", "indicate"];
        let p = Peripheral {
            name: "n".repeat(29),
            services: (0..MAX_SERVICES)
                .map(|s| Service {
                    uuid: format!("{s:08x}-1234-5678-1234-56789abcdef0"),
                    characteristics: (0..MAX_CHARACTERISTICS)
                        .map(|c| Characteristic {
                            uuid: format!("{:08x}-1234-5678-1234-56789abcdef0", s * MAX_CHARACTERISTICS + c),
                            properties: props.map(str::to_owned).into(),
                            value: "00".repeat(MAX_VALUE),
                        })
                        .collect(),
                })
                .collect(),
            ..Default::default()
        };
        assert!(serde_json::to_vec(&p).expect("json").len() < MAX_DESCRIPTION);
    }

    #[test]
    fn a_status_is_one_line_and_reads_back() {
        let on = Status {
            state: State::Connected,
            name: Some("Front door\r\nlock".into()),
            address: Some("F0:F1:F2:F3:F4:F5".into()),
            group: Some("g".into()),
            central: Some("BB:BB:BB:00:00:01".into()),
            subscribed: vec!["2a19".into()],
            services: lock().services,
        };
        for s in [on, Status::default()] {
            let line = s.line();
            assert!(!line.contains(['\r', '\n']), "{line}");
            assert_eq!(Status::parse(&[line]), Ok(s));
        }
        assert!(Status::default().line().contains(r#""state":"off""#));
        assert!(Status::parse(&[]).is_err() && Status::parse(&["hello".into()]).is_err());
    }
}
