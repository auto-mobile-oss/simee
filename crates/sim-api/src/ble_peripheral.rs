//! `ble_peripheral` (#2524): a simulated BLE peripheral in an Android device's radio range, started,
//! changed, read and stopped through emu's console (`ble`). emu runs it as one more device on the
//! netsimd the guest's Bluetooth is bridged to, so it needs a netsim group, and every device in the
//! group sees it. One path: `backend: stock` answers `unsupported`.

use serde_json::{Value, json};
use sim_core::ble_console::Command;
use sim_core::ble_peripheral::{Advertise, Peripheral};
use sim_core::platform::Platform;

use crate::observe::{code, coded};
use crate::params::{need_str, opt_bool, str_param};

const NO_STOCK_PATH: &str = "ble_peripheral has no stock path: adb has no command that puts a Bluetooth device in the guest's radio \
     range, and neither has the stock emulator's console; only simee's emu does, over netsimd";

/// What a call asks for, checked before the device is touched.
pub(crate) fn request(p: &Value) -> Result<Command, String> {
    const START: [&str; 5] = ["name", "services", "address", "connectable", "interval_ms"];
    const SET: [&str; 2] = ["characteristic", "value"];
    let action = need_str(p, "action")?;
    let takes: &[&str] = match action {
        "start" => &START,
        "set" => &SET,
        "status" | "stop" => &[],
        _ => return Err("`action` is `status`, `start`, `set` or `stop`".into()),
    };
    let given = |key: &str| p.get(key).filter(|v| !v.is_null());
    if let Some(key) = START.iter().chain(&SET).find(|k| given(k).is_some() && !takes.contains(k)) {
        return Err(format!("`{key}` doesn't apply to action {action}"));
    }
    match action {
        "start" => {
            let services = given("services").ok_or("missing `services`: [{uuid, characteristics: [{uuid, properties, value}]}]")?;
            let mut advertise = Advertise::default();
            if let Some(on) = opt_bool(p, "connectable")? {
                advertise.connectable = on;
            }
            if let Some(v) = given("interval_ms") {
                advertise.interval_ms =
                    v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("`interval_ms` must be a whole number from 20 to 10240")?;
            }
            let peripheral = Peripheral {
                name: need_str(p, "name")?.to_owned(),
                address: given("address").map(|_| need_str(p, "address").map(str::to_owned)).transpose()?,
                services: serde_json::from_value(services.clone()).map_err(|e| format!("`services` doesn't read: {e}"))?,
                advertise,
            };
            peripheral.validate()?;
            Ok(Command::Start(peripheral))
        }
        "set" => Command::set(need_str(p, "characteristic")?, need_str(p, "value")?),
        "stop" => Ok(Command::Stop),
        _ => Ok(Command::Status),
    }
}

/// Answers the peripheral as it is after the call.
pub(crate) fn android(d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let command = request(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(coded(code::UNSUPPORTED, NO_STOCK_PATH));
    }
    crate::backend::run(
        "ble_peripheral",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_| Ok(()), |_, ()| Ok(json!(d.ble(&command)?))),
        (|_| Err(NO_STOCK_PATH.into()), |_, ()| Err(NO_STOCK_PATH.into())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_read_into_its_command_or_refused_by_name() {
        let services = json!([{"uuid": "180F", "characteristics": [{"uuid": "2A19", "properties": ["read"], "value": "5a"}]}]);
        let start = json!({"action": "start", "name": "Lock", "services": services, "connectable": false, "interval_ms": 200});
        let Ok(Command::Start(p)) = request(&start) else { panic!("{:?}", request(&start)) };
        assert_eq!((p.name.as_str(), p.address, p.advertise), ("Lock", None, Advertise { connectable: false, interval_ms: 200 }));
        assert_eq!(p.services[0].characteristics[0].value, "5a");
        assert_eq!(request(&json!({"action": "set", "characteristic": "2A19", "value": ""})), Command::set("2a19", ""));
        assert_eq!(request(&json!({"action": "stop", "name": null})), Ok(Command::Stop));
        for (p, why) in [
            (json!({}), "missing string parameter `action`"),
            (json!({"action": "pair"}), "`action` is `status`"),
            (json!({"action": "status", "name": "Lock"}), "`name` doesn't apply to action status"),
            (json!({"action": "start", "name": "Lock", "value": "00"}), "`value` doesn't apply to action start"),
            (json!({"action": "start", "name": "Lock"}), "missing `services`"),
            (json!({"action": "start", "services": services}), "missing string parameter `name`"),
            (json!({"action": "start", "name": "Lock", "services": [{"id": "180F"}]}), "`services` doesn't read"),
            (json!({"action": "start", "name": "Lock", "services": services, "interval_ms": 0.5}), "`interval_ms` must be"),
            (json!({"action": "start", "name": "Lock", "services": services, "interval_ms": 5}), "20 to 10240"),
            (json!({"action": "start", "name": "Lock", "services": services, "address": 7}), "`address`"),
            (json!({"action": "start", "name": "Lock", "services": services, "address": "F0"}), "six hex bytes"),
            (json!({"action": "set", "value": "00"}), "missing string parameter `characteristic`"),
            (json!({"action": "set", "characteristic": "2A19"}), "missing string parameter `value`"),
            (json!({"action": "set", "characteristic": "2A19", "value": "0"}), "hex bytes"),
        ] {
            let e = request(&p).expect_err("refused");
            assert!(e.contains(why), "{p}: {e}");
        }
    }
}
