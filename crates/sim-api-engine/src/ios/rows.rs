//! A simulator's own settings as rows of text, read and written natively: what `reset` captures and
//! puts back between sessions (#2464) and what the mutation journal puts back at a lease's end
//! where the setter has no read of its own (#2462, the status bar).
//!
//! - `ui`: `appearance`, `content_size`, `increase_contrast` and `status_bar` (the overrides in
//!   force, as JSON), through CoreSimulator;
//! - `accessibility`: `invert` and `reduce_motion`, through the device's `defaults`;
//! - `locale`: `language`, `locale`, `time_zone`, `rtl` and `hour_cycle` as JSON, through `defaults` and `launchctl`.
//!
//! A row the device can't say is left out, and one it hasn't set is `None`.

use serde_json::{Value, json};
use sim_core::debug::{CONTENT_SIZES, content_size};
use sim_coresim::{Appearance, Device, StatusBar};
use sim_guest::accessibility::Request as Accessibility;
use sim_guest::device_baseline::Rows;

use crate::params::err;

pub(super) const NAMESPACES: [&str; 3] = ["ui", "accessibility", "locale"];
const ACCESSIBILITY: [&str; 2] = ["invert", "reduce_motion"];
const LOCALE: [&str; 5] = ["language", "locale", "time_zone", "rtl", "hour_cycle"];

/// The rows of `namespace` on `d`, in the device set `set`.
pub(super) fn list(set: Option<&str>, d: &Device, namespace: &str) -> Result<Rows, String> {
    let mut rows = Rows::new();
    match namespace {
        "ui" => {
            for key in ["appearance", "content_size", "increase_contrast", "status_bar"] {
                match get(set, d, namespace, key) {
                    Ok(Some(value)) => drop(rows.insert(key.to_owned(), Some(value))),
                    Ok(None) if key == "status_bar" => drop(rows.insert(key.to_owned(), None)),
                    // A device kind without it (Apple TV has no text size), or an Xcode without its read.
                    Ok(None) | Err(_) if key != "appearance" => {}
                    Ok(None) => {}
                    Err(why) => return Err(why),
                }
            }
        }
        "accessibility" => {
            let read = super::accessibility(set, d, Some(Accessibility::parse(&json!({}))?))?;
            for key in ACCESSIBILITY {
                if let Some(value) = read["fields"][key].get("value") {
                    rows.insert(key.to_owned(), Some(value.to_string()));
                }
            }
        }
        "locale" => {
            for key in LOCALE {
                rows.insert(key.to_owned(), get(set, d, namespace, key)?);
            }
        }
        other => return Err(format!("iOS has no `{other}` settings")),
    }
    Ok(rows)
}

/// One row's value; `None` when the device has none.
pub(super) fn get(set: Option<&str>, d: &Device, namespace: &str, key: &str) -> Result<Option<String>, String> {
    Ok(match (namespace, key) {
        ("ui", "appearance") => Some(super::appearance_of(set, d)?.to_owned()),
        ("ui", "content_size") => {
            let category = d.content_size().map_err(err)?;
            category.and_then(|i| CONTENT_SIZES.get(usize::try_from(i).ok()?)).map(|s| (*s).to_owned())
        }
        ("ui", "increase_contrast") => d.increase_contrast().map_err(err)?.map(|on| on.to_string()),
        ("ui", "status_bar") => status_bar_text(&d.status_bar().map_err(err)?),
        ("locale", _) => match &super::locale(set, d, &json!({"setting": key}))?["value"] {
            Value::Null => None,
            value => Some(value.to_string()),
        },
        _ => return Err(format!("iOS has no `{namespace}/{key}` setting")),
    })
}

/// Sets one row; `None` unsets it.
pub(super) fn put(set: Option<&str>, d: &Device, namespace: &str, key: &str, value: Option<&str>) -> Result<(), String> {
    let bad = || format!("`{}` isn't a value of `{namespace}/{key}`", value.unwrap_or("nothing"));
    let parsed = || value.and_then(|v| serde_json::from_str::<Value>(v).ok()).ok_or_else(bad);
    match (namespace, key) {
        ("ui", "appearance") => {
            let mode = match value {
                Some("dark") => Appearance::Dark,
                Some("light") => Appearance::Light,
                _ => return Err(bad()),
            };
            d.set_appearance(mode).map_err(err)
        }
        ("ui", "content_size") => d.set_content_size(value.and_then(content_size).ok_or_else(bad)?).map_err(err),
        ("ui", "increase_contrast") => d.set_increase_contrast(parsed()?.as_bool().ok_or_else(bad)?).map_err(err),
        ("ui", "status_bar") => {
            let bar = value.map(|_| parsed().and_then(|v| status_bar_from(&v).ok_or_else(bad))).transpose()?;
            // An override in force that the row lacks would stay: clear them all first.
            d.clear_status_bar().map_err(err)?;
            let Some(bar) = bar else { return Ok(()) };
            // A Wi-Fi or cellular override brings a data network with it, and a data network one
            // brings Wi-Fi and cellular ones: name the network only when it isn't there already.
            d.override_status_bar(&StatusBar { data_network: None, ..bar.clone() }).map_err(err)?;
            if d.status_bar().map_err(err)?.data_network == bar.data_network {
                return Ok(());
            }
            d.override_status_bar(&bar).map_err(err)
        }
        ("accessibility", _) => super::accessibility(set, d, Some(Accessibility::parse(&json!({(key): parsed()?}))?)).map(drop),
        ("locale", _) => {
            let value = if value.is_some() { parsed()? } else { Value::Null };
            let p = sim_guest::locale::restore_params(key, &value);
            super::locale(set, d, &p).map(drop)
        }
        _ => Err(format!("iOS has no `{namespace}/{key}` setting")),
    }
}

/// The status bar's overrides as the row's JSON; `None` when nothing is overridden.
fn status_bar_text(bar: &StatusBar) -> Option<String> {
    (*bar != StatusBar::default()).then(|| {
        // The service answers a time in the device's format, its AM or PM cut but not the space
        // before it ("9:41\u{202f}"), and refuses that same text back.
        json!({"time": bar.time.as_deref().map(str::trim), "data_network": bar.data_network, "wifi": bar.wifi, "cellular": bar.cellular,
            "operator": bar.operator, "battery": bar.battery})
        .to_string()
    })
}

fn status_bar_from(v: &Value) -> Option<StatusBar> {
    let pair = |key: &str| match &v[key] {
        Value::Null => Some(None),
        pair => Some(Some((pair[0].as_u64()?, pair[1].as_u64()?))),
    };
    v.as_object()?;
    Some(StatusBar {
        time: v["time"].as_str().map(str::to_owned),
        data_network: v["data_network"].as_u64(),
        wifi: pair("wifi")?,
        cellular: pair("cellular")?,
        operator: v["operator"].as_str().map(str::to_owned),
        battery: pair("battery")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_bar_row_reads_back_as_the_overrides_it_was_made_from() {
        assert_eq!(status_bar_text(&StatusBar::default()), None, "nothing overridden is no row");
        let bar = StatusBar {
            time: Some("9:41".into()),
            wifi: Some((3, 2)),
            operator: Some(String::new()),
            battery: Some((2, 100)),
            ..StatusBar::default()
        };
        let text = status_bar_text(&bar).expect("a row");
        assert_eq!(status_bar_from(&serde_json::from_str(&text).expect("json")), Some(bar));
        let read = StatusBar { time: Some("9:41\u{202f}".into()), ..StatusBar::default() };
        assert!(status_bar_text(&read).expect("a row").contains(r#""time":"9:41""#));
        assert_eq!(status_bar_from(&json!("9:41")), None);
        assert_eq!(status_bar_from(&json!({"wifi": 3})), None);
    }
}
