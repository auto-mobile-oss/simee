//! The content seed plan (#3477, part of #2512): `{contacts?, call_log?, sms_inbox?}` checked,
//! turned into `content insert` requests and seeder broadcasts, and the output of each read back.
//!
//! Every seeded row carries AutoMobile's namespace account ([`NAMESPACE`]: `account_name` and
//! `account_type` on a raw contact, `subscription_component_name` on a call), so cleanup is one
//! `content delete` filtered on it ([`cleanup`]). Contacts and SMS go through the on-device seeder
//! (`SEED` to `SeedReceiver`): a contact needs a data row per field, and SMS needs the default SMS
//! role ([`holds_sms_role`]). A call whose number `content` can't bind (`--bind` splits on `:`)
//! goes through the seeder too. The `seed` method and the seeder itself stay in #2512.

use serde_json::{Map, Value, json};

use crate::content_provider::{Action, Request, Typed, failure, parse_rows};
use crate::intent::{Extra, Intent, Kind, parse_output};

/// The account every seeded row carries.
pub const NAMESPACE: &str = "automobile.ns1";
/// The seeder's package, which holds the SMS role while seeding.
pub const SEEDER_PACKAGE: &str = "dev.jasonpearson.automobile.contentseeder";
/// The seeder's broadcast action.
pub const SEED_ACTION: &str = "dev.jasonpearson.automobile.contentseeder.SEED";
/// The seeder's receiver.
pub const SEED_COMPONENT: &str = "dev.jasonpearson.automobile.contentseeder/.SeedReceiver";
/// Most records of one kind in a plan.
pub const MAX_RECORDS: usize = 100;

const RAW_CONTACTS: &str = "content://com.android.contacts/raw_contacts";
const CALL_LOG: &str = "content://call_log/calls";
const SMS_INBOX: &str = "content://sms/inbox";

/// One contact: a name, and a phone number or an email address if it has them.
#[derive(Clone, Debug, PartialEq)]
pub struct Contact {
    pub name: String,
    pub phone: Option<String>,
    pub email: Option<String>,
}

/// One call log row. `call_type` is `CallLog.Calls.TYPE`: 1 incoming, 2 outgoing, 3 missed,
/// 4 voicemail, 5 rejected, 6 blocked, 7 answered externally.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub number: String,
    pub call_type: u8,
    pub date_ms: Option<i64>,
    pub duration_s: Option<i64>,
}

/// One message in the inbox.
#[derive(Clone, Debug, PartialEq)]
pub struct Sms {
    pub address: String,
    pub body: String,
    pub date_ms: Option<i64>,
    pub read: bool,
}

/// A checked seed plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub contacts: Vec<Contact>,
    pub call_log: Vec<Call>,
    pub sms_inbox: Vec<Sms>,
}

/// One command of a plan.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// A `content` call; read it with [`insert_result`].
    Content(Request),
    /// A seeder broadcast; read it with [`broadcast_result`].
    Broadcast(Intent),
}

/// What a seeder broadcast answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seeded {
    /// `{"inserted":N}`: rows added.
    Inserted(u64),
    /// `content://sms/N`: the message's URI.
    Uri(String),
}

fn field<'a>(rec: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    rec.get(key).filter(|v| !v.is_null())
}

fn string(rec: &Map<String, Value>, at: &str, key: &str, required: bool) -> Result<Option<String>, String> {
    match field(rec, key) {
        None if required => Err(format!("{at}.{key} is required")),
        None => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() && required => Err(format!("{at}.{key} can't be empty")),
        Some(Value::String(s)) if s.chars().any(|c| c.is_control() && c != '\n') => {
            Err(format!("{at}.{key} can't contain control characters"))
        }
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(format!("{at}.{key} must be a string, not {other}")),
    }
}

fn count(rec: &Map<String, Value>, at: &str, key: &str) -> Result<Option<i64>, String> {
    match field(rec, key) {
        None => Ok(None),
        Some(v) => {
            v.as_i64().filter(|n| *n >= 0).map(Some).ok_or_else(|| format!("{at}.{key} must be a non-negative whole number, not {v}"))
        }
    }
}

fn only(rec: &Map<String, Value>, at: &str, keys: &[&str]) -> Result<(), String> {
    match rec.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(format!("{at}.{k} isn't a field ({})", keys.join(", "))),
        None => Ok(()),
    }
}

/// A section's records, each with where it is (`call_log[0]`) for an error.
type Located<'a> = Vec<(String, &'a Map<String, Value>)>;

fn records<'a>(p: &'a Value, key: &str) -> Result<Located<'a>, String> {
    let list = match p.get(key) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(other) => return Err(format!("{key} must be a list of records, not {other}")),
    };
    if list.len() > MAX_RECORDS {
        return Err(format!("{key} has {} records; at most {MAX_RECORDS}", list.len()));
    }
    list.iter()
        .enumerate()
        .map(|(i, r)| r.as_object().map(|m| (format!("{key}[{i}]"), m)).ok_or_else(|| format!("{key}[{i}] must be an object, not {r}")))
        .collect()
}

impl Plan {
    /// Checks `{contacts?, call_log?, sms_inbox?}`. Contacts are `{name, phone?, email?}`, calls
    /// `{number, type (1..7), date_ms?, duration_s?}`, messages `{address, body, date_ms?, read?}`.
    /// An error names the field (`call_log[0].type`).
    pub fn parse(p: &Value) -> Result<Plan, String> {
        let top = p.as_object().ok_or_else(|| format!("seed plan must be an object, not {p}"))?;
        if let Some(k) = top.keys().find(|k| !matches!(k.as_str(), "contacts" | "call_log" | "sms_inbox")) {
            return Err(format!("`{k}` isn't a seed section (contacts, call_log, sms_inbox)"));
        }
        let mut plan = Plan::default();
        for (at, r) in records(p, "contacts")? {
            only(r, &at, &["name", "phone", "email"])?;
            plan.contacts.push(Contact {
                name: string(r, &at, "name", true)?.unwrap_or_default(),
                phone: string(r, &at, "phone", false)?,
                email: string(r, &at, "email", false)?,
            });
        }
        for (at, r) in records(p, "call_log")? {
            only(r, &at, &["number", "type", "date_ms", "duration_s"])?;
            let call_type = match field(r, "type") {
                None => return Err(format!("{at}.type is required (1..7)")),
                Some(v) => v.as_u64().filter(|t| (1..=7).contains(t)).ok_or_else(|| format!("{at}.type must be 1..7, not {v}"))? as u8,
            };
            plan.call_log.push(Call {
                number: string(r, &at, "number", true)?.unwrap_or_default(),
                call_type,
                date_ms: count(r, &at, "date_ms")?,
                duration_s: count(r, &at, "duration_s")?,
            });
        }
        for (at, r) in records(p, "sms_inbox")? {
            only(r, &at, &["address", "body", "date_ms", "read"])?;
            let read = match field(r, "read") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(other) => return Err(format!("{at}.read must be true or false, not {other}")),
            };
            plan.sms_inbox.push(Sms {
                address: string(r, &at, "address", true)?.unwrap_or_default(),
                body: string(r, &at, "body", true)?.unwrap_or_default(),
                date_ms: count(r, &at, "date_ms")?,
                read,
            });
        }
        Ok(plan)
    }

    /// The commands in order: one broadcast for all contacts, then each call, then each message.
    pub fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        if !self.contacts.is_empty() {
            let list: Vec<Value> = self.contacts.iter().map(|c| json!({"name": c.name, "phone": c.phone, "email": c.email})).collect();
            steps.push(Step::Broadcast(seeder("contacts", Value::Array(list))));
        }
        for c in &self.call_log {
            steps.push(if c.number.contains(':') {
                // `content --bind` splits on `:` and prints its usage text.
                let rec = json!({"number": c.number, "type": c.call_type, "date_ms": c.date_ms, "duration_s": c.duration_s});
                Step::Broadcast(seeder("call_log", rec))
            } else {
                let mut values = vec![
                    ("number".to_owned(), Typed::Str(c.number.clone())),
                    ("type".to_owned(), Typed::Int(c.call_type.into())),
                    ("subscription_component_name".to_owned(), Typed::Str(NAMESPACE.to_owned())),
                ];
                if let Some(d) = c.date_ms {
                    values.push(("date".to_owned(), Typed::Long(d)));
                }
                if let Some(d) = c.duration_s {
                    values.push(("duration".to_owned(), Typed::Long(d)));
                }
                Step::Content(Request { uri: CALL_LOG.to_owned(), user: None, action: Action::Insert { values } })
            });
        }
        for s in &self.sms_inbox {
            let rec = json!({"address": s.address, "body": s.body, "date_ms": s.date_ms, "read": s.read});
            steps.push(Step::Broadcast(seeder("sms", rec)));
        }
        steps
    }
}

fn seeder(op: &str, records: Value) -> Intent {
    Intent {
        kind: Kind::Broadcast,
        action: Some(SEED_ACTION.to_owned()),
        data: None,
        mime: None,
        categories: Vec::new(),
        component: Some(SEED_COMPONENT.to_owned()),
        package: None,
        extras: vec![
            ("op".to_owned(), Extra::Str(op.to_owned())),
            ("account".to_owned(), Extra::Str(NAMESPACE.to_owned())),
            ("records".to_owned(), Extra::Str(records.to_string())),
        ],
        flags: 0,
        user: None,
        wait: false,
    }
}

fn query(uri: &str, projection: &[&str], account_column: &str) -> Request {
    Request {
        uri: uri.to_owned(),
        user: None,
        action: Action::Query {
            projection: projection.iter().map(|c| (*c).to_owned()).collect(),
            selection: Some(format!("{account_column}='{NAMESPACE}'")),
            sort: None,
        },
    }
}

/// Reads back the seeded raw contacts.
pub fn contacts_query() -> Request {
    query(RAW_CONTACTS, &["_id", "account_name", "account_type"], "account_name")
}

/// Reads back the seeded calls.
pub fn call_log_query() -> Request {
    query(CALL_LOG, &["_id", "number", "type", "subscription_component_name"], "subscription_component_name")
}

/// Reads back the SMS inbox (the seeder's messages carry no account, so it's the whole inbox).
pub fn sms_inbox_query() -> Request {
    Request {
        uri: SMS_INBOX.to_owned(),
        user: None,
        action: Action::Query {
            projection: ["_id", "address", "body", "date", "read"].map(str::to_owned).to_vec(),
            selection: None,
            sort: None,
        },
    }
}

/// The deletes that remove what the plan seeded: raw contacts and calls by account, and a seeder
/// broadcast for the messages.
pub fn cleanup() -> Vec<Step> {
    let delete = |uri: &str, column: &str| {
        Step::Content(Request {
            uri: uri.to_owned(),
            user: None,
            action: Action::Delete { selection: Some(format!("{column}='{NAMESPACE}'")) },
        })
    };
    vec![delete(RAW_CONTACTS, "account_name"), delete(CALL_LOG, "subscription_component_name"), Step::Broadcast(seeder("clear", json!([])))]
}

/// The rows a read-back query printed; an error if `content` failed (`No result found.` is none).
pub fn read_rows(request: &Request, out: &str) -> Result<Vec<Value>, String> {
    if let Some(why) = failure("query", out) {
        return Err(why);
    }
    Ok(parse_rows(out, request.columns()))
}

/// Whether an insert or delete worked: `content` prints nothing for it, and its usage text (a
/// value it can't bind) or an exception for a failure.
pub fn insert_result(out: &str) -> Result<(), String> {
    match failure("insert", out) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// What a seeder broadcast answered: `result=-1` (`RESULT_OK`) and data of `{"inserted":N}` or a
/// message's `content://sms/N`.
pub fn broadcast_result(out: &str) -> Result<Seeded, String> {
    let outcome = parse_output(Kind::Broadcast, out)?;
    if outcome.result != Some(-1) {
        return Err(format!("the seeder answered result={:?}, not -1", outcome.result));
    }
    let data = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("Broadcast completed:"))
        .and_then(|rest| rest.split_once("data=\"").and_then(|(_, d)| d.strip_suffix('"')))
        .ok_or("the seeder answered with no data")?;
    if data.starts_with("content://") {
        return Ok(Seeded::Uri(data.to_owned()));
    }
    serde_json::from_str::<Value>(data)
        .ok()
        .and_then(|v| v.get("inserted").and_then(Value::as_u64))
        .map(Seeded::Inserted)
        .ok_or_else(|| format!("the seeder's data isn't a count or a URI: {data}"))
}

/// The command that lists who holds the default SMS role; read it with [`holds_sms_role`].
pub fn sms_role_argv() -> Vec<String> {
    ["cmd", "role", "get-role-holders", "--user", "0", "android.app.role.SMS"].map(str::to_owned).to_vec()
}

/// Whether the seeder holds the SMS role, from `cmd role get-role-holders`.
pub fn holds_sms_role(out: &str) -> bool {
    out.lines().any(|l| l.trim() == SEEDER_PACKAGE)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const CONTACTS: &str = include_str!("../testdata/content-seed/query-raw-contacts.txt");
    const CALLS: &str = include_str!("../testdata/content-seed/query-call-log.txt");
    const NO_CALLS: &str = include_str!("../testdata/content-seed/query-call-log-empty.txt");
    const SMS_ROWS: &str = include_str!("../testdata/content-seed/query-sms-inbox.txt");
    const ACCOUNT: &str = include_str!("../testdata/content-seed/broadcast-account-result.txt");
    const SMS: &str = include_str!("../testdata/content-seed/broadcast-sms-result.txt");
    const BINDING: &str = include_str!("../testdata/content-seed/insert-colon-binding-error.txt");
    const ROLE: &str = include_str!("../testdata/content-seed/sms-role-holders.txt");

    fn plan() -> Plan {
        Plan::parse(&json!({
            "contacts": [{"name": "Ada Lovelace", "phone": "+15551230100"}],
            "call_log": [{"number": "+15551230200", "type": 3, "date_ms": 1760000000000i64}],
            "sms_inbox": [{"address": "+15551230001", "body": "Your code is 123456", "date_ms": 1760000000000i64}],
        }))
        .unwrap()
    }

    #[test]
    fn content_seed_plan_builds_argv_and_extras() {
        let steps = plan().steps();
        assert_eq!(steps.len(), 3);
        let Step::Broadcast(contacts) = &steps[0] else { panic!("{:?}", steps[0]) };
        assert_eq!(
            contacts.argv(),
            [
                "am",
                "broadcast",
                "-a",
                SEED_ACTION,
                "-n",
                SEED_COMPONENT,
                "--es",
                "op",
                "contacts",
                "--es",
                "account",
                NAMESPACE,
                "--es",
                "records",
                r#"[{"email":null,"name":"Ada Lovelace","phone":"+15551230100"}]"#,
            ]
        );
        let Step::Content(call) = &steps[1] else { panic!("{:?}", steps[1]) };
        assert_eq!(
            call.argv(),
            [
                "content",
                "insert",
                "--uri",
                "content://call_log/calls",
                "--bind",
                "number:s:+15551230200",
                "--bind",
                "type:i:3",
                "--bind",
                "subscription_component_name:s:automobile.ns1",
                "--bind",
                "date:l:1760000000000",
            ]
        );
        let Step::Broadcast(sms) = &steps[2] else { panic!("{:?}", steps[2]) };
        let words = sms.argv();
        assert_eq!(&words[..6], ["am", "broadcast", "-a", SEED_ACTION, "-n", SEED_COMPONENT]);
        assert!(words.contains(&"sms".to_owned()));
        assert!(words.last().unwrap().contains(r#""body":"Your code is 123456""#));
    }

    #[test]
    fn content_seed_colon_number_goes_to_the_seeder() {
        let p = Plan::parse(&json!({"call_log": [{"number": "sip:ada@example.com", "type": 1}]})).unwrap();
        assert!(matches!(&p.steps()[0], Step::Broadcast(i) if i.argv().contains(&"call_log".to_owned())));
    }

    #[test]
    fn content_seed_refuses_bad_input_naming_the_field() {
        let err = |p: Value| Plan::parse(&p).unwrap_err();
        assert!(err(json!({"call_log": [{"type": 1}]})).contains("call_log[0].number is required"));
        assert!(err(json!({"call_log": [{"number": "1", "type": 8}]})).contains("call_log[0].type must be 1..7"));
        assert!(err(json!({"call_log": [{"number": "1", "type": 0}]})).contains("call_log[0].type"));
        assert!(err(json!({"call_log": [{"number": "1"}]})).contains("call_log[0].type is required"));
        assert!(err(json!({"contacts": [{"phone": "1"}]})).contains("contacts[0].name is required"));
        assert!(err(json!({"sms_inbox": [{"address": "1", "body": ""}]})).contains("sms_inbox[0].body"));
        assert!(err(json!({"sms_inbox": [{"address": "1", "body": "x", "read": 1}]})).contains("sms_inbox[0].read"));
        assert!(err(json!({"sms_inbox": [{"address": "1", "body": "x", "date_ms": -1}]})).contains("sms_inbox[0].date_ms"));
        assert!(err(json!({"contacts": [{"name": "a", "nick": "b"}]})).contains("contacts[0].nick"));
        assert!(err(json!({"calls": []})).contains("calls"));
        let many: Vec<Value> = (0..=MAX_RECORDS).map(|_| json!({"name": "a"})).collect();
        assert!(err(json!({"contacts": many})).contains("contacts has 101 records"));
        let full: Vec<Value> = (0..MAX_RECORDS).map(|_| json!({"name": "a"})).collect();
        assert_eq!(Plan::parse(&json!({"contacts": full})).unwrap().contacts.len(), MAX_RECORDS);
    }

    #[test]
    fn content_seed_reads_back_the_captures() {
        let rows = read_rows(&contacts_query(), CONTACTS).unwrap();
        assert_eq!(rows, [json!({"_id": "2", "account_name": NAMESPACE, "account_type": NAMESPACE})]);
        let rows = read_rows(&call_log_query(), CALLS).unwrap();
        assert_eq!(rows, [json!({"_id": "2", "number": "+15551230200", "type": "3", "subscription_component_name": NAMESPACE})]);
        assert!(read_rows(&call_log_query(), NO_CALLS).unwrap().is_empty());
        let rows = read_rows(&sms_inbox_query(), SMS_ROWS).unwrap();
        assert_eq!(rows[0]["body"], "Your code is 123456");
        assert_eq!(rows[0]["read"], "0");
    }

    #[test]
    fn content_seed_reads_broadcast_results() {
        assert_eq!(broadcast_result(ACCOUNT), Ok(Seeded::Inserted(1)));
        assert_eq!(broadcast_result(SMS), Ok(Seeded::Uri("content://sms/2".into())));
        assert!(broadcast_result("Broadcast completed: result=0").is_err());
        assert!(broadcast_result("Broadcast completed: result=-1").is_err());
        assert!(broadcast_result("Error: not found").is_err());
    }

    #[test]
    fn content_seed_binding_error_is_a_failure() {
        assert!(insert_result(BINDING).unwrap_err().starts_with("usage:"));
        assert_eq!(insert_result(""), Ok(()));
    }

    #[test]
    fn content_seed_cleanup_and_role() {
        let steps = cleanup();
        let Step::Content(c) = &steps[0] else { panic!() };
        assert_eq!(c.argv(), ["content", "delete", "--uri", RAW_CONTACTS, "--where", "account_name='automobile.ns1'"]);
        assert_eq!(steps.len(), 3);
        assert!(holds_sms_role(ROLE));
        assert!(!holds_sms_role("com.google.android.apps.messaging\n"));
        assert_eq!(sms_role_argv().last().unwrap(), "android.app.role.SMS");
    }
}
