//! `siri` on iOS (#2486): opens Siri with a typed request, as if `phrase` had been spoken.
//! AutoMobile's runner does it with XCTest's `XCUISiriService.activate(voiceRecognitionText:)`;
//! XCTest asks testmanagerd, whose `XCTDSiriInterface` sends AssistantServices'
//! `-[AFSettingsConnection startUIRequestWithText:]` to assistantd. simee's in-device tool
//! (`native/siritool.m`) sends that message itself, signed with the `com.apple.assistant.settings`
//! entitlement assistantd checks. On iOS 27.2, "what time is it" opens Siri with the request shown
//! and then its clock answer. On iOS 26.5 the request reaches Siri the same way (SpringBoard's
//! `SASRequestSourceTesting` activation, carrying the text), but Siri dismisses itself at once and
//! posts "Siri Not Available: Data for using Siri is downloading": SpringBoard's
//! `+[AFUISiriSession availabilityState]` finds `+[AFConnection isAvailable]` NO (no network path,
//! and no on-device understanding: "no UOD support") and doesn't start the request. XCUISiriService
//! takes the same path, so it gets the same answer. The tool reads those same inputs once
//! assistantd has the request and answers `declined`, which this call returns as `unavailable`
//! with the reason (a few milliseconds: it waits only for the network monitor's first update).
//!
//! Two other routes were tried and don't work (PR #3080): HID's Siri button crashes iOS 27.2's
//! backboardd, and the `dtuhidd` route opens only Siri's voice orb, with no way to type.
//!
//! The stock tools have no Siri: `simctl` sends no button and has no assistant command, so
//! `backend: stock` answers `unsupported`.

use serde_json::{Value, json};
use sim_core::debug::{self, SiriReply};
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::Device;

use super::Session;
use crate::params::{err, need_str};

const SOURCE: &str = include_str!("../../native/siritool.m");
const ENTITLEMENTS: &str = include_str!("../../native/siritool.entitlements");

/// How long the tool may take: AssistantServices loads and assistantd answers the barrier in well
/// under a second on a warm device; a wedged one must not hang the call.
const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Runs `siri` on an iOS device by the path `backend` asks for; answers `{backend_used}`.
pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let phrase = debug::siri_phrase(need_str(p, "phrase")?)?.to_owned();
    if crate::params::str_param(p, "backend") == Some("stock") {
        return Err(no_stock());
    }
    crate::backend::run(
        "siri",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| native_check(s.device(p)?), |_: &mut Session, d: Device| native(&d, &phrase)),
        (|_: &mut Session| Err::<(), _>(no_stock()), |_: &mut Session, ()| Err(no_stock())),
    )
}

/// The native path's check: the device booted (assistantd runs only in a booted one).
fn native_check(d: Device) -> Result<Device, String> {
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    Ok(d)
}

/// Builds (once per runtime SDK) and runs the in-device tool, and reads its answer.
fn native(d: &Device, phrase: &str) -> Result<Value, String> {
    let tool = tool(d)?;
    let out = d.exec_within(&tool, &["ask".to_owned(), phrase.to_owned()], &[], TOOL_TIMEOUT).map_err(err)?;
    match SiriReply::parse(&out.stdout, &out.stderr)? {
        SiriReply::Sent => Ok(json!({})),
        SiriReply::Off(why) => Err(format!("{}: {why}", d.info().name)),
        SiriReply::Unavailable(why) => Err(format!("unavailable: Siri can't be asked on {}: {why}", d.info().name)),
        SiriReply::Declined(why) => Err(format!("unavailable: Siri can't answer on {}: {why}", d.info().name)),
    }
}

/// The Siri tool for the device's simulator SDK, built on first use with its entitlement linked
/// into `__TEXT,__entitlements`.
fn tool(d: &Device) -> Result<String, String> {
    let sdk = sim_netshape::Sdk::for_runtime(&d.info().runtime_id)?;
    let dir = sim_netshape::cache_dir();
    std::fs::create_dir_all(&dir).map_err(err)?;
    let plist = dir.join("siritool.entitlements");
    std::fs::write(&plist, ENTITLEMENTS).map_err(|e| format!("{}: {e}", plist.display()))?;
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    // The entitlements are part of the build: other ones make another tool.
    let source = format!("{SOURCE}\n/* entitlements:\n{ENTITLEMENTS}*/\n");
    let path = sim_netshape::objc_tool(sdk, "siritool", &source, &["-framework", "Foundation", "-framework", "Network", &section])?;
    Ok(path.display().to_string())
}

/// Why `siri` has no stock path on iOS.
fn no_stock() -> String {
    crate::observe::coded(
        crate::observe::code::UNSUPPORTED,
        "`siri` has no stock path on iOS: `simctl` sends no Siri button and has no assistant command; use backend native or auto"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn siri_is_ios_only_with_a_native_path() {
        assert_eq!(crate::methods::platforms("siri"), &[Platform::Ios]);
        assert_eq!(crate::backend::help("siri"), Some(json!({"ios": {"native": "all", "stock": "missing"}})));
    }

    #[test]
    fn stock_is_unsupported_and_says_why() {
        let why = no_stock();
        assert!(why.starts_with("unsupported: "), "{why}");
        assert!(why.contains("simctl"), "{why}");
    }

    #[test]
    fn the_tool_carries_the_entitlement_assistantd_checks() {
        assert!(ENTITLEMENTS.contains("<key>com.apple.assistant.settings</key>"));
        assert!(SOURCE.contains("startUIRequestWithText:") && SOURCE.contains("respondsToSelector"));
    }
}
