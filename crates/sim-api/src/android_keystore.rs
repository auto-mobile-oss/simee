//! `keystore` on Android (#2517): an app's KeyStore aliases listed and deleted, and a key
//! attestation chain exported. None of the three needs code in the app under test.
//!
//! `list` and `reset` run the image's own `keystore_cli_v2` as the app's uid
//! ([`sim_android::keystore`]), native over simee's own adb client, stock over the `adb` binary. The
//! keystore serves a uid its own keys only, so a release app on an image with no root is
//! `unsupported`. `attestation` asks CtrlProxy, which makes a temporary key of its own: the chain says
//! what this device's keystore attests (security level, boot state, root), for CtrlProxy's identity.
//! One for the app under test names that app's package and challenge, so only its own code can ask
//! for it. No stock tool prints a chain.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_android::ctrlproxy::{Client, Timeouts, setup};
use sim_android::{Android, Device};
use sim_core::ctrlproxy::Incoming;
use sim_core::keystore as wire;
use sim_core::platform::Platform;

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["keystore"];

/// What `attestation` with `backend: stock` answers.
const STOCK_ATTESTATION: &str = "unsupported: no stock tool exports an attestation (`keystore_cli_v2` lists and deletes keys and prints no \
     certificate chain); native asks the CtrlProxy app on the device (`ctrlproxy` installs it)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    List {
        app: String,
    },
    /// `alias`: the one key; None: all of them.
    Reset {
        app: String,
        alias: Option<String>,
    },
    Attestation,
}

/// A call's action, checked before the device is touched.
pub(crate) fn parse(p: &Value) -> Result<Action, String> {
    let action = need_str(p, "action")?;
    let (alias, all) = (str_param(p, "alias"), opt_bool(p, "all")?.unwrap_or(false));
    if action != "reset" && (alias.is_some() || all) {
        return Err(format!("keystore: `alias` and `all` are for `action: reset`, not `{action}`"));
    }
    let app = || sim_android::apps::package_name(need_str(p, "bundle_id")?).map(str::to_owned);
    match action {
        "list" => Ok(Action::List { app: app()? }),
        "reset" => match (alias, all) {
            (Some(alias), false) => Ok(Action::Reset { app: app()?, alias: Some(alias.to_owned()) }),
            (None, true) => Ok(Action::Reset { app: app()?, alias: None }),
            (None, false) => Err("give `alias` (the key to delete) or `all: true` (every key the app has)".into()),
            (Some(_), true) => Err("give `alias` or `all: true`, not both".into()),
        },
        "attestation" => {
            if str_param(p, "bundle_id").is_some() {
                return Err(
                    "unsupported: the host can't export an attestation for an app: it names the app that made the key, so only that \
                     app's own code can ask for one. Without `bundle_id` the chain is CtrlProxy's, for a temporary key"
                        .into(),
                );
            }
            if str_param(p, "backend") == Some("stock") {
                return Err(STOCK_ATTESTATION.into());
            }
            Ok(Action::Attestation)
        }
        other => Err(format!("keystore: unknown action `{other}` (list, reset or attestation)")),
    }
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let action = parse(p)?;
    crate::backend::run(
        "keystore",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| if action == Action::Attestation { d.adb_stock(android) } else { d.adb_native() },
            |_: &mut (), adb: Adb| match &action {
                Action::Attestation => attestation(&adb, setup::free_port()?),
                keys => on_keys(&adb, keys),
            },
        ),
        (
            |_: &mut ()| if action == Action::Attestation { Err(STOCK_ATTESTATION.into()) } else { d.adb_stock(android) },
            |_: &mut (), adb: Adb| on_keys(&adb, &action),
        ),
    )
}

fn on_keys(adb: &Adb, action: &Action) -> Result<Value, String> {
    match action {
        Action::List { app } => Ok(json!({"bundle_id": app, "aliases": adb.keystore_aliases(app)?})),
        Action::Reset { app, alias } => Ok(json!({"bundle_id": app, "deleted": adb.keystore_delete(app, alias.as_deref())?})),
        Action::Attestation => Err(STOCK_ATTESTATION.into()),
    }
}

/// The chain of a temporary key of CtrlProxy's, over an `adb forward` on `port` that is removed after.
fn attestation(adb: &Adb, port: u16) -> Result<Value, String> {
    let timeouts = Timeouts { call: Duration::from_millis(wire::EXPORT_TIMEOUT_MS), ..Timeouts::default() };
    let answer = Client::connect_forwarded(adb, port, None, timeouts)
        .map_err(|e| format!("{e}; is CtrlProxy running on the device (`ctrlproxy` says, and installs and enables it)?"))
        .and_then(|mut client| export(&mut client));
    // Best effort: the answer counts, and a forward that wasn't made has nothing to remove.
    adb.remove_forward(port).ok();
    answer
}

fn export(client: &mut Client) -> Result<Value, String> {
    wire::require_export(client.supported_commands()).map_err(|e| e.to_string())?;
    let reply = client.call(wire::export_request().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let reply = Incoming::Message { kind: reply.kind, request_id: None, body: reply.body };
    let (certificates, attestation) = wire::read_attestation(Some(&reply)).map_err(|e| e.to_string())?;
    Ok(json!({"certificates": certificates, "attestation": attestation.to_json()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_refused_by_its_parameters_before_the_device_is_touched() {
        for (p, says) in [
            (json!({}), "missing string parameter `action`"),
            (json!({"action": "wipe"}), "list, reset or attestation"),
            (json!({"action": "list"}), "missing string parameter `bundle_id`"),
            (json!({"action": "list", "bundle_id": "com.a", "alias": "k"}), "are for `action: reset`"),
            (json!({"action": "reset", "bundle_id": "com.a"}), "give `alias`"),
            (json!({"action": "reset", "bundle_id": "com.a", "all": false}), "give `alias`"),
            (json!({"action": "reset", "bundle_id": "com.a", "alias": "k", "all": true}), "not both"),
            (json!({"action": "reset", "bundle_id": "a; rm -rf /", "all": true}), "package"),
            (json!({"action": "attestation", "bundle_id": "com.a"}), "unsupported: the host can't export an attestation for an app"),
            (json!({"action": "attestation", "backend": "stock"}), "unsupported: no stock tool exports an attestation"),
        ] {
            let e = parse(&p).expect_err(&p.to_string());
            assert!(e.contains(says), "{p}: {e}");
        }
        assert_eq!(parse(&json!({"action": "attestation"})), Ok(Action::Attestation));
    }
}

/// Run on `sim_android::testing`'s fake keystore guest, which is unix only.
#[cfg(all(test, unix))]
mod device_tests {
    use std::net::{Ipv4Addr, TcpListener};

    use sim_android::testing::{fake_adb, fake_emulator, write_keystore_guest};
    use sim_core::scratch::Scratch;
    use tungstenite::Message;

    use super::*;

    const CHAIN: &str = include_str!("../../sim-core/testdata/attestation/emulator-api35-attestation-chain.json");

    #[test]
    fn list_and_reset_agree_over_both_adb_clients() {
        let root = Scratch::short("sa-keystore");
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        fake_adb(&android);
        let tools = root.join("sdk/platform-tools");
        write_keystore_guest(&tools, 36, "");
        let emulator = fake_emulator(&android, "phone");
        let script = tools.join("adb");
        let _adbd = emulator.adbd(move |cmd, _| {
            let out = std::process::Command::new(&script).args(["shell", cmd]).output().expect("guest");
            (out.stdout, out.stderr, out.status.code().map_or(255, |c| c as u8))
        });
        let device = android.device("phone").expect("device");
        for backend in ["native", "stock"] {
            std::fs::write(tools.join("keys"), "session\ntoken\nspare\n").expect("keys");
            let run = |mut p: Value| {
                p["backend"] = json!(backend);
                call(&android, &device, &p)
            };
            let app = "com.example.app";
            let listed = run(json!({"action": "list", "bundle_id": app})).expect("list");
            assert_eq!(listed, json!({"bundle_id": app, "aliases": ["session", "spare", "token"], "backend_used": backend}));
            let one = run(json!({"action": "reset", "bundle_id": app, "alias": "token"})).expect("one");
            assert_eq!(one, json!({"bundle_id": app, "deleted": ["token"], "backend_used": backend}));
            let all = run(json!({"action": "reset", "bundle_id": app, "all": true})).expect("all");
            assert_eq!(all["deleted"], json!(["session", "spare"]));
            assert_eq!(std::fs::read_to_string(tools.join("keys")).expect("keys"), "");
            let e = run(json!({"action": "list", "bundle_id": "com.example.release"})).expect_err("no root");
            assert!(e.starts_with("unsupported: "), "{backend}: {e}");
        }
    }

    /// CtrlProxy on a loopback socket that answers one request with `reply`'s fields; `supported` is
    /// what its greeting lists.
    fn exported(supported: &'static [&'static str], reply: Value) -> (Result<Value, String>, String) {
        let dir = Scratch::short("sa-attest");
        let adb = write_keystore_guest(&dir, 36, "");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(listener.accept().expect("accept").0).expect("handshake");
            let hello = json!({"type": "connected", "id": 1, "supportedCommands": supported, "timestamp": 1});
            ws.send(Message::text(hello.to_string())).expect("greeting");
            while let Ok(message) = ws.read() {
                let Message::Text(text) = message else { continue };
                let request: Value = serde_json::from_str(text.as_str()).expect("request");
                assert_eq!(request["type"], "export_attestation");
                let mut reply = reply.clone();
                reply["requestId"] = request["requestId"].clone();
                ws.send(Message::text(reply.to_string())).expect("reply");
            }
        });
        let answer = attestation(&adb, port);
        server.join().expect("server");
        let log = std::fs::read_to_string(dir.join("log")).expect("log");
        assert!(log.trim_end().ends_with(&format!("forward --remove tcp:{port}")), "the forward is taken down: {log}");
        (answer, log)
    }

    #[test]
    fn an_attestation_is_ctrlproxys_chain_and_what_it_says() {
        let chain = serde_json::from_str::<Value>(CHAIN).expect("fixture")["chainBase64Der"].clone();
        let reply = json!({"type": "attestation_chain", "timestamp": 1, "certificateChainBase64": chain});
        let (answer, log) = exported(&["export_attestation"], reply);
        let answer = answer.expect("chain");
        assert_eq!(answer["certificates"], chain);
        assert_eq!(answer["attestation"]["app"]["packages"][0]["name"], "dev.jasonpearson.automobile.ctrlproxy");
        assert_eq!(answer["attestation"]["chain"].as_array().map(Vec::len), Some(3));
        assert!(log.contains("tcp:8765"), "{log}");
    }

    #[test]
    fn a_ctrlproxy_that_cannot_export_says_why() {
        let old = exported(&["request_swipe"], json!({})).0.expect_err("too old");
        assert!(old.contains("too old to export key attestation"), "{old}");
        let reply = json!({"type": "attestation_chain", "timestamp": 1, "certificateChainBase64": [], "error": "no StrongBox"});
        let failed = exported(&["export_attestation"], reply).0.expect_err("failed");
        assert!(failed.contains("no StrongBox"), "{failed}");
    }
}
