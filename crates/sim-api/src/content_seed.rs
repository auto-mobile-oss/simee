//! `seed` on Android (#2512): made-up contacts, calendar events, calls and received messages in the
//! device's own providers, tagged by namespace so `reset` removes only what `seed` put there. The plan
//! and its requests are `sim_core::content_seed`'s.
//!
//! Two backends (#2428) for the provider calls: stock is the guest's `content` command over adb, native
//! simee's guest agent (API 30+), which also carries text with a `:`. Both write a message and a contact's
//! photo as root over adb: Android lets no one else.

use std::cell::OnceCell;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::content_provider::{self as cp, Request};
use sim_core::content_seed::{self as seed, Kind, Plan};
use sim_core::intent::quote;

use crate::android_content::{Agent, Guest};

/// Provider calls, each one the shell user's.
trait Provider {
    fn request(&self, req: &Request) -> Result<Value, String>;
}

struct Stock<'a, G>(&'a G);

impl<G: Guest> Provider for Stock<'_, G> {
    fn request(&self, req: &Request) -> Result<Value, String> {
        crate::android_content::run(self.0, req)
    }
}

struct Native<A>(A);

impl<A: Agent> Provider for Native<A> {
    /// Its own words for a refusal: `android_content::run_native`'s would let `auto` start over on stock
    /// with half the plan in.
    fn request(&self, req: &Request) -> Result<Value, String> {
        let reply = self.0.request(&req.agent_request()).and_then(|r| cp::agent_json(req, &r));
        reply.map_err(|e| format!("{}: {e}", req.agent_call()))
    }
}

/// What a seed needs of a device: a provider, a shell, and the words before root's commands.
struct Seeder<'a, P, G> {
    provider: P,
    guest: &'a G,
    prefix: &'a dyn Fn() -> Result<Vec<String>, String>,
    root: OnceCell<String>,
}

impl<P: Provider, G: Guest> Seeder<'_, P, G> {
    /// Runs `line` as root.
    fn root(&self, line: &str) -> Result<String, String> {
        let prefix = match self.root.get() {
            Some(p) => p,
            None => {
                let words = (self.prefix)()?;
                self.root.get_or_init(|| words.iter().map(|w| format!("{w} ")).collect())
            }
        };
        let (ok, out) = self.guest.shell(&format!("{prefix}sh -c {}", quote(line)))?;
        if ok { Ok(out) } else { Err(out.trim().to_owned()) }
    }

    /// `req` by whoever may make it for `kind`.
    fn ask(&self, kind: Kind, req: &Request) -> Result<Value, String> {
        if !kind.needs_root() {
            return self.provider.request(req);
        }
        let line = req.argv().iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
        let out = self.root(&line)?;
        match cp::failure(req.action_name(), &out) {
            Some(why) => Err(why),
            None if req.action_name() == "query" => Ok(cp::query_json(&out, req.columns())),
            None => Ok(Value::Null),
        }
    }

    /// The tagged rows of `kind`, newest first.
    fn rows(&self, plan: &Plan, kind: Kind) -> Result<Vec<i64>, String> {
        Ok(ids(&self.ask(kind, &plan.rows(kind))?))
    }

    fn contact(&self, plan: &Plan, c: &seed::Contact, photo: Option<&[u8]>) -> Result<(), String> {
        let before = self.rows(plan, Kind::Contacts)?.first().copied();
        self.provider.request(&plan.raw_contact())?;
        let id = self.rows(plan, Kind::Contacts)?.first().copied().filter(|id| Some(*id) != before);
        let id = id.ok_or("the provider took a contact and doesn't list it")?;
        for row in seed::contact_rows(c, id) {
            self.provider.request(&row)?;
        }
        let Some(photo) = photo else { return Ok(()) };
        for script in seed::photo_scripts(photo, id) {
            self.root(&script).map_err(|e| format!("writing the photo: {e}"))?;
        }
        if ids(&self.provider.request(&seed::photo_row(id))?).is_empty() {
            return Err("the photo was written and the contact doesn't show it".to_owned());
        }
        Ok(())
    }

    fn event(&self, plan: &Plan, e: &seed::Event) -> Result<(), String> {
        let find = || -> Result<Option<i64>, String> {
            let listed = self.provider.request(&plan.calendars())?;
            let rows = listed["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
            Ok(rows.iter().find(|r| r["name"] == e.calendar.as_str()).and_then(id))
        };
        let calendar = match find()? {
            Some(id) => id,
            None => {
                self.provider.request(&plan.new_calendar(&e.calendar))?;
                find()?.ok_or("the provider took a calendar and doesn't list it")?
            }
        };
        self.provider.request(&seed::event(e, calendar)).map(drop)
    }

    fn sms(&self, plan: &Plan, m: &seed::Sms, n: usize) -> Result<(), String> {
        self.ask(Kind::SmsInbox, &plan.sms(m, n))?;
        plan.sms_text_script(m, n).map_or(Ok(()), |script| self.root(&script).map(drop))
    }

    /// Empties what the plan resets, then puts its records in, counting what the providers then list.
    fn run(&self, plan: &Plan, photos: &[Option<Vec<u8>>]) -> Result<Value, String> {
        let named = |kind: Kind| move |e: String| format!("{}: {e}", kind.name());
        // Before the first change: a plan that needs root shouldn't stop half way.
        if let Some(why) = plan.needs_root() {
            self.root("id").map_err(|e| format!("{why}: {e}"))?;
        }
        let (mut removed, mut notes) = (json!({}), Vec::new());
        for &kind in &plan.reset {
            let rows = match self.rows(plan, kind) {
                // Without root there is nothing of ours: it took root to put it there.
                Err(e) if kind.needs_root() && plan.sms_inbox.is_empty() => {
                    notes.push(format!("{} left as it was: {e}", kind.name()));
                    continue;
                }
                rows => rows.map_err(named(kind))?,
            };
            self.ask(kind, &plan.remove(kind)).map_err(named(kind))?;
            let left = self.rows(plan, kind).map_err(named(kind))?.len();
            if left > 0 {
                return Err(format!("{}: {left} of {} seeded rows are still there after the delete", kind.name(), rows.len()));
            }
            removed[kind.name()] = rows.len().into();
        }
        let mut inserted = json!({});
        for kind in Kind::ALL.into_iter().filter(|k| plan.count(*k) > 0) {
            let before = self.rows(plan, kind).map_err(named(kind))?.len();
            for n in 0..plan.count(kind) {
                match kind {
                    Kind::Contacts => self.contact(plan, &plan.contacts[n], photos.get(n).and_then(Option::as_deref)),
                    Kind::Calendar => self.event(plan, &plan.calendar[n]),
                    Kind::CallLog => self.provider.request(&plan.call(&plan.call_log[n])).map(drop),
                    Kind::SmsInbox => self.sms(plan, &plan.sms_inbox[n], n),
                }
                .map_err(|e| format!("{}[{n}]: {e} ({n} before it are in; `reset` removes them)", kind.name()))?;
            }
            let added = self.rows(plan, kind).map_err(named(kind))?.len().saturating_sub(before);
            if added != plan.count(kind) {
                return Err(format!("{}: {} were put in and the provider lists {added}", kind.name(), plan.count(kind)));
            }
            inserted[kind.name()] = added.into();
        }
        let mut answer = json!({"namespace": plan.namespace, "removed": removed, "inserted": inserted});
        if !notes.is_empty() {
            answer["notes"] = json!(notes);
        }
        Ok(answer)
    }
}

fn id(row: &Value) -> Option<i64> {
    row["_id"].as_str()?.parse().ok()
}

fn ids(listed: &Value) -> Vec<i64> {
    listed["rows"].as_array().into_iter().flatten().filter_map(id).collect()
}

/// The contacts' photos, read and checked before the device is touched.
fn photos(plan: &Plan) -> Result<Vec<Option<Vec<u8>>>, String> {
    let read = |(i, c): (usize, &seed::Contact)| {
        let Some(path) = &c.photo_path else { return Ok(None) };
        let at = |e: String| format!("contacts[{i}].photo_path `{path}`: {e}");
        if !std::path::Path::new(path).is_absolute() {
            return Err(at("not an absolute path (the server's working directory isn't the caller's)".to_owned()));
        }
        // Its size first: the whole file is read after.
        let size = std::fs::metadata(path).map_err(|e| at(e.to_string()))?;
        if !size.is_file() {
            return Err(at("not a file".to_owned()));
        }
        if size.len() > seed::MAX_PHOTO_BYTES as u64 {
            return Err(at(format!("it is {} KB; a contact's photo is at most {} KB", size.len() / 1024, seed::MAX_PHOTO_BYTES / 1024)));
        }
        let bytes = std::fs::read(path).map_err(|e| at(e.to_string()))?;
        seed::check_photo(&bytes).map_err(at)?;
        Ok(Some(bytes))
    };
    plan.contacts.iter().enumerate().map(read).collect()
}

/// What stock can't carry, before it is chosen.
fn stock_check(plan: &Plan) -> Result<(), String> {
    match plan.colon() {
        Some(at) => Err(format!("{at} has a `:`, which the guest's `content` command splits on; use the native backend (API 30+)")),
        None => Ok(()),
    }
}

/// The refusals the parameters alone earn.
pub(crate) fn early(p: &Value) -> Result<(), String> {
    Plan::parse(p).map(drop)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let plan = Plan::parse(p)?;
    let photos = photos(&plan)?;
    let seed = |adb: &sim_android::apps::Adb, native: bool| {
        let prefix = || adb.root_prefix();
        if native {
            let agent = crate::android_content::DeviceAgent { adb: d.adb(android)?, android };
            Seeder { provider: Native(agent), guest: adb, prefix: &prefix, root: OnceCell::new() }.run(&plan, &photos)
        } else {
            Seeder { provider: Stock(adb), guest: adb, prefix: &prefix, root: OnceCell::new() }.run(&plan, &photos)
        }
    };
    crate::backend::run(
        "seed",
        sim_core::platform::Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (
            |_: &mut ()| {
                sim_android::settings_agent::available(android)?;
                d.adb(android)
            },
            |_: &mut (), adb| seed(&adb, true),
        ),
        (
            |_: &mut ()| {
                stock_check(&plan)?;
                let adb = d.adb(android)?;
                adb.binary()?;
                Ok(adb)
            },
            |_: &mut (), adb| seed(&adb, false),
        ),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::cell::RefCell;

    /// Providers that keep rows: `(uri, tag, id, name)`.
    #[derive(Default)]
    struct Phone {
        rows: RefCell<Vec<(String, i64, String)>>,
        ran: RefCell<Vec<String>>,
        no_root: bool,
        drops_sms: bool,
    }

    impl Phone {
        fn table(uri: &str) -> String {
            uri.split('?').next().unwrap().trim_end_matches("/inbox").to_owned()
        }

        fn rows_of(&self, table: &str) -> Vec<(i64, String)> {
            self.rows.borrow().iter().rev().filter(|r| r.0 == table).map(|r| (r.1, r.2.clone())).collect()
        }

        fn insert(&self, uri: &str, name: &str) {
            let mut rows = self.rows.borrow_mut();
            let id = rows.len() as i64 + 1;
            rows.push((Self::table(uri), id, name.to_owned()));
        }

        fn delete(&self, uri: &str) {
            let table = Self::table(uri);
            // A calendar takes its events.
            let events = table.ends_with("/calendars");
            for r in self.rows.borrow_mut().iter_mut().filter(|r| r.0 == table || (events && r.0.ends_with("/events"))) {
                r.0 = String::new();
            }
        }
    }

    impl Guest for Phone {
        fn shell(&self, line: &str) -> Result<(bool, String), String> {
            self.ran.borrow_mut().push(line.to_owned());
            if line.contains("sqlite3") || line.contains("xxd") || line.ends_with("'id'") {
                return Ok((true, String::new()));
            }
            if self.no_root && line.starts_with("su 0") {
                return Ok((false, "su: not found".into()));
            }
            // The words, with whichever quoting is around them.
            let words: Vec<String> = line.split_whitespace().map(|w| w.replace(['\'', '\\'], "")).collect();
            let uri = &words[words.iter().position(|w| w == "--uri").unwrap() + 1];
            let verb = &words[words.iter().position(|w| w == "content").unwrap() + 1];
            Ok(match verb.as_str() {
                "insert" => {
                    if !(self.drops_sms && uri.starts_with("content://sms")) {
                        let name = words.iter().find_map(|w| w.strip_prefix("name:s:")).unwrap_or_default();
                        self.insert(uri, name);
                    }
                    (true, String::new())
                }
                "delete" => {
                    self.delete(uri);
                    (true, String::new())
                }
                _ => {
                    let rows = self.rows_of(&Self::table(uri));
                    let print = |(i, (id, name)): (usize, &(i64, String))| format!("Row: {i} _id={id}, name={name}\n");
                    let only = |(i, (id, _)): (usize, &(i64, String))| format!("Row: {i} _id={id}\n");
                    let named = uri.ends_with("/calendars");
                    let text: String = rows.iter().enumerate().map(|r| if named { print(r) } else { only(r) }).collect();
                    (true, if text.is_empty() { "No result found.\n".into() } else { text })
                }
            })
        }
    }

    fn seeded(phone: &Phone, p: &Value) -> Result<Value, String> {
        let plan = Plan::parse(p)?;
        let prefix = || if phone.no_root { Err("no root here".to_owned()) } else { Ok(vec!["su".to_owned(), "0".to_owned()]) };
        Seeder { provider: Stock(phone), guest: phone, prefix: &prefix, root: OnceCell::new() }.run(&plan, &photos(&plan)?)
    }

    fn everything() -> Value {
        json!({"reset": true, "contacts": [{"name": "Ada", "phones": ["555"]}, {"name": "Bob"}],
            "calendar": [{"title": "Standup", "start": 1000, "end": 2000, "calendar": "Work"}, {"title": "Lunch", "start": 3000, "end": 4000, "calendar": "Work"}],
            "call_log": [{"number": "555", "type": "missed", "date": 5}], "sms_inbox": [{"address": "555", "body": "at 10:30", "date": 6}]})
    }

    #[test]
    fn a_plan_is_put_in_counted_and_reset_before_it_goes_in_again() {
        let phone = Phone::default();
        let first = seeded(&phone, &everything()).unwrap();
        assert_eq!(first["inserted"], json!({"contacts": 2, "calendar": 2, "call_log": 1, "sms_inbox": 1}), "{first}");
        assert_eq!(first["removed"], json!({"contacts": 0, "calendar": 0, "call_log": 0, "sms_inbox": 0}));
        assert_eq!(phone.rows_of("content://com.android.calendar/calendars").len(), 1, "one calendar for both events");
        let ran = phone.ran.borrow().clone();
        assert!(ran.iter().any(|l| l.starts_with("su 0 sh -c ") && l.contains("content://sms/inbox")), "{ran:?}");
        assert!(ran.iter().any(|l| l.contains("mmssms.db") && l.contains("at 10:30")), "{ran:?}");
        let again = seeded(&phone, &everything()).unwrap();
        assert_eq!(again["removed"], first["inserted"]);
        let gone = seeded(&phone, &json!({"reset": true})).unwrap();
        assert_eq!((gone["removed"].clone(), gone["inserted"].clone()), (first["inserted"].clone(), json!({})));
    }

    #[test]
    fn without_root_messages_are_refused_before_anything_and_the_rest_works() {
        let phone = Phone { no_root: true, ..Phone::default() };
        let e = seeded(&phone, &everything()).expect_err("no root");
        assert!(e.contains("only root can add messages") && e.contains("no root here"), "{e}");
        assert!(phone.rows.borrow().is_empty());
        seeded(&phone, &json!({"call_log": [{"number": "5", "type": "outgoing", "date": 5}]})).unwrap();
        let reset = seeded(&phone, &json!({"reset": true})).unwrap();
        assert_eq!(reset["removed"]["call_log"], 1);
        assert!(reset["notes"][0].as_str().unwrap().starts_with("sms_inbox left as it was"), "{reset}");
    }

    #[test]
    fn a_provider_that_drops_a_row_without_a_word_is_an_error() {
        let phone = Phone { drops_sms: true, ..Phone::default() };
        let e = seeded(&phone, &json!({"sms_inbox": [{"address": "5", "body": "hi", "date": 6}]})).expect_err("dropped");
        assert_eq!(e, "sms_inbox: 1 were put in and the provider lists 0");
    }

    #[test]
    fn a_photo_is_checked_on_the_host() {
        let dir = std::env::temp_dir().join(format!("simee-seed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("a.gif");
        std::fs::write(&bad, b"GIF89a").unwrap();
        for (path, says) in [(bad.to_str().unwrap(), "PNG or JPEG"), ("a.png", "absolute path"), ("/nope/a.png", "contacts[0].photo_path")]
        {
            let e = seeded(&Phone::default(), &json!({"contacts": [{"name": "A", "photo_path": path}]})).expect_err("refused");
            assert!(e.contains(says), "{e}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stock_refuses_text_it_would_split() {
        let plan = |name: &str| Plan::parse(&json!({"contacts": [{"name": name}]})).unwrap();
        assert!(stock_check(&plan("Ada")).is_ok());
        assert!(stock_check(&plan("Dr: Ada")).expect_err("colon").contains("contacts[0]"));
    }
}
