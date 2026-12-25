//! The content seed plan (#2512): `{contacts?, calendar?, call_log?, sms_inbox?}` checked and turned
//! into provider requests ([`crate::content_provider`]) and, for what those can't carry, root scripts.
//! `sim-api`'s `content_seed` runs them. Pure.
//!
//! Every row carries its namespace's tag (`simee.<namespace>`) where its table has room for one and no
//! app shows it: a raw contact's `sourceid`, a call's `subscription_component_name`, a calendar's
//! `account_name`, a message's `service_center`. Reset is a delete by that tag. Measured on API 36:
//! - shell may write contacts, calls and calendars; a message from anyone but the default SMS app is
//!   dropped without a word, unless root writes it.
//! - `content insert` splits a bound value on every `:`, so text holding one goes in by the agent, or
//!   for a message by an UPDATE of the provider's own database.
//! - a photo is a blob, which neither carries: its row goes in empty and the blob by the same way.

use serde_json::{Map, Value};

use crate::content_provider::{Action, Request, Typed};

/// The most records in one section.
pub const MAX_RECORDS: usize = 100;
/// The largest contact photo.
pub const MAX_PHOTO_BYTES: usize = 512 * 1024;

const RAW_CONTACTS: &str = "content://com.android.contacts/raw_contacts";
const DATA: &str = "content://com.android.contacts/data";
const CALLS: &str = "content://call_log/calls";
const CALENDARS: &str = "content://com.android.calendar/calendars";
const EVENTS: &str = "content://com.android.calendar/events";
const SMS: &str = "content://sms";
const CONTACTS_DB: &str = "/data/data/com.android.providers.contacts/databases/contacts2.db";
const SMS_DB: &str = "/data/data/com.android.providers.telephony/databases/mmssms.db";
/// Where a photo waits for its row.
const PHOTO_FILE: &str = "/data/local/tmp/simee-seed-photo";

/// What can be seeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Contacts,
    Calendar,
    CallLog,
    SmsInbox,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Contacts, Kind::Calendar, Kind::CallLog, Kind::SmsInbox];

    /// Its parameter, and its name in the answer.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Contacts => "contacts",
            Kind::Calendar => "calendar",
            Kind::CallLog => "call_log",
            Kind::SmsInbox => "sms_inbox",
        }
    }

    /// Whether only root can write it.
    pub fn needs_root(self) -> bool {
        self == Kind::SmsInbox
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub name: String,
    pub phones: Vec<String>,
    pub emails: Vec<String>,
    /// A PNG or JPEG on the host.
    pub photo_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
    pub location: Option<String>,
    /// The calendar it goes in, made when missing.
    pub calendar: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub number: String,
    /// `CallLog.Calls.TYPE`: 1 incoming, 2 outgoing, 3 missed.
    pub call_type: u8,
    pub date_ms: i64,
    pub duration_s: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sms {
    pub address: String,
    pub body: String,
    pub date_ms: i64,
    pub read: bool,
}

/// A checked seed plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub namespace: String,
    /// What to empty first: the sections given, or all of them when none was.
    pub reset: Vec<Kind>,
    pub contacts: Vec<Contact>,
    pub calendar: Vec<Event>,
    pub call_log: Vec<Call>,
    pub sms_inbox: Vec<Sms>,
}

fn field<'a>(rec: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    rec.get(key).filter(|v| !v.is_null())
}

fn text(v: &Value, at: &str) -> Result<String, String> {
    match v {
        Value::String(s) if s.trim().is_empty() => Err(format!("{at} can't be empty")),
        Value::String(s) if s.chars().any(|c| c.is_control() && c != '\n') => Err(format!("{at} can't contain control characters")),
        Value::String(s) => Ok(s.clone()),
        other => Err(format!("{at} is a string, not {other}")),
    }
}

/// One section's record, and where it is (`call_log[0]`) for an error.
struct Record<'a> {
    at: String,
    fields: &'a Map<String, Value>,
}

impl Record<'_> {
    fn optional(&self, key: &str) -> Result<Option<String>, String> {
        field(self.fields, key).map(|v| text(v, &format!("{}.{key}", self.at))).transpose()
    }

    fn required(&self, key: &str) -> Result<String, String> {
        self.optional(key)?.ok_or_else(|| format!("{}.{key} is required", self.at))
    }

    fn list(&self, key: &str) -> Result<Vec<String>, String> {
        let at = format!("{}.{key}", self.at);
        match field(self.fields, key) {
            None => Ok(Vec::new()),
            Some(Value::Array(a)) => a.iter().map(|v| text(v, &at)).collect(),
            Some(other) => Err(format!("{at} is a list of strings, not {other}")),
        }
    }

    fn flag(&self, key: &str) -> Result<bool, String> {
        match field(self.fields, key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(format!("{}.{key} is true or false, not {other}", self.at)),
        }
    }

    /// Epoch milliseconds, given as such or as ISO 8601.
    fn date(&self, key: &str) -> Result<i64, String> {
        let at = format!("{}.{key}", self.at);
        let bad = |v: &Value| format!("{at} is epoch milliseconds or an ISO 8601 time (2026-12-24T09:00:00Z), not {v}");
        match field(self.fields, key) {
            None => Err(format!("{at} is required")),
            Some(v @ Value::String(s)) => crate::route::iso8601_s(s).map(|s| (s * 1000.0).round() as i64).ok_or_else(|| bad(v)),
            Some(v) => v.as_i64().filter(|n| *n >= 0).ok_or_else(|| bad(v)),
        }
    }
}

fn records<'a>(p: &'a Value, kind: Kind, keys: &[&str]) -> Result<Vec<Record<'a>>, String> {
    let key = kind.name();
    let list = match p.get(key) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(other) => return Err(format!("`{key}` is a list of records, not {other}")),
    };
    if list.len() > MAX_RECORDS {
        return Err(format!("`{key}` has {} records; at most {MAX_RECORDS}", list.len()));
    }
    let record = |(i, r): (usize, &'a Value)| {
        let at = format!("{key}[{i}]");
        let fields = r.as_object().ok_or_else(|| format!("{at} is an object, not {r}"))?;
        match fields.keys().find(|k| !keys.contains(&k.as_str())) {
            Some(k) => Err(format!("{at}.{k} isn't a field ({})", keys.join(", "))),
            None => Ok(Record { at, fields }),
        }
    };
    list.iter().enumerate().map(record).collect()
}

impl Plan {
    /// Checks the parameters; an error names the field (`call_log[0].type`).
    pub fn parse(p: &Value) -> Result<Plan, String> {
        let namespace = match p.get("namespace") {
            None | Some(Value::Null) => "seed",
            Some(Value::String(s))
                if (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
            {
                s
            }
            Some(other) => return Err(format!("`namespace` is 1 to 32 letters, digits, `_` or `-`, not {other}")),
        };
        let contact = |r: &Record<'_>| {
            Ok(Contact {
                name: r.required("name")?,
                phones: r.list("phones")?,
                emails: r.list("emails")?,
                photo_path: r.optional("photo_path")?,
            })
        };
        let event = |r: &Record<'_>| {
            let e = Event {
                title: r.required("title")?,
                start_ms: r.date("start")?,
                end_ms: r.date("end")?,
                all_day: r.flag("all_day")?,
                location: r.optional("location")?,
                calendar: r.optional("calendar")?.unwrap_or_else(|| namespace.to_owned()),
            };
            if e.end_ms <= e.start_ms {
                return Err(format!("{}.end is not after its start", r.at));
            }
            if e.all_day && [e.start_ms, e.end_ms].iter().any(|t| t % 86_400_000 != 0) {
                return Err(format!("{}: an all-day event starts and ends (exclusive) at midnight UTC", r.at));
            }
            Ok(e)
        };
        let call = |r: &Record<'_>| {
            let call_type = match field(r.fields, "type").and_then(Value::as_str) {
                Some("incoming") => 1,
                Some("outgoing") => 2,
                Some("missed") => 3,
                _ => return Err(format!("{}.type is incoming, outgoing or missed", r.at)),
            };
            let duration_s = match field(r.fields, "duration_s") {
                None => 0,
                Some(v) => v
                    .as_i64()
                    .filter(|n| (0..=i64::from(i32::MAX)).contains(n))
                    .ok_or_else(|| format!("{}.duration_s is a number of seconds, not {v}", r.at))?,
            };
            Ok(Call { number: r.required("number")?, call_type, date_ms: r.date("date")?, duration_s })
        };
        let sms = |r: &Record<'_>| {
            Ok(Sms { address: r.required("address")?, body: r.required("body")?, date_ms: r.date("date")?, read: r.flag("read")? })
        };
        let given = |k: &Kind| p.get(k.name()).is_some_and(|v| !v.is_null());
        let reset = match p.get("reset") {
            None | Some(Value::Null | Value::Bool(false)) => Vec::new(),
            Some(Value::Bool(true)) if Kind::ALL.iter().any(given) => Kind::ALL.into_iter().filter(given).collect(),
            Some(Value::Bool(true)) => Kind::ALL.to_vec(),
            Some(other) => return Err(format!("`reset` is true or false, not {other}")),
        };
        let plan = Plan {
            namespace: namespace.to_owned(),
            contacts: records(p, Kind::Contacts, &["name", "phones", "emails", "photo_path"])?
                .iter()
                .map(contact)
                .collect::<Result<_, String>>()?,
            calendar: records(p, Kind::Calendar, &["title", "start", "end", "all_day", "location", "calendar"])?
                .iter()
                .map(event)
                .collect::<Result<_, String>>()?,
            call_log: records(p, Kind::CallLog, &["number", "type", "date", "duration_s"])?
                .iter()
                .map(call)
                .collect::<Result<_, String>>()?,
            sms_inbox: records(p, Kind::SmsInbox, &["address", "body", "date", "read"])?.iter().map(sms).collect::<Result<_, String>>()?,
            reset,
        };
        if plan.reset.is_empty() && Kind::ALL.iter().all(|k| plan.count(*k) == 0) {
            return Err(
                "nothing to seed: give `contacts`, `calendar`, `call_log` or `sms_inbox` records, or `reset` to remove them".to_owned()
            );
        }
        Ok(plan)
    }

    pub fn tag(&self) -> String {
        format!("simee.{}", self.namespace)
    }

    /// How many records of `kind` go in.
    pub fn count(&self, kind: Kind) -> usize {
        match kind {
            Kind::Contacts => self.contacts.len(),
            Kind::Calendar => self.calendar.len(),
            Kind::CallLog => self.call_log.len(),
            Kind::SmsInbox => self.sms_inbox.len(),
        }
    }

    /// Why the plan can't be done without root, if it can't.
    pub fn needs_root(&self) -> Option<&'static str> {
        if !self.sms_inbox.is_empty() {
            Some("only root can add messages past the default SMS app")
        } else if self.contacts.iter().any(|c| c.photo_path.is_some()) {
            Some("a contact's photo is written as root")
        } else {
            None
        }
    }

    /// The first text a `content insert` command can't carry, by where it is. A message's is no trouble:
    /// see [`Plan::sms_text_script`].
    pub fn colon(&self) -> Option<String> {
        let contacts = self.contacts.iter().enumerate().flat_map(|(i, c)| {
            let texts = std::iter::once(&c.name).chain(&c.phones).chain(&c.emails);
            texts.map(move |t| (format!("contacts[{i}]"), t))
        });
        let events = self.calendar.iter().enumerate().flat_map(|(i, e)| {
            [Some(&e.title), e.location.as_ref(), Some(&e.calendar)].into_iter().flatten().map(move |t| (format!("calendar[{i}]"), t))
        });
        let calls = self.call_log.iter().enumerate().map(|(i, c)| (format!("call_log[{i}]"), &c.number));
        contacts.chain(events).chain(calls).find(|(_, t)| t.contains(':')).map(|(at, _)| at)
    }

    // ---- Requests ---------------------------------------------------------------------------

    /// Lists the tagged rows of `kind`, newest first.
    pub fn rows(&self, kind: Kind) -> Request {
        let (uri, selection) = match kind {
            Kind::Contacts => (RAW_CONTACTS, format!("sourceid='{}' AND deleted=0", self.tag())),
            Kind::Calendar => (EVENTS, format!("account_name='{}'", self.tag())),
            Kind::CallLog => (CALLS, format!("subscription_component_name='{}'", self.tag())),
            Kind::SmsInbox => (SMS, format!("service_center='{}'", self.tag())),
        };
        query(uri, &["_id"], selection)
    }

    /// Removes the tagged rows of `kind` (a calendar takes its events with it).
    pub fn remove(&self, kind: Kind) -> Request {
        let (uri, column) = match kind {
            Kind::Contacts => (format!("{RAW_CONTACTS}?caller_is_syncadapter=true"), "sourceid"),
            Kind::Calendar => (self.calendars_uri(), "account_name"),
            Kind::CallLog => (CALLS.to_owned(), "subscription_component_name"),
            Kind::SmsInbox => (SMS.to_owned(), "service_center"),
        };
        Request { uri, user: None, action: Action::Delete { selection: Some(format!("{column}='{}'", self.tag())) } }
    }

    fn calendars_uri(&self) -> String {
        format!("{CALENDARS}?caller_is_syncadapter=true&account_name={}&account_type=LOCAL", self.tag())
    }

    pub fn raw_contact(&self) -> Request {
        insert(RAW_CONTACTS, vec![("account_name", Typed::Null), ("account_type", Typed::Null), ("sourceid", Typed::Str(self.tag()))])
    }

    /// The tag's calendars, by name.
    pub fn calendars(&self) -> Request {
        query(CALENDARS, &["_id", "name"], format!("account_name='{}'", self.tag()))
    }

    pub fn new_calendar(&self, name: &str) -> Request {
        let s = |v: &str| Typed::Str(v.to_owned());
        insert(
            &self.calendars_uri(),
            vec![
                ("account_name", Typed::Str(self.tag())),
                ("account_type", s("LOCAL")),
                ("ownerAccount", Typed::Str(self.tag())),
                ("name", s(name)),
                ("calendar_displayName", s(name)),
                ("calendar_color", Typed::Int(0xff)),
                // CAL_ACCESS_OWNER.
                ("calendar_access_level", Typed::Int(700)),
                ("sync_events", Typed::Int(1)),
                ("visible", Typed::Int(1)),
            ],
        )
    }

    pub fn call(&self, c: &Call) -> Request {
        insert(
            CALLS,
            vec![
                ("number", Typed::Str(c.number.clone())),
                ("type", Typed::Int(c.call_type.into())),
                ("date", Typed::Long(c.date_ms)),
                ("duration", Typed::Long(c.duration_s)),
                ("new", Typed::Int(1)),
                ("subscription_component_name", Typed::Str(self.tag())),
            ],
        )
    }

    /// `m` as the `n`th message, to run as root: with [`Plan::sms_text_script`] after it when a text
    /// holds a `:`.
    pub fn sms(&self, m: &Sms, n: usize) -> Request {
        let text = |t: &str| Typed::Str(if t.contains(':') { self.stand_in(n) } else { t.to_owned() });
        insert(
            &format!("{SMS}/inbox"),
            vec![
                ("address", text(&m.address)),
                ("body", text(&m.body)),
                ("date", Typed::Long(m.date_ms)),
                ("read", Typed::Int(m.read.into())),
                ("seen", Typed::Int(m.read.into())),
                ("service_center", Typed::Str(self.tag())),
            ],
        )
    }

    fn stand_in(&self, n: usize) -> String {
        format!("{}#{n}", self.tag())
    }

    /// Puts `m`'s own texts where [`Plan::sms`] left a stand-in; `None` when it left none.
    pub fn sms_text_script(&self, m: &Sms, n: usize) -> Option<String> {
        let set: Vec<String> = [("address", &m.address), ("body", &m.body)]
            .into_iter()
            .filter(|(_, t)| t.contains(':'))
            .map(|(column, t)| format!("UPDATE sms SET {column}={} WHERE {column}={};", sql(t), sql(&self.stand_in(n))))
            .collect();
        (!set.is_empty()).then(|| sqlite(SMS_DB, &set.join(" ")))
    }
}

/// A contact's rows: its name, phones, emails and an empty photo row, for the raw contact `id`.
pub fn contact_rows(c: &Contact, id: i64) -> Vec<Request> {
    let row = |mime: &str, more: Vec<(&str, Typed)>| {
        let mut values = vec![("raw_contact_id", Typed::Long(id)), ("mimetype", Typed::Str(format!("vnd.android.cursor.item/{mime}")))];
        values.extend(more);
        insert(DATA, values)
    };
    let data = |v: &str| ("data1", Typed::Str(v.to_owned()));
    let mut rows = vec![row("name", vec![data(&c.name)])];
    // 2 is a mobile phone, 1 a home address.
    rows.extend(c.phones.iter().map(|p| row("phone_v2", vec![data(p), ("data2", Typed::Int(2))])));
    rows.extend(c.emails.iter().map(|e| row("email_v2", vec![data(e), ("data2", Typed::Int(1))])));
    rows.extend(c.photo_path.iter().map(|_| row("photo", Vec::new())));
    rows
}

pub fn event(e: &Event, calendar: i64) -> Request {
    let mut values = vec![
        ("calendar_id", Typed::Long(calendar)),
        ("title", Typed::Str(e.title.clone())),
        ("dtstart", Typed::Long(e.start_ms)),
        ("dtend", Typed::Long(e.end_ms)),
        ("allDay", Typed::Int(e.all_day.into())),
        ("eventTimezone", Typed::Str("UTC".to_owned())),
    ];
    values.extend(e.location.iter().map(|l| ("eventLocation", Typed::Str(l.clone()))));
    insert(EVENTS, values)
}

/// The photo row of the raw contact `id`, once its photo is in.
pub fn photo_row(id: i64) -> Request {
    let selection = format!("raw_contact_id={id} AND mimetype='vnd.android.cursor.item/photo' AND photo_id>0");
    query(DATA, &["_id"], selection)
}

/// The scripts that put `photo` in the raw contact `id`'s empty photo row and show it: the bytes in
/// pieces (one argument holds 128 KB), then the row. Run as root.
pub fn photo_scripts(photo: &[u8], id: i64) -> Vec<String> {
    let hex = |b: &[u8]| b.iter().fold(String::with_capacity(b.len() * 2), |s, x| s + &format!("{x:02x}"));
    let mut scripts: Vec<String> = photo
        .chunks(32 * 1024)
        .enumerate()
        .map(|(i, piece)| format!("printf %s {} | xxd -r -p {} {PHOTO_FILE}", hex(piece), if i == 0 { ">" } else { ">>" }))
        .collect();
    let row = format!("raw_contact_id={id} AND mimetype_id=(SELECT _id FROM mimetypes WHERE mimetype='vnd.android.cursor.item/photo')");
    let update = sqlite(
        CONTACTS_DB,
        &format!(
            "UPDATE data SET data15=readfile('{PHOTO_FILE}') WHERE {row}; UPDATE contacts SET photo_id=(SELECT _id FROM data WHERE {row}) \
             WHERE _id=(SELECT contact_id FROM raw_contacts WHERE _id={id});"
        ),
    );
    scripts.push(format!("{update}; r=$?; rm -f {PHOTO_FILE}; exit $r"));
    scripts
}

/// Whether `bytes` is a photo contacts take: a PNG or JPEG of at most [`MAX_PHOTO_BYTES`].
pub fn check_photo(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_PHOTO_BYTES {
        return Err(format!("it is {} KB; a contact's photo is at most {} KB", bytes.len() / 1024, MAX_PHOTO_BYTES / 1024));
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok(());
    }
    Err("it isn't a PNG or JPEG".to_owned())
}

fn insert(uri: &str, values: Vec<(&str, Typed)>) -> Request {
    let values = values.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    Request { uri: uri.to_owned(), user: None, action: Action::Insert { values } }
}

fn query(uri: &str, projection: &[&str], selection: String) -> Request {
    let projection = projection.iter().map(|c| (*c).to_owned()).collect();
    let action = Action::Query { projection, selection: Some(selection), sort: Some("_id DESC".to_owned()) };
    Request { uri: uri.to_owned(), user: None, action }
}

/// `s` as an SQL string.
fn sql(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The shell command that runs `statements` on a provider's database, waiting for its lock.
fn sqlite(db: &str, statements: &str) -> String {
    format!("sqlite3 -cmd '.timeout 5000' {db} {}", crate::intent::quote(statements))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn plan(p: Value) -> Plan {
        Plan::parse(&p).unwrap()
    }

    #[test]
    fn a_plan_is_checked_and_an_error_names_the_field() {
        let p = plan(json!({"namespace": "t1", "contacts": [{"name": "Ada", "phones": ["555"], "emails": ["a@b.test"]}],
            "calendar": [{"title": "Standup", "start": "2026-12-24T09:00:00Z", "end": 1_798_200_000_000_i64}],
            "call_log": [{"number": "555", "type": "missed", "date": 5}], "sms_inbox": [{"address": "555", "body": "hi", "date": 6, "read": true}]}));
        assert_eq!((p.tag().as_str(), p.calendar[0].start_ms, p.calendar[0].calendar.as_str()), ("simee.t1", 1_798_102_800_000, "t1"));
        assert_eq!((p.call_log[0].call_type, p.sms_inbox[0].read, p.reset.len()), (3, true, 0));
        for (bad, says) in [
            (json!({}), "give `contacts`"),
            (json!({"namespace": "a b", "reset": true}), "`namespace`"),
            (json!({"contacts": [{"name": " "}]}), "contacts[0].name can't be empty"),
            (json!({"contacts": [{"name": "A", "phone": "5"}]}), "contacts[0].phone isn't a field"),
            (json!({"call_log": [{"number": "5", "type": "lost", "date": 1}]}), "call_log[0].type"),
            (json!({"call_log": [{"number": "5", "type": "missed", "date": "noon"}]}), "call_log[0].date"),
            (json!({"calendar": [{"title": "A", "start": 5, "end": 5}]}), "calendar[0].end"),
            (json!({"calendar": [{"title": "A", "start": 5, "end": 86_400_000, "all_day": true}]}), "midnight UTC"),
            (json!({"sms_inbox": [{"address": "5", "date": 1}]}), "sms_inbox[0].body is required"),
        ] {
            let e = Plan::parse(&bad).expect_err("refused");
            assert!(e.contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn reset_takes_the_sections_given_or_all() {
        assert_eq!(plan(json!({"reset": true})).reset, Kind::ALL);
        let one = plan(json!({"reset": true, "call_log": []}));
        assert_eq!(one.reset, [Kind::CallLog]);
        assert_eq!(
            one.remove(Kind::CallLog).argv().join(" "),
            "content delete --uri content://call_log/calls --where subscription_component_name='simee.seed'"
        );
    }

    #[test]
    fn text_with_a_colon_is_found_and_a_message_s_goes_in_by_sql() {
        let p = plan(json!({"sms_inbox": [{"address": "555", "body": "it's 10:30", "date": 6}]}));
        assert_eq!(p.colon(), None);
        assert!(p.sms(&p.sms_inbox[0], 0).argv().contains(&"body:s:simee.seed#0".to_owned()));
        let script = p.sms_text_script(&p.sms_inbox[0], 0).unwrap();
        assert!(script.contains("mmssms.db") && !script.contains("address="), "{script}");
        assert!(p.sms_text_script(&Sms { body: "plain".into(), ..p.sms_inbox[0].clone() }, 0).is_none());
        let p = plan(json!({"contacts": [{"name": "A"}, {"name": "B: C"}]}));
        assert_eq!(p.colon().as_deref(), Some("contacts[1]"));
    }

    #[test]
    fn a_photo_is_checked_and_sent_in_pieces() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        assert_eq!(check_photo(&png), Ok(()));
        assert!(check_photo(b"GIF89a").is_err());
        png.resize(40 * 1024, 7);
        let scripts = photo_scripts(&png, 4);
        assert_eq!(scripts.len(), 3);
        assert!(scripts[0].starts_with("printf %s 89504e47") && scripts[0].contains(" > ") && scripts[1].contains(" >> "));
        assert!(scripts[2].contains("raw_contact_id=4") && scripts[2].contains("rm -f"), "{}", scripts[2]);
        png.resize(MAX_PHOTO_BYTES + 1, 7);
        assert!(check_photo(&png).is_err());
    }
}
