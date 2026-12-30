//! One iOS app's keychain items (#2518), without its code: the access groups its entitlements
//! name, the entitlements simee's in-device tool (`sim-api`'s `native/keychaintool.m`) is built
//! with to be served those groups, what the tool prints, and which items a call picks.
//!
//! The simulator's keychain database is a file on the host, but it doesn't answer this: its account
//! and service columns are SHA-1 digests and the attributes themselves are sealed. securityd opens
//! them for a program with the group's entitlement, which on a simulator is a section in its binary.

use serde_json::{Map, Value, json};

/// The entitlements that put an app's items in a group. An app that names no group when it adds an
/// item gets the first of `keychain-access-groups`, else its application identifier, else its first
/// app group (each seen on iOS 27.2).
const GROUP_KEYS: [&str; 3] = ["keychain-access-groups", "application-identifier", "com.apple.security.application-groups"];

/// The `OSStatus` of a program with no access group at all (`errSecMissingEntitlement`).
pub const MISSING_ENTITLEMENT: i64 = -34018;
/// The `OSStatus` of an item that isn't there (`errSecItemNotFound`): something else deleted it first.
const NOT_FOUND: i64 = -25300;

/// Security's class code and the name simee gives it.
const CLASSES: [(&str, &str); 4] = [("genp", "generic_password"), ("inet", "internet_password"), ("cert", "certificate"), ("keys", "key")];

/// When an item can be read: Security's `pdmn` code and simee's name for the `kSecAttrAccessible…` constant.
const ACCESSIBLE: [(&str, &str); 7] = [
    ("ak", "when_unlocked"),
    ("ck", "after_first_unlock"),
    ("dk", "always"),
    ("akpu", "when_passcode_set_this_device_only"),
    ("aku", "when_unlocked_this_device_only"),
    ("cku", "after_first_unlock_this_device_only"),
    ("dku", "always_this_device_only"),
];

/// The keychain access groups an app with these entitlements (as JSON) has, in the order Security
/// takes them, each once.
pub fn groups(entitlements: &Value) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for key in GROUP_KEYS {
        let values = match &entitlements[key] {
            Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
            Value::String(one) => vec![one.as_str()],
            _ => Vec::new(),
        };
        for group in values {
            if !group.is_empty() && !groups.iter().any(|g| g == group) {
                groups.push(group.to_owned());
            }
        }
    }
    groups
}

/// The property list that gives a program `groups`.
pub fn entitlements(groups: &[String]) -> String {
    let list: String = groups.iter().map(|g| format!("<string>{}</string>", xml_escape(g))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>keychain-access-groups</key><array>{list}</array></dict></plist>\n"
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Which items a call means: every field given must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selector {
    pub class: Option<String>,
    pub account: Option<String>,
    pub service: Option<String>,
    pub server: Option<String>,
    pub group: Option<String>,
}

impl Selector {
    /// The names of the fields, as parameters.
    pub const FIELDS: [&'static str; 5] = ["class", "account", "service", "server", "group"];

    pub fn is_empty(&self) -> bool {
        *self == Selector::default()
    }

    /// Whether `item` (as [`Item::json`] gives it) has every field named.
    pub fn matches(&self, item: &Item) -> bool {
        let v = &item.json;
        [("class", &self.class), ("account", &self.account), ("service", &self.service), ("server", &self.server), ("group", &self.group)]
            .iter()
            .all(|(key, want)| want.as_ref().is_none_or(|want| v[*key].as_str() == Some(want)))
    }
}

/// What a `keychain_items` call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    List(Selector),
    /// An empty selector is `all: true`.
    Delete(Selector),
}

impl Call {
    pub fn parse(p: &Value) -> Result<Call, String> {
        let text = |key: &str| match &p[key] {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            _ => Err(format!("keychain_items: `{key}` must be a string")),
        };
        let selector = Selector {
            class: text("class")?,
            account: text("account")?,
            service: text("service")?,
            server: text("server")?,
            group: text("group")?,
        };
        if let Some(class) = &selector.class
            && !CLASSES.iter().any(|(_, name)| name == class)
        {
            let names: Vec<&str> = CLASSES.iter().map(|(_, name)| *name).collect();
            return Err(format!("keychain_items: unknown class `{class}` ({})", names.join(", ")));
        }
        let all = match &p["all"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err("keychain_items: `all` must be true or false".into()),
        };
        match text("action")?.as_deref().unwrap_or("list") {
            "list" if all => Err("keychain_items: `all` is for `action: delete`; list shows every item unless a selector is given".into()),
            "list" => Ok(Call::List(selector)),
            "delete" if all && !selector.is_empty() => {
                Err(format!("keychain_items: delete takes `all: true` or selectors ({}), not both", Selector::FIELDS.join(", ")))
            }
            "delete" if !all && selector.is_empty() => Err(format!(
                "keychain_items: delete needs a selector ({}), or `all: true` for every item of the app",
                Selector::FIELDS.join(", ")
            )),
            "delete" => Ok(Call::Delete(selector)),
            other => Err(format!("keychain_items: unknown action `{other}` (list, delete)")),
        }
    }

    pub fn selector(&self) -> &Selector {
        match self {
            Call::List(s) | Call::Delete(s) => s,
        }
    }
}

/// One keychain item: what a call answers about it, and the reference that names it to the tool.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub reference: String,
    pub json: Value,
}

/// What the tool's `error: <OSStatus> <what>` line says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError {
    pub status: i64,
    pub what: String,
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the keychain tool: {} (OSStatus {})", self.what, self.status)
    }
}

/// The tool's answer, its last line: a JSON array, or why there is none.
fn answer(stdout: &str) -> Result<Vec<Value>, ToolError> {
    let line = stdout.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
    if let Some(error) = line.strip_prefix("error: ") {
        let (status, what) = error.split_once(' ').unwrap_or((error, ""));
        return Err(ToolError { status: status.parse().unwrap_or(0), what: what.to_owned() });
    }
    match serde_json::from_str(line) {
        Ok(Value::Array(list)) => Ok(list),
        _ => Err(ToolError { status: 0, what: "it exited without an answer".into() }),
    }
}

/// The items in what the tool's `list` printed, by group, class, service or server, then account.
pub fn items(stdout: &str) -> Result<Vec<Item>, ToolError> {
    let mut items: Vec<Item> = answer(stdout)?.iter().map(item).collect();
    let key = |i: &Item| -> Vec<String> {
        ["group", "class", "service", "server", "account"].iter().map(|k| i.json[*k].as_str().unwrap_or_default().to_owned()).collect()
    };
    items.sort_by_cached_key(key);
    Ok(items)
}

/// Checks what the tool's `delete` printed for `n` references: an item that was already gone is
/// as good as deleted.
pub fn deleted(stdout: &str, n: usize) -> Result<(), ToolError> {
    let statuses = answer(stdout)?;
    if statuses.len() != n {
        return Err(ToolError { status: 0, what: format!("it answered for {} of {n} items", statuses.len()) });
    }
    match statuses.iter().filter_map(Value::as_i64).find(|s| !matches!(*s, 0 | NOT_FOUND)) {
        None => Ok(()),
        Some(status) => Err(ToolError { status, what: "SecItemDelete".into() }),
    }
}

fn item(raw: &Value) -> Item {
    let class = raw["class"].as_str().unwrap_or_default();
    let named = |table: &[(&str, &str)], code: &str| {
        table.iter().find(|(c, _)| *c == code).map_or_else(|| code.to_owned(), |(_, name)| (*name).to_owned())
    };
    let mut out = Map::new();
    out.insert("class".into(), json!(named(&CLASSES, class)));
    out.insert("group".into(), json!(raw["agrp"].as_str()));
    for (name, attribute) in [("account", "acct"), ("service", "svce"), ("server", "srvr"), ("label", "labl"), ("tag", "atag")] {
        if let Some(text) = attribute_text(&raw[attribute]) {
            out.insert(name.into(), json!(text));
        }
    }
    if let Some(port) = raw["port"].as_u64().filter(|p| *p != 0) {
        out.insert("port".into(), json!(port));
    }
    out.insert("accessible".into(), json!(raw["pdmn"].as_str().map(|code| named(&ACCESSIBLE, code))));
    out.insert("synchronizable".into(), json!(raw["sync"].as_i64().is_some_and(|n| n != 0)));
    for (name, attribute) in [("created", "cdat"), ("modified", "mdat")] {
        out.insert(name.into(), json!(raw[attribute].as_f64().filter(|s| *s >= 0.0).map(|s| crate::clock::iso8601((s * 1000.0) as u64))));
    }
    Item { reference: raw["ref"].as_str().unwrap_or_default().to_owned(), json: Value::Object(out) }
}

/// An attribute as text: apps store some of them (an account, a key's tag) as bytes, which read as
/// UTF-8 or, when they aren't, as `0x` and hex.
fn attribute_text(value: &Value) -> Option<String> {
    use base64::Engine as _;
    if let Some(text) = value.as_str() {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(value["base64"].as_str()?).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(String::from_utf8(bytes).unwrap_or_else(|e| {
        let hex: String = e.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!("0x{hex}")
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// The tool's `list` on iOS 27.2: a password, one for a site, and an account stored as bytes.
    const LISTED: &str = r#"[{"acct":"cy","agrp":"T1.dev.simee.app","cdat":1798313103.969974,"class":"inet","mdat":1798313103.969974,"musr":{"base64":""},"path":"","pdmn":"ak","port":443,"ptcl":0,"ref":"aW5l","srvr":"example.com","sync":0},{"acct":"ana","agrp":"T1.dev.simee.app","cdat":1798313103.966356,"class":"genp","labl":"Session","mdat":1798313104.5,"pdmn":"akpu","ref":"Z2Vu","svce":"token","sync":1},{"acct":{"base64":"/wA="},"agrp":"group.shared","class":"genp","pdmn":"zz","ref":"eHh4","svce":"token"}]"#;

    #[test]
    fn groups_come_from_three_entitlements_once_each() {
        let e = json!({"application-identifier": "T1.a", "keychain-access-groups": ["T1.b", "T1.a"], "com.apple.security.application-groups": ["group.c"]});
        assert_eq!(groups(&e), ["T1.b", "T1.a", "group.c"]);
        assert!(groups(&json!({"get-task-allow": true})).is_empty());
        assert!(groups(&json!({"application-identifier": ""})).is_empty());
    }

    #[test]
    fn the_tools_entitlements_read_back_as_its_groups() {
        let of = vec!["T1.a".to_owned(), "group.b&<c>".to_owned()];
        assert_eq!(groups(&crate::plist::xml_to_json(&entitlements(&of)).unwrap()), of);
    }

    #[test]
    fn listed_items_are_named_and_sorted() {
        let items = items(&format!("noise\n{LISTED}\n")).unwrap();
        let of = |k: &str| items.iter().map(|i| i.json[k].as_str().map(str::to_owned)).collect::<Vec<_>>();
        assert_eq!(of("class"), ["generic_password", "internet_password", "generic_password"].map(|s| Some(s.to_owned())));
        assert_eq!(of("account"), ["ana", "cy", "0xff00"].map(|s| Some(s.to_owned())));
        assert_eq!(
            items[0].json,
            json!({"class": "generic_password", "group": "T1.dev.simee.app", "account": "ana", "service": "token", "label": "Session",
                "accessible": "when_passcode_set_this_device_only", "synchronizable": true,
                "created": "2026-12-26T19:25:03.966Z", "modified": "2026-12-26T19:25:04.500Z"})
        );
        assert_eq!(
            (items[0].reference.as_str(), &items[1].json["port"], &items[1].json["server"]),
            ("Z2Vu", &json!(443), &json!("example.com"))
        );
        assert_eq!(items[2].json["accessible"], json!("zz"), "a code simee doesn't know stays as it is");
        assert_eq!(items[2].json["created"], Value::Null);
    }

    #[test]
    fn a_selector_needs_every_field_it_names() {
        let items = items(LISTED).unwrap();
        let picked = |s: Selector| items.iter().filter(|i| s.matches(i)).count();
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(picked(Selector::default()), 3);
        assert_eq!(picked(Selector { service: some("token"), ..Selector::default() }), 2);
        assert_eq!(picked(Selector { service: some("token"), group: some("group.shared"), ..Selector::default() }), 1);
        assert_eq!(picked(Selector { class: some("internet_password"), server: some("example.com"), ..Selector::default() }), 1);
        assert_eq!(picked(Selector { account: some("nobody"), ..Selector::default() }), 0);
    }

    #[test]
    fn a_delete_names_what_it_deletes() {
        let parse = |p: Value| Call::parse(&p);
        assert_eq!(parse(json!({})), Ok(Call::List(Selector::default())));
        assert_eq!(parse(json!({"action": "delete", "all": true})), Ok(Call::Delete(Selector::default())));
        let one = parse(json!({"action": "delete", "account": "ana", "class": "generic_password"})).unwrap();
        assert_eq!(one.selector().account.as_deref(), Some("ana"));
        for (p, why) in [
            (json!({"action": "delete"}), "needs a selector"),
            (json!({"action": "delete", "all": false}), "needs a selector"),
            (json!({"action": "delete", "all": true, "account": "ana"}), "not both"),
            (json!({"action": "list", "all": true}), "`all` is for"),
            (json!({"action": "wipe"}), "unknown action `wipe`"),
            (json!({"class": "password"}), "unknown class `password`"),
            (json!({"account": 3}), "`account` must be a string"),
            (json!({"action": "delete", "all": "yes"}), "`all` must be"),
        ] {
            let e = parse(p.clone()).unwrap_err();
            assert!(e.contains(why), "{p}: {e}");
        }
    }

    #[test]
    fn the_tools_failures_are_read() {
        let e = items("error: -34018 SecItemCopyMatching(genp)\n").unwrap_err();
        assert_eq!(e.status, MISSING_ENTITLEMENT);
        assert!(items("").unwrap_err().to_string().contains("without an answer"));
        assert_eq!(deleted("[0,-25300]\n", 2), Ok(()), "already gone is deleted");
        assert_eq!(deleted("[0,-50]", 2).unwrap_err().status, -50);
        assert!(deleted("[0]", 2).unwrap_err().what.contains("1 of 2"));
    }
}
