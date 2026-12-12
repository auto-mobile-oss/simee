//! `sdk_request` and `sdk_capabilities` (#3338): what an app's SDK answers over the SDK channel
//! (docs/design/sdk-channel.md), asked from the host. `sim_core::sdk_channel::capability` decides
//! before anything is sent (kind, payload, capability, deadline); [`SdkHost`] sends the `req` to the
//! app's newest connection and brings back its `res`.
//!
//! There is one path, simee's own channel, so `backend: stock` answers `unsupported`. A refusal or
//! an app's error is the error text, led by its code: `invalid_payload`, `capability_missing`,
//! `not_connected`, `busy`, `timeout`, or the app's own (`not_registered`, `unknown_kind`, `failed`).
//! Prefs, SQL, the keychain and network rules aren't kinds: `prefs_*`, `db_*`, `reset_keychain` and
//! `network_*` do them from the host.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::sdk_channel::capability::{self, Planned};

use crate::methods::Session;
use crate::params::{need_str, str_param};
use crate::sdk_host::{Connected, SdkHost};

pub(crate) const METHODS: &[&str] = &["sdk_request", "sdk_capabilities"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

const STOCK_UNSUPPORTED: &str = "unsupported: the SDK channel has no stock path: adb and simctl have no way to ask an app's SDK";

/// How much longer than the request's deadline the call waits for the connection to answer
/// `timeout` itself.
const GRACE: Duration = Duration::from_secs(5);

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let (platform, device) = crate::methods::resolve(s, p)?;
    // No host: nothing has armed this device's channel, so no app can be connected to it.
    let host = SdkHost::of(&device).unwrap_or_else(|| SdkHost::new(&device));
    serve(&host, platform, &device, method, p)
}

fn serve(host: &SdkHost, platform: Platform, device: &str, method: &str, p: &Value) -> Result<Value, String> {
    if str_param(p, "backend") == Some("stock") {
        return Err(STOCK_UNSUPPORTED.into());
    }
    let act = |_: &mut (), ()| if method == "sdk_request" { request(host, device, p) } else { capabilities(host, device, p) };
    crate::backend::run(
        method,
        platform,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Ok(()), act),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, String>(STOCK_UNSUPPORTED.into())),
    )
}

/// The newest connection `p` names.
fn connection(host: &SdkHost, bundle: &str, p: &Value) -> Result<Connected, String> {
    host.newest(bundle, str_param(p, "process"))
        .ok_or_else(|| format!("not_connected: `{bundle}` has no connection to the SDK channel (is the app running with the SDK armed?)"))
}

/// The capabilities the app's `hello` (or its latest `capabilities`) declared.
fn capabilities(host: &SdkHost, device: &str, p: &Value) -> Result<Value, String> {
    let bundle = need_str(p, "bundle_id")?;
    let c = connection(host, bundle, p)?;
    let declared = capability::declared(&c.capabilities);
    Ok(json!({"device": device, "bundle_id": bundle, "process": c.process, "declared": declared, "capabilities": c.capabilities}))
}

fn request(host: &SdkHost, device: &str, p: &Value) -> Result<Value, String> {
    let bundle = need_str(p, "bundle_id")?;
    let kind = need_str(p, "kind")?;
    let payload = match p.get("payload") {
        None | Some(Value::Null) => json!({}),
        Some(v) => v.clone(),
    };
    let timeout = match p.get("timeout_ms") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("invalid_payload: `timeout_ms` is a whole number of milliseconds")?),
    };
    let c = connection(host, bundle, p)?;
    let Planned { kind, deadline_ms } = capability::plan(kind, &payload, &c.capabilities, timeout).map_err(|e| e.to_string())?;
    let answer = host.request(bundle, Some(&c.process), kind.as_str(), payload, deadline_ms).map_err(|e| format!("not_connected: {e}"))?;
    let outcome = answer
        .recv_timeout(Duration::from_millis(deadline_ms) + GRACE)
        .map_err(|_| format!("timeout: the connection gave no answer within {deadline_ms} ms plus its grace"))?;
    match outcome {
        Ok(body) => Ok(json!({
            "device": device, "bundle_id": bundle, "process": c.process, "kind": kind.as_str(), "body": body.unwrap_or(Value::Null),
        })),
        Err(e) => Err(format!("{}: {}", e.code, e.message)),
    }
}

#[cfg(all(test, unix))]
mod tests;
