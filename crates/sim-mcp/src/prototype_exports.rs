//! A prototype this server has shown, as a resource in each of `prototype_export`'s formats (#2533):
//! `simee://prototype/{id}/{web,embed,compose,swiftui}`, and the same under AutoMobile's
//! `automobile:prototype/...`. Its `variant` and `mcpSessionId` parameters aren't taken: simee keeps
//! neither variant groups nor which client showed a revision.

use serde_json::{Value, json};
use sim_core::error_detail::{classify, prefix};

use crate::backend::Backend;
use crate::resources::{decode, encode, failed, passive_call};
use crate::rpc::{INTERNAL_ERROR, RpcError};

const OWN: &str = "simee://prototype/";
/// AutoMobile's spelling.
const ALIAS: &str = "automobile:prototype/";

/// Each format and the MIME type AutoMobile serves it as.
const FORMATS: [(&str, &str); 4] =
    [("web", "text/html"), ("embed", "application/json"), ("compose", "text/x-kotlin"), ("swiftui", "text/x-swift")];

/// What such a resource names: the prototype, the format and the URI's query parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrototypeExport {
    id: String,
    format: &'static str,
    mime: &'static str,
    /// Which device's, when the id was shown on several.
    device: Option<String>,
    frame: Option<String>,
    /// As written: a number is asked for when it is read, so a wrong one is told what is wrong.
    revision: Option<String>,
}

/// The export `uri` names; `None` for anything else.
pub(crate) fn parse(uri: &str) -> Option<PrototypeExport> {
    let rest = uri.strip_prefix(OWN).or_else(|| uri.strip_prefix(ALIAS))?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (id, name) = path.split_once('/')?;
    let (format, mime) = FORMATS.into_iter().find(|(format, _)| *format == name)?;
    let id = decode(id).filter(|id| !id.is_empty())?;
    let mut export = PrototypeExport { id, format, mime, device: None, frame: None, revision: None };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "device" => &mut export.device,
            "frame" => &mut export.frame,
            "revision" => &mut export.revision,
            _ => return None,
        };
        if slot.replace(decode(value)?).is_some() {
            return None;
        }
    }
    Some(export)
}

/// The formats' URI templates.
pub(crate) fn templates() -> Vec<Value> {
    let texts = [
        (
            "Prototype as a web page",
            "{?device,frame,revision}",
            "A prototype shown from this server, as one self-contained HTML page in a device frame (`frame`, a frame's id; the `prototype_export` \
             method). `revision` is a kept revision, by default the latest; `device` the one meant when the id was shown on several.",
        ),
        (
            "Prototype as an embed envelope",
            "{?device,revision}",
            "A prototype shown from this server, as the envelope AutoMobile's web library mounts: {format, version, requires, spec}. `revision` \
             and `device` are as for the web page.",
        ),
        (
            "Prototype as Jetpack Compose",
            "{?device,revision}",
            "A prototype shown from this server, as one Kotlin file. `revision` and `device` are as for the web page.",
        ),
        (
            "Prototype as SwiftUI",
            "{?device,revision}",
            "A prototype shown from this server, as one Swift file. `revision` and `device` are as for the web page.",
        ),
    ];
    FORMATS
        .into_iter()
        .zip(texts)
        .map(|((format, mime), (title, query, description))| {
            json!({"uriTemplate": format!("{OWN}{{id}}/{format}{query}"), "name": format!("prototype-{format}"), "title": title,
                "mimeType": mime, "description": description})
        })
        .collect()
}

impl PrototypeExport {
    /// The one spelling of the URI: its parameters in order.
    pub(crate) fn uri(&self) -> String {
        let query: Vec<String> = [("device", &self.device), ("frame", &self.frame), ("revision", &self.revision)]
            .into_iter()
            .filter_map(|(key, value)| Some(format!("{key}={}", encode(value.as_ref()?))))
            .collect();
        let sep = if query.is_empty() { "" } else { "?" };
        format!("{OWN}{}/{}{sep}{}", encode(&self.id), self.format, query.join("&"))
    }

    /// `prototype_export`'s parameters; never a `path`, so a read writes no file.
    fn params(&self) -> Result<Value, String> {
        let mut params = json!({"id": self.id, "format": self.format});
        for (key, value) in [("device", &self.device), ("frame", &self.frame)] {
            if let Some(value) = value {
                params[key] = json!(value);
            }
        }
        if let Some(text) = &self.revision {
            let plain = text.len() <= 16 && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit());
            let number = text.parse::<u64>().ok().filter(|_| plain);
            params["revision"] = json!(number.ok_or_else(|| {
                format!("Invalid prototype revision \"{text}\": use a positive integer, or omit revision for the latest.")
            })?);
        }
        Ok(params)
    }

    /// The resource's contents. What the client got wrong (an id never shown, a revision not kept) is
    /// invalid params, with the method's own words.
    pub(crate) fn contents(&self, backend: &dyn Backend, uri: &str) -> Result<Value, RpcError> {
        let invalid = |message: &str| RpcError::invalid_params(message).with_data(json!({"uri": uri}));
        let params = self.params().map_err(|e| invalid(&e))?;
        let out = passive_call(backend, "prototype_export", params).map_err(|e| match classify(&e).code {
            "bad_request" => invalid(prefix(&e).map_or(e.as_str(), |(_, text)| text)),
            _ => failed(uri, e),
        })?;
        let text = out["source"].as_str().ok_or_else(|| RpcError::new(INTERNAL_ERROR, "the export has no source"))?;
        let mut meta = json!({});
        for (key, name) in [
            ("device", "device"),
            ("revision", "revision"),
            ("device_revision", "deviceRevision"),
            ("revisions", "revisions"),
            ("frame", "frame"),
            ("sha256", "sha256"),
            ("warnings", "warnings"),
        ] {
            if let Some(value) = out.get(key).filter(|v| !v.is_null()) {
                meta[name] = value.clone();
            }
        }
        Ok(json!({"uri": uri, "mimeType": self.mime, "text": text, "_meta": meta}))
    }

    /// Which revision a read would give, from the format that costs least to make; `None` when it can't be read.
    pub(crate) fn revision(&self, backend: &dyn Backend) -> Option<String> {
        let cheap = PrototypeExport { format: "embed", frame: None, ..self.clone() };
        let out = passive_call(backend, "prototype_export", cheap.params().ok()?).ok()?;
        Some(json!([out["device"], out["revision"]]).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fake::Fake;
    use crate::resources::{canonical, fingerprint, read, spelling, templates as served};
    use crate::rpc::INVALID_PARAMS;
    use crate::tools::Toolsets;

    #[test]
    fn hostile_ids_round_trip_as_one_segment() {
        for id in ["home", "../../etc/passwd", "a/b", "a b?c=d&e#f", "100%", "%2F", "é", "icons", "icons2", "guide", "starters", "web"] {
            let uri = format!("{OWN}{}/web?revision=3&frame={}", encode(id), encode("a&b=c"));
            let export = parse(&uri).expect(&uri);
            assert_eq!((export.id.as_str(), export.format, export.frame.as_deref()), (id, "web", Some("a&b=c")), "{uri}");
            assert_eq!(parse(&export.uri()), Some(export.clone()));
            let alias = uri.replace(OWN, ALIAS);
            assert_eq!(spelling(&alias), Some(export.uri()), "both spellings are one resource");
        }
        for junk in [
            "simee://prototype/a/b/web",
            "simee://prototype//web",
            "simee://prototype/web",
            "simee://prototype/home/flutter",
            "simee://prototype/home/web/",
            "simee://prototype/%zz/web",
            "simee://prototype/%FF/web",
            "simee://prototype/home/web?revision=1&revision=2",
            "simee://prototype/home/web?frame",
            "automobile:prototype/home/web?variant=b",
            "automobile:prototype/home/embed?mcpSessionId=s",
        ] {
            assert_eq!(spelling(junk), None, "{junk}");
        }
    }

    #[test]
    fn a_read_is_one_export_that_writes_no_file() {
        let (fake, all) = (Fake::with_devices(), Toolsets::all());
        fake.answer(
            "prototype_export",
            Ok(json!({"id": "a/b", "source": "S", "device": "phone", "revision": 2, "revisions": [1, 2], "device_revision": 7, "sha256": "x", "warnings": []})),
        );
        for (format, mime) in FORMATS {
            let uri = format!("automobile:prototype/a%2Fb/{format}?revision=2");
            let got = read(&fake, &all, &uri).expect(&uri).remove(0);
            let meta = json!({"device": "phone", "revision": 2, "revisions": [1, 2], "deviceRevision": 7, "sha256": "x", "warnings": []});
            assert_eq!(got, json!({"uri": uri, "mimeType": mime, "text": "S", "_meta": meta}));
            assert_eq!(fake.called("prototype_export").last(), Some(&json!({"id": "a/b", "format": format, "revision": 2})));
        }
        read(&fake, &all, "simee://prototype/home/web?frame=iphone-16&device=phone").expect("read");
        let sent = json!({"id": "home", "format": "web", "device": "phone", "frame": "iphone-16", sim_api::PASSIVE: true});
        assert_eq!(fake.called("prototype_export").last(), Some(&sent));

        // A subscriber hears of a revision, and none is drawn to find it.
        let at = || fingerprint(&fake, "simee://prototype/home/web").expect("a revision");
        let before = at();
        assert_eq!(fake.called("prototype_export").last().expect("a call")["format"], "embed");
        fake.answer("prototype_export", Ok(json!({"device": "phone", "revision": 3})));
        assert_ne!(at(), before);
    }

    #[test]
    fn what_the_client_got_wrong_is_invalid_params_in_its_own_words() {
        let (fake, all) = (Fake::with_devices(), Toolsets::all());
        for revision in ["0", "01", "-1", "+1", "1.5", "", "12345678901234567"] {
            let e = read(&fake, &all, &format!("{OWN}home/web?revision={}", encode(revision))).expect_err(revision);
            assert!(e.code == INVALID_PARAMS && e.message.starts_with("Invalid prototype revision"), "{}", e.message);
        }
        assert!(fake.called("prototype_export").is_empty());
        fake.answer("prototype_export", Err("bad_request: unknown prototype \"home\": this server hasn't shown it".into()));
        let e = read(&fake, &all, "simee://prototype/home/web").expect_err("never shown");
        assert_eq!((e.code, e.message.as_str()), (INVALID_PARAMS, "unknown prototype \"home\": this server hasn't shown it"));
        fake.answer("prototype_export", Err("failed: disk".into()));
        assert_eq!(read(&fake, &all, "simee://prototype/home/web").expect_err("broken").code, INTERNAL_ERROR);
    }

    #[test]
    fn it_is_served_with_the_tool_it_reads_through() {
        let (fake, core) = (Fake::with_devices(), Toolsets::default());
        let names = |sets: &Toolsets| served(sets).to_string().matches("\"prototype-").count();
        assert_eq!((names(&Toolsets::all()), names(&core)), (5, 0), "the four formats and the icons");
        for uri in ["simee://prototype/home/web", "automobile:prototype/home/swiftui"] {
            assert!(canonical(uri, &Toolsets::all()).is_some() && canonical(uri, &core).is_none(), "{uri}");
            assert!(read(&fake, &core, uri).expect_err(uri).message.contains("`prototype_export` tool"));
        }
        assert!(fake.called("prototype_export").is_empty());
    }
}
