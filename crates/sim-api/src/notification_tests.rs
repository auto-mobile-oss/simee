use super::*;
use crate::by_selector::tests::node as plain;

/// A node named `id` that says `label`.
fn n(id: &str, label: &str, at: [i32; 4], actions: &[&str], children: Vec<Value>) -> Value {
    let role = if actions == ["click"] { "button" } else { "group" };
    let key = format!("{id}/{label}/{}", at[1]);
    let mut v = plain(&key, role, label, at, json!({"identifier": id, "actions": actions}));
    v["children"] = json!(children);
    v
}

fn frame(platform: &str, source: &str, windows: Vec<Value>) -> Value {
    json!({"platform": platform, "source": source, "seq": 1, "wire": 1, "frame": "observe", "epoch": "e", "device_uptime_ms": 1, "read_ms": 1,
        "displays": [{"id": 0, "width": 400, "height": 800, "scale": 2.0, "rotation": 0}], "windows": windows,
        "backend_used": if source == "uiautomator" { "stock" } else { "native" }})
}

fn window(app: &str, children: Vec<Value>) -> Value {
    json!({"id": 5, "kind": "system", "app": app, "display": 0, "layer": 1, "focused": true, "active": true, "pip": false, "hash": "",
        "bounds": {"x": 0, "y": 0, "width": 400, "height": 800}, "root": n("", "", [0, 0, 400, 800], &[], children)})
}

/// Title, text, clearable, buttons.
type Note = (&'static str, &'static str, bool, &'static [&'static str]);

/// A phone that keeps a tray: what it is sent changes what it shows and lists next.
#[derive(Default)]
struct Phone {
    ios: bool,
    stock: bool,
    notes: Vec<Note>,
    /// Notes that arrive at a time.
    later: Option<(u64, Note)>,
    open: bool,
    locked: bool,
    /// The titles a closed group or stack holds.
    grouped: Vec<&'static str>,
    expanded: bool,
    /// The row held open, whose buttons show; its reply field and what it holds.
    held: Option<String>,
    field: bool,
    typed: Option<String>,
    /// iOS 27's first tap, and a short swipe: the button drawn out beside a row.
    drawn: Option<(&'static str, String)>,
    /// API 30: the reader takes the action that closes the shade and does nothing.
    keeps_shade: bool,
    /// iOS 27's Notification Center: a hold is a tap, and View opens a notification, straight at the
    /// field of its only action.
    views: bool,
    /// A swipe or a dismissal that changes nothing.
    stuck: bool,
    /// iOS: its store of notifications can't be read.
    storeless: bool,
    /// Reads a closed shade is still sliding away for.
    sliding: i32,
    /// Until when a banner takes the swipe that opens Notification Center.
    banner: u64,
    /// The cells' keys have changed since the first read of them.
    moved: bool,
    /// iOS 26.5: a closed stack takes no click, only a touch.
    deaf: bool,
    /// Reads the unlocked lock screen slides away for, drawn as an open Notification Center.
    leaving: i32,
    /// The reads say that a screen reader takes the touches; the element each tap was for.
    reader: bool,
    /// The reads can't say; what the device says when asked, and how often it was.
    unsaid: Option<Result<bool, String>>,
    asked: usize,
    /// iOS: VoiceOver's focus is on the clock, the taps it then got on a drawn-out button, and a row without its actions.
    aside: bool,
    taps: usize,
    no_clear: bool,
    /// iOS: how long an opened stack shows its first row alone, and until when it does.
    slow: u64,
    alone: u64,
    /// iOS: how long after that the first two rows have each other's key.
    mixed: u64,
    /// iOS: how long after a press its Open button comes, how long that then slides, and since when it is there.
    comes: u64,
    slides: u64,
    since: u64,
    /// When Notification Center closes by itself, and when the call is canceled.
    closes_at: Option<u64>,
    cancel_at: Option<u64>,
    aimed: Vec<Option<String>>,
    /// What `act click` answers, with nothing done.
    refusal: Option<Value>,
    sent: Vec<(String, Value)>,
    now: u64,
}

const SHADE: &str = "com.android.systemui";

impl Phone {
    fn showing(notes: &[(&'static str, &'static str)]) -> Phone {
        Phone { notes: notes.iter().map(|(t, b)| (*t, *b, true, &["Reply", "Mark as read"][..])).collect(), ..Phone::default() }
    }

    fn call(&mut self, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["device"] = json!("d");
        let req = Request::parse(&p)?;
        let platform = if self.ios { Platform::Ios } else { Platform::Android };
        run(self, platform, &p, &req)
    }

    fn methods(&self) -> Vec<&str> {
        self.sent.iter().map(|(m, _)| m.as_str()).filter(|m| !matches!(*m, "notifications" | "foreground")).collect()
    }

    fn row_y(&self, title: &str) -> i32 {
        100 + 100 * self.notes.iter().position(|n| n.0 == title).unwrap_or(0) as i32
    }

    fn shade_row(&self, note: &Note) -> Value {
        let (title, text, clearable, buttons) = note;
        let y = self.row_y(title);
        let mut parts = vec![
            n("android:id/title", title, [10, y, 100, 20], &[], vec![]),
            n("android:id/text", text, [10, y + 20, 100, 20], &[], vec![]),
        ];
        let held = self.held.as_deref() == Some(title);
        if held {
            parts.extend(buttons.iter().map(|b| n("android:id/action0", b, [10, y + 50, 60, 20], &["click"], vec![])));
        }
        let mut actions = vec!["click"];
        if !held {
            actions.push("expand");
        }
        if *clearable && !self.stock {
            actions.push("dismiss");
        }
        n("com.android.systemui:id/expandableNotificationRow", "", [0, y, 400, 90], &actions, parts)
    }

    fn cell(&self, note: &Note, y: i32, stacked: bool) -> Value {
        let (title, text, ..) = note;
        let head = if stacked { "CHAT, Grouped, now" } else { "CHAT, now" };
        let mut parts = vec![
            n("NotificationTitle", title, [80, y, 100, 20], &[], vec![]),
            n("TextContent.Primary", text, [80, y + 20, 100, 20], &[], vec![]),
        ];
        if let Some((button, _)) = self.drawn.as_ref().filter(|(_, t)| t == title) {
            // It slides in from the left: at first it isn't where it ends up.
            let there = self.now.saturating_sub(self.since);
            if self.now >= self.since {
                let x = if there >= self.slides { 10 } else { -90 + there as i32 / 10 };
                parts.push(n("swipe-action-button-identifier", button, [x, y, 80, 90], &["click"], vec![]));
            }
        }
        let mut cell = n("ListCell", &format!("{head}, {title}, {text}"), [10, y, 380, 90], &["click"], parts);
        cell["key"] = json!(if self.moved { "cell".to_owned() } else { format!("cell/{title}") });
        cell
    }

    fn remove(&mut self, title: &str) {
        if !self.stuck {
            self.notes.retain(|n| n.0 != title);
        }
    }

    fn act(&mut self, key: &str, action: &str, args: &Value) {
        let titles: Vec<&'static str> = self.notes.iter().map(|n| n.0).collect();
        // The row an Android key's height names, or an iOS cell's key.
        let y: i32 = key.rsplit('/').next().and_then(|y| y.parse().ok()).unwrap_or(0);
        let title =
            titles.iter().find(|t| key == format!("cell/{t}") || (key.contains("Row") && self.row_y(t) == y)).map(|t| (*t).to_owned());
        match (action, key) {
            ("set_text", _) => self.typed = args["text"].as_str().map(str::to_owned),
            ("click", k) if k.contains("Reply") => self.field = true,
            ("click", k) if k.contains("Mark as read") => {}
            ("click", k) if k.contains("end/") || k.contains("Send") => self.field = false,
            ("click", k) if k.contains("swipe-action") => match self.drawn.take() {
                Some(("Clear", t)) => self.remove(&t),
                Some(("View", _)) => self.field = true,
                _ => self.open = false,
            },
            ("click", k) if k.contains("expand_button") => self.expanded = true,
            ("click", _) if title.as_deref().is_some_and(|t| self.grouped.contains(&t)) && !self.expanded => {
                (self.expanded, self.alone) = (true, self.now + self.slow);
            }
            ("click", _) if self.ios && title.is_some() && !self.stuck => {
                (self.drawn, self.since) = (title.map(|t| ("Open", t)), self.now + self.comes);
            }
            ("click", _) if title.is_some() => self.open = false,
            ("long_click", _) if self.views => self.drawn = title.map(|t| ("Open", t)),
            ("expand" | "long_click", _) => self.held = title,
            ("dismiss" | "custom:Clear", _) => self.remove(&title.unwrap_or_default()),
            ("custom:Clear All", _) => {
                let gone = self.grouped.clone();
                gone.into_iter().for_each(|t| self.remove(t));
            }
            other => panic!("{other:?}"),
        }
    }
}

impl Io for Phone {
    fn observe(&mut self) -> Result<Value, String> {
        if self.reader {
            reader_press::note(Takes::Yes);
        }
        if self.unsaid.is_some() {
            reader_press::note(Takes::Unknown);
        }
        let field = |id| n(id, "", [10, 700, 200, 40], &["set_text"], vec![]);
        let source = if self.stock { "uiautomator" } else { "test" };
        if !self.ios {
            let app = plain("list", "list", "", [0, 0, 400, 800], json!({"actions": ["scroll_forward"]}));
            let mut windows =
                vec![json!({"id": 1, "kind": "app", "app": "a.b", "display": 0, "layer": 0, "focused": !self.open, "active": !self.open,
                "pip": false, "hash": "", "bounds": {"x": 0, "y": 0, "width": 400, "height": 800}, "root": app})];
            if self.open {
                let (inside, lone): (Vec<_>, Vec<_>) = self.notes.iter().partition(|n| self.grouped.contains(&n.0) && !self.expanded);
                let mut rows: Vec<Value> = lone.into_iter().map(|n| self.shade_row(n)).collect();
                if !inside.is_empty() {
                    let button = n("android:id/expand_button", "Expand", [360, 600, 40, 40], &["click"], vec![]);
                    let children = inside.into_iter().map(|n| self.shade_row(n));
                    rows.push(n(
                        "com.android.systemui:id/expandableNotificationRow",
                        "",
                        [0, 600, 400, 90],
                        &[],
                        [button].into_iter().chain(children).collect(),
                    ));
                }
                if self.field {
                    rows.push(field("com.android.systemui:id/remote_input_text"));
                    rows.push(n("com.android.systemui:id/remote_input_send", "", [300, 700, 40, 40], &["click"], vec![]));
                }
                windows.insert(
                    0,
                    window(SHADE, vec![n("com.android.systemui:id/notification_stack_scroller", "", [0, 0, 400, 800], &[], rows)]),
                );
            }
            if !self.open && self.sliding > 0 {
                self.sliding -= 1;
                let shade =
                    n("com.android.systemui:id/notification_stack_scroller", "", [0, -100 * (9 - self.sliding), 400, 800], &[], vec![]);
                let mut leaving = window(SHADE, vec![shade]);
                leaving["focused"] = json!(false);
                windows.insert(0, leaving);
            }
            return Ok(frame("android", source, windows));
        }
        let mut inside = Vec::new();
        if self.closes_at.take_if(|at| self.now >= *at).is_some() {
            self.open = false;
        }
        if self.leaving > 0 && self.open {
            self.leaving -= 1;
            self.open = self.leaving > 0;
        }
        if self.locked {
            inside.push(n("proud-lock", "", [0, 0, 10, 10], &[], vec![]));
        }
        if self.open {
            let stacked = |t: &str| self.grouped.contains(&t) && !self.expanded;
            let top = self.grouped.first();
            let hidden = |t: &str| stacked(t) || (self.now < self.alone && self.grouped.contains(&t));
            let shown = self.notes.iter().filter(|n| !hidden(n.0) || Some(&n.0) == top);
            let mut cells: Vec<Value> = shown.enumerate().map(|(i, n)| self.cell(n, 200 + 100 * i as i32, stacked(n.0))).collect();
            if self.expanded && (self.alone..self.alone + self.mixed).contains(&self.now) && cells.len() > 1 {
                let first = cells[0]["key"].take();
                cells[0]["key"] = std::mem::replace(&mut cells[1]["key"], first);
            }
            if self.held.is_some() {
                cells.push(n("", "Reply", [10, 600, 100, 40], &["click"], vec![]));
            }
            if self.field {
                let mut f = field("field");
                f["role"] = json!("text_field");
                cells.push(f);
                cells.push(n("", "Send", [300, 700, 40, 40], &["click"], vec![]));
            }
            cells.push(n("lockscreen-date-view", "", [100, 20, 200, 40], &[], vec![n("", "9:41", [100, 20, 200, 40], &[], vec![])]));
            if let Some(time) = cells.last_mut() {
                time["children"][0]["role"] = json!("text");
            }
            let mut sheet =
                n("SBCoverSheetWindow", "", [0, 0, 400, 800], &[], vec![n("combined-list-view", "", [0, 0, 400, 800], &[], cells)]);
            sheet["native"] = json!({"class": "UIWindow"});
            inside.push(sheet);
        }
        Ok(frame("ios", source, vec![window("com.apple.springboard", inside)]))
    }

    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        let aim = reader_press::sent_for(if self.ios { Platform::Ios } else { Platform::Android }, method)?;
        self.sent.push((method.to_owned(), call.clone()));
        if method == "tap" {
            self.aimed.push(aim.clone());
            // For no element: VoiceOver's focus moves to the clock, where its double tap is for what is under the finger.
            if self.ios && reader_press::last() == Takes::Yes && aim.is_none() {
                if call["y"] == 40 {
                    self.aside = true;
                } else {
                    self.taps += 1;
                    let there = self.now >= self.since + self.slides && (10..90).contains(&call["x"].as_i64().unwrap_or(0));
                    if self.aside && self.taps == 2 && there {
                        self.act("swipe-action", "click", &Value::Null);
                    }
                }
                return Ok(Value::Null);
            }
            // On Android each is a tap for its element, which the dispatcher presses.
            if let Some(key) = aim.filter(|_| !self.ios) {
                if let Some(why) = self.refusal.as_ref().and_then(|r| r["error"].as_str()) {
                    return Err(why.to_owned());
                }
                self.act(&key, "click", &Value::Null);
                return Ok(json!({"screen_reader": {"reader": "talkback", "via": "action"}}));
            }
        }
        if method == "act" && !call["expect"].is_null() {
            assert!(self.reader || self.unsaid.is_some(), "without a reader, as before");
            let note = self.notes.iter().find(|n| call["key"] == format!("cell/{}", n.0));
            let says = note.map(|n| self.cell(n, 0, self.grouped.contains(&n.0) && !self.expanded)["label"].clone());
            if says.is_some_and(|l| l != call["expect"]["label"]) {
                return Err("stale: the node's `label` isn't what `expect` names now: observe again".into());
            }
        }
        match method {
            "notifications" => {
                if let Some((_, note)) = self.later.filter(|l| l.0 <= self.now) {
                    self.later = None;
                    self.notes.push(note);
                }
                if self.ios {
                    if self.storeless {
                        return Err("the device's notifications couldn't be read".into());
                    }
                    assert_eq!(call["backend"], "native", "the store alone");
                    let list = self.notes.iter().map(|(title, text, ..)| {
                        let thread = self.grouped.contains(title).then_some("g");
                        json!({"key": format!("ios|a.chat|{title}"), "bundle_id": "a.chat", "app": "Chat", "title": title, "subtitle": null, "text": text,
                            "thread": thread, "updated_ms": text.len()})
                    });
                    let list: Vec<Value> = list.collect();
                    return Ok(json!({"count": list.len(), "notifications": list, "backend_used": "native"}));
                }
                let list = self.notes.iter().map(|(title, text, clearable, buttons)| {
                    json!({"key": format!("0|a.chat|{title}"), "updated_ms": text.len(), "bundle_id": "a.chat", "title": title, "text": text, "ongoing": !clearable,
                        "clearable": clearable, "group_summary": false, "actions": buttons})
                });
                let mut list: Vec<Value> = list.collect();
                if !self.grouped.is_empty() {
                    list.push(json!({"key": "0|a.chat|g", "bundle_id": "a.chat", "title": "2 new", "text": null, "clearable": true, "group_summary": true, "actions": []}));
                }
                return Ok(
                    json!({"count": list.len(), "notifications": list, "backend_used": if self.stock { "stock" } else { "native" }}),
                );
            }
            "apps" => {
                return Ok(json!({"apps": [{"bundle_id": "a.chat", "label": "Chat"}, {"bundle_id": "a.chat.beta", "label": "Beta"}]}));
            }
            "foreground" => return Ok(json!({"locked": self.locked})),
            "wake_and_unlock" => (self.locked, self.open) = (false, self.leaving > 0),
            "global_action" if call["action"] == "notifications" => self.open = self.now >= self.banner,
            "act" if self.refusal.is_some() && call["action"] == "click" => return Ok(self.refusal.clone().unwrap_or_default()),
            "act" if self.deaf && !self.expanded && call["action"] == "click" => return Ok(json!({"accepted": false})),
            "tap" if self.ios && !self.grouped.is_empty() && !self.expanded => self.expanded = true,
            "act" if self.no_clear && call["action"].as_str().is_some_and(|a| a.starts_with("custom:")) => {
                return Ok(json!({"accepted": false, "custom_actions": ["Options", "View"]}));
            }
            "act" if self.moved => {
                self.moved = false;
                return Err("stale: window 5 has no node `cell` now".into());
            }
            "exec" if call["args"][1] == "expand-notifications" => self.open = true,
            "global_action" if self.keeps_shade => {}
            "global_action" | "exec" | "button" => self.open = false,
            "act" => self.act(call["key"].as_str().unwrap_or_default(), call["action"].as_str().unwrap_or_default(), &call["args"]),
            "swipe" if call["y1"] != call["y2"] => {}
            // The Send button is at 300, 700.
            "tap" if self.field && call["x"] == 320 && call["y"] == 720 => self.field = false,
            "tap" if self.drawn.is_some() => self.act("swipe-action", "click", &Value::Null),
            "swipe" => {
                let at = call["y1"].as_i64().unwrap_or(0) as i32;
                let first = if self.ios { 200 } else { 100 };
                let title = self.notes[((at - first) / 100) as usize].0;
                let button = if self.views { "View" } else { "Clear" };
                if self.ios { self.drawn = Some((button, title.to_owned())) } else { self.remove(title) }
            }
            other => panic!("{other} {call}"),
        }
        Ok(json!({"accepted": true}))
    }

    fn reader_runs(&mut self) -> Result<bool, String> {
        self.asked += 1;
        self.unsaid.clone().expect("asked only where the read can't say")
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }

    fn canceled(&mut self) -> bool {
        self.cancel_at.is_some_and(|at| self.now >= at)
    }
}

const TWO: [(&str, &str); 2] = [("Ada", "Lunch?"), ("Bob", "Ship it")];

/// `notifications` where the device's store can't be read.
fn drawn(f: &mut Phone, p: &Value) -> Result<Value, String> {
    list_drawn(f, p, Some("no store"))
}

fn iphone(notes: &[(&'static str, &'static str)]) -> Phone {
    Phone { ios: true, ..Phone::showing(notes) }
}

#[test]
fn a_call_is_read_before_anything_is_sent() {
    let bad = |p: Value| Request::parse(&p).expect_err("refused");
    assert!(bad(json!({})).contains("missing `action`"));
    assert!(bad(json!({"action": "poke"})).contains("not `poke`"));
    assert!(bad(json!({"action": "tap"})).starts_with("give `key`"));
    assert!(bad(json!({"action": "reply", "title": "Ada"})).contains("missing `reply`"));
    assert!(bad(json!({"action": "tap", "title": "Ada", "reply": "ok"})).contains("`reply` is for"));
    assert!(bad(json!({"action": "dismiss", "title": "Ada", "button": "Reply"})).contains("`button` is for"));
    assert!(bad(json!({"action": "find", "title": "Ada", "timeout_ms": 60_001})).contains("at most 60000"));
    assert!(Request::parse(&json!({"action": "clear_all"})).is_ok());
    assert!(bad(json!({"action": "find", "title": "Ada", "absent": true})).contains("are for wait"));
    assert!(bad(json!({"action": "wait", "cursor": "f3|"})).contains("notifications_watch"));
    assert!(bad(json!({"action": "wait", "timeout_ms": 300_001})).contains("at most 300000"));
    assert!(Request::parse(&json!({"action": "wait", "absent": true, "timeout_ms": 300_000})).is_ok());
}

#[test]
fn android_finds_in_the_list_without_the_shade() {
    let mut f = Phone::showing(&TWO);
    f.later = Some((400, ("Sync", "Done", true, &[])));
    let r = f.call(json!({"action": "find", "title": "sync", "bundle_id": "a.chat", "backend": "native"})).expect("arrives");
    assert_eq!((&r["action"], &r["notification"]["text"], &r["backend_used"]), (&json!("find"), &json!("Done"), &json!("native")));
    assert!(r["waited_ms"].as_u64().is_some_and(|w| (400..1000).contains(&w)) && f.methods().is_empty(), "{r}");
    assert_eq!(f.sent[0].1, json!({"device": "d", "backend": "native"}));
    let e = f.call(json!({"action": "find", "title": "Eve", "timeout_ms": 200})).expect_err("never");
    assert!(e.contains("no notification matches after 200 ms") && e.contains("`Ada`, `Bob`, `Sync`"), "{e}");
}

#[test]
fn android_taps_a_row_and_leaves_no_shade() {
    let mut f = Phone::showing(&TWO);
    let r = f.call(json!({"action": "tap", "text": "ship"})).expect("tapped");
    assert_eq!((&r["notification"]["title"], f.methods()), (&json!("Bob"), vec!["global_action", "act"]), "the tap closed the shade");
    assert_eq!((&f.sent.last().expect("sent").1["action"], f.open), (&json!("click"), false));
    // A shade that was open stays, and one a button leaves up is closed.
    let r = f.call(json!({"action": "tap", "title": "Ada", "button": "mark as read"})).expect("pressed");
    assert_eq!((&r["button"], f.open), (&json!("Mark as read"), false));
    let e = f.call(json!({"action": "tap", "title": "Ada", "button": "Archive"})).expect_err("no such button");
    assert!(e.contains("no button `Archive`") && e.contains("Reply, Mark as read") && !f.open, "{e}");
}

#[test]
fn android_dismisses_by_the_reader_or_a_swipe_and_reads_it_gone() {
    let mut f = Phone::showing(&TWO);
    f.call(json!({"action": "dismiss", "title": "Ada"})).expect("gone");
    assert_eq!((f.notes.len(), f.methods()), (1, vec!["global_action", "act", "global_action"]));
    let mut f = Phone { stock: true, ..Phone::showing(&TWO) };
    let r = f.call(json!({"action": "dismiss", "title": "Bob", "backend": "stock"})).expect("swiped");
    assert_eq!((f.notes.len(), f.methods(), &r["backend_used"]), (1, vec!["exec", "swipe", "exec"], &json!("stock")));
    let mut f = Phone { stuck: true, ..Phone::showing(&TWO) };
    let e = f.call(json!({"action": "dismiss", "title": "Ada"})).expect_err("still there");
    assert!(e.contains("still lists it") && !f.open, "{e}");
    let mut f = Phone { notes: vec![("Ride", "On the way", false, &[])], ..Phone::default() };
    let e = f.call(json!({"action": "dismiss", "title": "Ride"})).expect_err("ongoing");
    assert!(e.contains("its app keeps it there") && !f.open, "{e}");
}

#[test]
fn android_closes_a_shade_the_readers_action_leaves_open() {
    let mut f = Phone { keeps_shade: true, ..Phone::showing(&TWO) };
    let r = f.call(json!({"action": "dismiss", "title": "Ada"})).expect("gone");
    assert_eq!((f.open, r.get("warning")), (false, None));
    assert_eq!(f.methods(), ["global_action", "act", "global_action", "exec"]);
}

#[test]
fn android_opens_a_group_for_its_child() {
    let mut f = Phone { grouped: vec!["Ada", "Bob"], ..Phone::showing(&TWO) };
    f.call(json!({"action": "dismiss", "title": "Bob"})).expect("gone");
    let acts: Vec<_> = f.sent.iter().filter(|(m, _)| m == "act").map(|(_, c)| c["action"].clone()).collect();
    assert_eq!((acts, f.notes.len()), (vec![json!("click"), json!("dismiss")], 1));
}

#[test]
fn android_replies_in_the_rows_field() {
    let mut f = Phone::showing(&TWO);
    let r = f.call(json!({"action": "reply", "title": "Ada", "reply": "At noon"})).expect("sent");
    assert_eq!((&r["button"], f.typed.as_deref(), f.field, f.open), (&json!("Reply"), Some("At noon"), false, false));
}

#[test]
fn android_clears_what_can_be_cleared() {
    let mut f = Phone { grouped: vec!["Ada", "Bob"], ..Phone::showing(&TWO) };
    f.notes.push(("Ride", "On the way", false, &[]));
    let r = f.call(json!({"action": "clear_all"})).expect("cleared");
    assert_eq!((r["cleared"].as_array().map(Vec::len), &r["kept"], f.notes.len(), f.open), (Some(2), &json!(1), 1, false));
    let before = f.methods().len();
    let r = f.call(json!({"action": "clear_all", "bundle_id": "a.other"})).expect("nothing to clear");
    assert_eq!((&r["cleared"], &r["kept"], f.methods().len()), (&json!([]), &json!(0), before), "no shade for nothing");
}

#[test]
fn ios_lists_notification_center_and_puts_it_away() {
    let mut f = Phone { grouped: vec!["Ada"], ..iphone(&TWO) };
    let r = drawn(&mut f, &json!({"device": "d", "bundle_id": "a.chat"})).expect("rows");
    assert_eq!(r["notifications"][0], json!({"app": "CHAT", "title": "Ada", "text": "Lunch?", "time": "now", "stacked": true}));
    assert_eq!((&r["count"], &r["backend_used"], f.open), (&json!(2), &json!("native"), false));
    assert_eq!(f.methods(), ["apps", "global_action", "swipe", "button"]);
    let none = drawn(&mut f, &json!({"device": "d", "bundle_id": "a.chat.beta"})).expect("no rows");
    assert_eq!(none["count"], 0);
    assert!(drawn(&mut f, &json!({"device": "d", "bundle_id": "a.none"})).expect_err("unknown").contains("isn't installed"));
    let e = drawn(&mut Phone { locked: true, ..iphone(&TWO) }, &json!({"device": "d"})).expect_err("locked");
    assert!(e.contains("the device is locked"), "{e}");
}

#[test]
fn ios_asks_again_when_a_banner_took_the_swipe() {
    let mut f = Phone { banner: 5_000, ..iphone(&TWO) };
    assert_eq!(drawn(&mut f, &json!({"device": "d"})).expect("rows")["count"], 2);
    assert_eq!(f.methods()[..3], ["global_action", "global_action", "global_action"]);
    let e = drawn(&mut Phone { banner: u64::MAX, ..iphone(&TWO) }, &json!({"device": "d"})).expect_err("never opens");
    assert!(e.contains("the screen doesn't show them"), "{e}");
}

#[test]
fn ios_taps_through_a_stack_and_the_open_button() {
    let mut f = Phone { grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    let r = f.call(json!({"action": "tap", "title": "Bob", "timeout_ms": 100})).expect("opened");
    assert_eq!((&r["notification"]["text"], f.open), (&json!("Ship it"), false));
    // Open, the stack, the row, its Open button; the app is in front, so no Home.
    assert_eq!(f.methods(), ["global_action", "act", "act", "tap"]);
    // A row whose key changed under the first click is read again, and touched.
    let mut f = Phone { grouped: vec!["Ada", "Bob"], moved: true, ..iphone(&TWO) };
    f.call(json!({"action": "tap", "title": "Ada"})).expect("opened");
    assert_eq!(f.methods(), ["global_action", "act", "tap", "act", "tap"]);
}

#[test]
fn ios_dismisses_clears_and_replies() {
    let mut f = iphone(&TWO);
    f.call(json!({"action": "dismiss", "contains": "lunch"})).expect("gone");
    assert_eq!((f.notes.len(), f.open), (1, false));
    let e = Phone { stuck: true, ..iphone(&TWO) }.call(json!({"action": "dismiss", "title": "Ada"})).expect_err("stays");
    assert!(e.contains("still lists it"), "{e}");
    let mut f = iphone(&TWO);
    let r = f.call(json!({"action": "clear_all"})).expect("cleared");
    assert_eq!((r["cleared"].as_array().map(Vec::len), f.notes.len(), f.open), (Some(2), 0, false));
    let mut f = iphone(&TWO);
    let r = f.call(json!({"action": "reply", "title": "Ada", "reply": "At noon"})).expect("sent");
    assert_eq!((&r["button"], f.typed.as_deref(), f.field, f.open), (&json!("Reply"), Some("At noon"), false, false));
    let e = iphone(&TWO).call(json!({"action": "tap", "title": "Ada", "button": "Archive"})).expect_err("no such button");
    assert!(e.contains("no button `Archive`; it shows Reply"), "{e}");
}

/// iOS 27: a hold only draws the row aside, and View opens the reply's field with no Reply button.
#[test]
fn ios_replies_through_view_where_a_hold_opens_nothing() {
    let mut f = Phone { views: true, ..iphone(&TWO) };
    let r = f.call(json!({"action": "reply", "title": "Bob", "reply": "At noon"})).expect("sent");
    assert_eq!((r.get("button"), f.typed.as_deref(), f.field, f.open), (None, Some("At noon"), false, false));
    // Notification Center, the hold, the swipe, View, the text, Send, Home.
    assert_eq!(f.methods(), ["global_action", "act", "swipe", "act", "act", "tap", "button"]);
    let e = Phone { views: true, ..iphone(&TWO) }.call(json!({"action": "tap", "title": "Ada", "button": "Archive"})).expect_err("none");
    assert!(e.contains("no button `Archive`"), "{e}");
}

/// Three of an app's notifications whose own title and text are a count (#5637): the summary, a
/// conversation and an inbox.
struct Styled(Phone);

fn styled() -> Vec<Value> {
    let note = |key: &str, summary: bool, more: Value| {
        let mut n = json!({"key": key, "bundle_id": "a.shop", "title": "1 new update", "text": "ada@example.com", "clearable": true,
            "group_summary": summary, "actions": [], "big_text": null, "lines": [], "conversation_title": null, "entries": []});
        n.as_object_mut().expect("object").extend(more.as_object().expect("object").clone());
        n
    };
    let said =
        json!([{"sender": "Bo", "text": "Order 5518 is packed"}, {"sender": "Ada Lovelace", "text": "Order 5519 is out for delivery"}]);
    vec![
        note("g", true, json!({})),
        note("chat", false, json!({"entries": said})),
        note("inbox", false, json!({"lines": ["Order 5520 is late"]})),
    ]
}

impl Io for Styled {
    fn observe(&mut self) -> Result<Value, String> {
        self.0.observe()
    }
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        if method == "notifications" {
            // The conversation goes when its row does.
            let all = styled().into_iter().filter(|n| n["key"] != "chat" || self.0.notes.iter().any(|n| n.0 == "Ada Lovelace"));
            return Ok(json!({"notifications": all.collect::<Vec<_>>(), "backend_used": "native"}));
        }
        self.0.send(method, call)
    }
    fn now_ms(&mut self) -> u64 {
        self.0.now
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.0.now += ms;
    }
    fn canceled(&mut self) -> bool {
        false
    }
}

#[test]
fn android_finds_and_acts_on_what_a_style_draws() {
    let shown: [(&str, &str); 2] = [("1 new update", "ada@example.com"), ("Ada Lovelace", "Order 5519 is out for delivery")];
    let mut f = Styled(Phone::showing(&shown));
    let mut call = |p: Value| {
        let req = Request::parse(&p).expect("reads");
        run(&mut f, Platform::Android, &p, &req).map(|v| (v, f.0.notes.len()))
    };
    for (contains, key) in [("5519", "chat"), ("ada lovelace", "chat"), ("5518", "chat"), ("5520", "inbox")] {
        let (r, _) = call(json!({"action": "find", "contains": contains})).expect(contains);
        assert_eq!(r["notification"]["key"], key, "{contains}");
    }
    let e = call(json!({"action": "find", "contains": "9999", "timeout_ms": 200})).expect_err("none");
    assert!(e.contains("`1 new update` (`Ada Lovelace: Order 5519 is out for delivery`)") && e.contains("(`Order 5520 is late`)"), "{e}");
    // The row that reads as another's title and text is not the inbox's.
    let e = call(json!({"action": "tap", "contains": "5520"})).expect_err("no row of its own");
    assert!(e.contains("the shade shows no row for it"), "{e}");
    let (_, left) = call(json!({"action": "dismiss", "contains": "5519"})).expect("dismissed");
    assert_eq!(left, 1, "its own row, not the one that shows the count");
}

/// #5630: one that was there doesn't end a wait, in the shade or by the call's start.
#[test]
fn android_waits_for_an_arrival_and_not_for_one_that_was_there() {
    let arriving =
        |at, note: (&'static str, &'static str)| Phone { later: Some((at, (note.0, note.1, true, &[]))), ..Phone::showing(&TWO) };
    let mut f = arriving(1_200, ("Ada K", "Late"));
    let r = f.call(json!({"action": "wait", "contains": "Ada"})).expect("arrives");
    assert_eq!((&r["action"], &r["notification"]["text"], f.open), (&json!("wait"), &json!("Late"), false));
    assert!(r["waited_ms"].as_u64().is_some_and(|w| (1_200..2_000).contains(&w)) && f.methods().is_empty(), "{r}");
    // From a cursor taken before it came: at once, however long ago that was.
    let before = Phone::showing(&TWO).call(json!({"action": "wait", "absent": true, "timeout_ms": 0})).expect("none")["cursor"].clone();
    let mut f = Phone::showing(&[TWO[0], TWO[1], ("Eve", "Hi")]);
    let r = f.call(json!({"action": "wait", "cursor": before})).expect("since then");
    assert_eq!((&r["notification"]["title"], &r["waited_ms"]), (&json!("Eve"), &json!(0)));
    let r = f.call(json!({"action": "wait", "cursor": r["cursor"], "timeout_ms": 0})).expect_err("nothing since that one");
    assert!(r.contains("arrived since the cursor: none"), "{r}");
    // The same key posted again, as a chat's next message.
    let r = Phone::showing(&[TWO[0], ("Bob", "Ship it now")]).call(json!({"action": "wait", "title": "Bob", "cursor": before}));
    assert_eq!(r.expect("again")["notification"]["text"], "Ship it now");
    let e = arriving(700, ("Eve", "Hi")).call(json!({"action": "wait", "title": "Ada", "timeout_ms": 1_000})).expect_err("only Eve");
    assert!(e.contains("no notification matched in 1000 ms") && e.contains("the call: `Eve`"), "{e}");
}

#[test]
fn android_waits_for_none_to_arrive() {
    let ask = json!({"action": "wait", "absent": true, "contains": "sync", "timeout_ms": 3_000});
    let later = |note| Phone { later: Some((800, note)), ..Phone::showing(&[("Sync", "Old")]) };
    let mut f = later(("Eve", "Hi", true, &[]));
    let r = f.call(ask.clone()).expect("another one");
    assert_eq!((&r["absent"], &r["waited_ms"], r.get("notification")), (&json!(true), &json!(3_000), None));
    let e = later(("Sync now", "Done", true, &[])).call(ask).expect_err("arrived");
    assert!(e.contains("arrived after 1000 ms: `Sync now` of a.chat, key `0|a.chat|Sync now`"), "{e}");
}

/// The shade takes taps until it has slid away, so a call that closed it answers after that.
#[test]
fn a_closed_shade_is_waited_for() {
    // The first read finds the shade closed, and sliding away from an earlier call.
    let mut f = Phone { sliding: 6, ..Phone::showing(&[("Ada", "Lunch at noon?")]) };
    f.call(json!({"action": "dismiss", "title": "Ada"})).expect("gone");
    assert_eq!((f.open, f.sliding), (false, 0));
}

#[test]
fn ios_finds_and_waits_by_key_with_nothing_on_the_screen() {
    // Locked too.
    let mut f = Phone { locked: true, later: Some((900, ("Eve", "Hi", true, &[]))), ..iphone(&TWO) };
    let r = f.call(json!({"action": "find", "key": "ios|a.chat|Bob"})).expect("listed");
    assert_eq!((&r["notification"]["title"], f.methods()), (&json!("Bob"), vec![]));
    assert_eq!(r["source"], "store");
    let r = f.call(json!({"action": "wait", "bundle_id": "a.chat"})).expect("arrives");
    assert_eq!((&r["notification"]["key"], f.methods()), (&json!("ios|a.chat|Eve"), vec![]));
    let r = f.call(json!({"action": "wait", "absent": true, "cursor": r["cursor"], "timeout_ms": 600})).expect("none since");
    assert_eq!(r["absent"], true);
}

#[test]
fn ios_acts_on_a_locked_device_only_when_told_to_unlock_it() {
    let dismiss = |unlock: bool| json!({"action": "dismiss", "key": "ios|a.chat|Ada", "unlock": unlock});
    let mut f = Phone { locked: true, ..iphone(&TWO) };
    let e = f.call(dismiss(false)).expect_err("locked");
    assert!(e.contains("`unlock: true` unlocks it first") && f.methods().is_empty() && f.notes.len() == 2, "{e}");
    let r = f.call(dismiss(true)).expect("dismissed");
    assert_eq!((&r["locked"], f.locked, f.notes.len()), (&json!(true), false, 1));
    assert_eq!(f.call(json!({"action": "dismiss", "title": "Bob", "unlock": true})).expect("unlocked already").get("locked"), None);
    assert!(f.call(json!({"action": "find", "title": "Bob", "unlock": true})).expect_err("not for find").contains("`unlock` is for"));
    let e = Phone::showing(&TWO).call(dismiss(true)).expect_err("Android");
    assert!(e.contains("`unlock` is iOS's"), "{e}");
}

/// Without the store, what Notification Center draws is acted on, and nothing has a key.
#[test]
fn ios_goes_by_what_is_drawn_without_a_store() {
    let storeless = || Phone { storeless: true, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    let mut f = storeless();
    let r = f.call(json!({"action": "tap", "title": "Bob", "timeout_ms": 100})).expect("opened");
    assert_eq!((&r["notification"]["app"], &r["source"], f.open), (&json!("CHAT"), &json!("screen"), false));
    assert!(r["fallback_reason"].as_str().is_some_and(|why| why.contains("couldn't be read")), "{r}");
    let r = storeless().call(json!({"action": "clear_all"})).expect("cleared");
    assert_eq!(r["kept"], 0);
    for p in [json!({"action": "find", "key": "k"}), json!({"action": "wait"})] {
        assert!(storeless().call(p).expect_err("needs the store").contains("couldn't be read"));
    }
}

#[test]
fn source_is_store_or_screen_and_ioss_own() {
    let asks = |platform, source: &str| from_screen(platform, &json!({"source": source}));
    assert_eq!((asks(Platform::Ios, "screen"), asks(Platform::Ios, "store")), (Ok(true), Ok(false)));
    assert_eq!(from_screen(Platform::Android, &json!({})), Ok(false));
    assert!(asks(Platform::Ios, "shade").expect_err("no such one").contains("not `shade`"));
    assert!(asks(Platform::Android, "screen").expect_err("Android").contains("iOS's"));
    assert_eq!(list_drawn(&mut iphone(&TWO), &json!({"device": "d"}), None).expect("rows").get("fallback_reason"), None);
}

#[test]
fn a_stack_that_takes_no_click_is_touched() {
    for storeless in [false, true] {
        let mut f = Phone { grouped: vec!["Ada", "Bob"], deaf: true, storeless, ..iphone(&TWO) };
        f.call(json!({"action": "dismiss", "title": "Ada"})).expect("dismissed");
        assert_eq!((f.notes.len(), f.notes[0].0), (1, "Bob"), "{:?}", f.sent);
        // The middle of the stack.
        assert!(f.sent.iter().any(|(m, c)| m == "tap" && (&c["x"], &c["y"]) == (&json!(200), &json!(245))), "{:?}", f.sent);
    }
}

#[test]
fn the_lock_screen_sliding_away_is_no_open_notification_center() {
    let mut f = Phone { locked: true, leaving: 4, ..iphone(&TWO) };
    f.call(json!({"action": "dismiss", "title": "Ada", "unlock": true})).expect("dismissed");
    assert_eq!((f.notes.len(), f.notes[0].0), (1, "Bob"));
    let opened = f.sent.iter().position(|(m, c)| m == "global_action" && c["action"] == "notifications").expect("opened");
    assert!(f.sent[..opened].iter().all(|(m, _)| m != "swipe"), "{:?}", f.sent);
}

fn sent(f: &Phone, method: &str) -> usize {
    f.methods().iter().filter(|m| **m == method).count()
}

#[test]
fn with_voiceover_on_the_open_button_and_send_are_pressed_for_their_elements() {
    for reader in [false, true] {
        let mut f = Phone { reader, ..iphone(&TWO) };
        f.call(json!({"action": "tap", "title": "Ada"})).expect("opens");
        // VoiceOver's focus on the clock and the row pressed, then a tap of the Open button, or VoiceOver's double tap.
        assert_eq!((sent(&f, "act"), f.aimed.len(), f.open), (1, if reader { 3 } else { 1 }, false), "{:?}", f.sent);
        let mut f = Phone { reader, ..iphone(&TWO) };
        f.call(json!({"action": "reply", "title": "Ada", "reply": "Yes"})).expect("sends");
        assert_eq!((f.typed.as_deref(), f.aimed.len()), (Some("Yes"), 1));
        assert_eq!(f.aimed[0].as_deref().is_some_and(|k| k.contains("Send")), reader, "{:?}", f.aimed);
    }
}

#[test]
fn with_voiceover_on_a_row_is_never_pressed_twice() {
    // The press is taken and nothing opens.
    let taken = Some(json!({"accepted": true}));
    let mut f = Phone { reader: true, refusal: taken.clone(), ..iphone(&TWO) };
    let e = f.call(json!({"action": "tap", "title": "Ada"})).expect_err("nothing opened");
    assert!(e.contains("still up") && sent(&f, "act") == 1 && f.taps == 0, "{e}: {:?}", f.sent);
    let mut f = Phone { refusal: taken, ..iphone(&TWO) };
    f.call(json!({"action": "tap", "title": "Ada"})).expect_err("nothing opened");
    assert!(sent(&f, "act") > 1, "with it off, as before");
}

#[test]
fn a_press_voiceover_didnt_make_is_an_error_with_the_reason() {
    for (ran, starts) in [(false, "not sent: VoiceOver is on"), (true, "ambiguous: ")] {
        let refusal = json!({"accepted": false, "no_tap": "a banner is over it", "may_have_run": ran});
        for grouped in [vec![], vec!["Ada", "Bob"]] {
            let mut f = Phone { reader: true, refusal: Some(refusal.clone()), grouped, ..iphone(&TWO) };
            let e = f.call(json!({"action": "tap", "title": "Ada"})).expect_err("not pressed");
            assert!(e.starts_with(starts) && e.contains("a banner is over it"), "{e}");
            assert_eq!((sent(&f, "act"), f.taps), (1, 0), "tried once");
        }
    }
}

#[test]
fn with_voiceover_on_a_stack_that_doesnt_open_is_pressed_once() {
    // The press is taken and the stack stays closed: found by the store, then by what is drawn.
    for storeless in [false, true] {
        let refusal = Some(json!({"accepted": true}));
        let mut f = Phone { reader: true, refusal, storeless, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
        let e = f.call(json!({"action": "tap", "title": "Ada"})).expect_err("it stays closed");
        assert!(e.contains("the stack of") && e.contains("open"), "{e}");
        assert_eq!((sent(&f, "act"), f.aimed.len()), (1, 0), "{:?}", f.sent);
    }
    let mut f = Phone { reader: true, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    f.call(json!({"action": "tap", "title": "Ada"})).expect("opens");
    assert_eq!((sent(&f, "act"), f.aimed.len(), f.open), (2, 3, false), "the stack, the row and its Open button");
}

#[test]
fn with_voiceover_on_an_opened_stack_gets_the_time_to_draw_its_rows() {
    // By the store, then by what is drawn: a scroll, which the reader takes, isn't tried before that.
    for storeless in [false, true] {
        let stack = |slow| Phone { reader: true, storeless, slow, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
        let mut f = stack(1500);
        f.call(json!({"action": "tap", "title": "Bob", "timeout_ms": 300})).expect("opens");
        assert_eq!((sent(&f, "act"), sent(&f, "swipe"), f.open), (2, 0, false), "{:?}", f.sent);
        let e = stack(60_000).call(json!({"action": "tap", "title": "Bob", "timeout_ms": 300})).expect_err("never drawn");
        assert!(e.starts_with("unsupported: VoiceOver is on and takes a swipe"), "{e}");
    }
}

#[test]
fn with_voiceover_on_a_row_whose_key_moves_is_never_mistaken_for_another() {
    // By what is drawn alone, as the stack opens: `Bob` has `Ada`'s key at first.
    let stack = |mixed| Phone { reader: true, storeless: true, slow: 600, mixed, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    let dismiss = || json!({"action": "dismiss", "title": "Bob", "timeout_ms": 300});
    let mut f = stack(100);
    f.call(dismiss()).expect("the list stood still first");
    assert_eq!(f.notes.iter().map(|n| n.0).collect::<Vec<_>>(), ["Ada"], "{:?}", f.sent);
    // A list that looks still and isn't: the row is named by what it says.
    let mut f = stack(60_000);
    let e = f.call(dismiss()).expect_err("another row has the key");
    assert!(e.contains("stale: ") && f.notes.len() == 2, "{e}");
}

#[test]
fn with_voiceover_on_the_open_button_is_tapped_where_it_stands() {
    for (comes, slides) in [(0, 0), (0, 350), (700, 350)] {
        let mut f = Phone { reader: true, comes, slides, ..iphone(&TWO) };
        f.call(json!({"action": "tap", "title": "Ada"})).expect("opens");
        assert_eq!((sent(&f, "act"), f.taps, f.open), (1, 2, false), "{comes} {slides}: {:?}", f.sent);
    }
}

#[test]
fn with_voiceover_on_the_wait_for_a_row_ends_with_the_call_and_starts_again_with_the_list() {
    let stack = |slow| Phone { reader: true, slow, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    let mut f = Phone { cancel_at: Some(2_000), ..stack(60_000) };
    let e = f.call(json!({"action": "tap", "title": "Bob"})).expect_err("canceled");
    assert!(e.contains("canceled") && f.now < 3_000, "{e} at {}", f.now);
    let mut f = Phone { closes_at: Some(2_500), ..stack(4_500) };
    f.call(json!({"action": "tap", "title": "Bob"})).expect("the list it opened again has its own time");
    assert_eq!((sent(&f, "act"), sent(&f, "swipe"), f.open), (2, 0, false), "{:?}", f.sent);
}

#[test]
fn where_the_reads_cant_say_the_device_is_asked_once_whether_voiceover_runs() {
    let inert = |unsaid| Phone { unsaid: Some(unsaid), refusal: Some(json!({"accepted": true})), ..iphone(&TWO) };
    for (says, once) in [(Ok(true), true), (Err("no answer".to_owned()), true), (Ok(false), false)] {
        let mut f = inert(says.clone());
        f.call(json!({"action": "tap", "title": "Ada"})).expect_err("nothing opened");
        assert_eq!((sent(&f, "act") == 1, f.asked), (once, 1), "{says:?}: {:?}", f.sent);
        let mut f = inert(says.clone());
        f.refusal = Some(json!({"accepted": false, "no_tap": "it changed", "may_have_run": true}));
        let e = f.call(json!({"action": "tap", "title": "Ada"})).expect_err("refused");
        assert_eq!(e.starts_with("ambiguous: "), once, "{says:?}: {e}");
    }
}

#[test]
fn with_voiceover_on_a_dismissal_is_the_notifications_own_action() {
    for storeless in [false, true] {
        let mut f = Phone { reader: true, storeless, ..iphone(&TWO) };
        f.call(json!({"action": "dismiss", "title": "Ada"})).expect("dismissed");
        assert_eq!((f.notes.len(), f.notes[0].0, sent(&f, "act"), sent(&f, "swipe")), (1, "Bob", 1, 0), "{:?}", f.sent);
        // One that runs and leaves it there isn't run again; one it hasn't is named.
        let mut f = Phone { reader: true, storeless, stuck: true, ..iphone(&TWO) };
        let e = f.call(json!({"action": "dismiss", "title": "Ada"})).expect_err("still there");
        assert!(e.contains("still") && sent(&f, "act") == 1, "{e}");
        let mut f = Phone { reader: true, storeless, no_clear: true, ..iphone(&TWO) };
        let e = f.call(json!({"action": "dismiss", "title": "Ada"})).expect_err("no such action");
        assert!(e.starts_with("unsupported: VoiceOver is on") && e.contains("`Clear`") && e.contains("View"), "{e}");
    }
    let mut f = Phone { reader: true, grouped: vec!["Ada", "Bob"], ..iphone(&TWO) };
    f.call(json!({"action": "clear_all"})).expect("cleared");
    assert_eq!((f.notes.len(), sent(&f, "act"), sent(&f, "swipe")), (0, 1, 0), "the stack whole: {:?}", f.sent);
}

#[test]
fn with_voiceover_on_a_swipe_is_refused_and_the_list_says_what_it_leaves_out() {
    let mut f = Phone { reader: true, views: true, ..iphone(&TWO) };
    let e = f.call(json!({"action": "reply", "title": "Ada", "reply": "Yes"})).expect_err("a swipe");
    assert!(e.starts_with("unsupported: VoiceOver is on and takes a swipe") && e.contains("reply field") && f.typed.is_none(), "{e}");
    let mut f = Phone { reader: true, storeless: true, ..iphone(&TWO) };
    let out = drawn(&mut f, &json!({"device": "d"})).expect("lists");
    assert_eq!(out["count"], 2, "{out}");
    assert!(out["warning"].as_str().is_some_and(|w| w.contains("only what shows")), "{out}");
}

#[test]
fn with_talkback_on_a_notification_is_opened_and_answered_once() {
    let mut f = Phone { reader: true, ..Phone::showing(&TWO) };
    f.call(json!({"action": "tap", "title": "Ada"})).expect("opens");
    assert_eq!((sent(&f, "act"), f.aimed.len()), (0, 1), "a tap for the row, which the dispatcher presses");
    for why in ["ambiguous: it may have been pressed", "not sent: TalkBack is on"] {
        let mut f = Phone { reader: true, refusal: Some(json!({"error": why})), ..Phone::showing(&TWO) };
        let e = f.call(json!({"action": "tap", "title": "Ada"})).expect_err("not pressed");
        assert!(e.contains(why) && f.aimed.len() == 1, "{e}: {:?}", f.sent);
    }
    let mut f = Phone { reader: true, ..Phone::showing(&TWO) };
    f.call(json!({"action": "reply", "title": "Ada", "reply": "Yes"})).expect("sends");
    assert_eq!(f.typed.as_deref(), Some("Yes"));
    assert!(sent(&f, "swipe") == 0 && f.aimed.iter().all(Option::is_some), "{:?}", f.aimed);
}
