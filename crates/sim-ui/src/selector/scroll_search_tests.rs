//! The scroll search over a fake device: a list that scrolls, observed as the frames it makes.

use serde_json::{Value, json};
use sim_a11y::Bounds;
use sim_a11y::wire::ObserveFrame;

use super::super::tests::{frame, node};
use super::*;

const IOS: &str = include_str!("../../../sim-core/testdata/observe/ios-settings-26.5.json");
const ANDROID: &str = include_str!("../../../sim-core/testdata/observe/android-settings-api36.json");

const ROW: i64 = 100;
/// The list's box: x, y, width, height on a 1000 x 2000 display.
const VIEW: (i32, i32, i32, i32) = (0, 200, 1000, 800);

fn query(v: Value) -> Query {
    Query::from_json(v.as_object().expect("object")).expect("query")
}

fn exact(text: &str) -> Query {
    query(json!({"text": text, "exactText": true}))
}

fn request(target: Query, direction: Direction) -> Request {
    Request { target, direction, container: None, limits: Limits::default() }
}

fn rows(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("Row {i}")).collect()
}

/// A device showing a vertical list under a toolbar. A finger moving up scrolls the content to
/// its end; the clock only moves as the search spends it.
struct Device {
    rows: Vec<String>,
    offset: i64,
    now: u64,
    swipes: Vec<Move>,
    observes: u32,
    /// The toolbar shows a clock that differs on every read (chrome outside the list).
    ticking: bool,
    stale: u32,
    behind: Option<ObserveFrame>,
    /// Swipes the device refuses, counting from the first.
    refuse: u32,
    /// Cancel once this many swipes were sent.
    cancel_after: Option<usize>,
    /// What a swipe costs in time.
    swipe_ms: u64,
    /// Reads after a swipe that still show the screen from before it.
    stale_after_swipe: u32,
}

impl Device {
    fn new(rows: Vec<String>) -> Device {
        Device {
            rows,
            offset: 0,
            now: 0,
            swipes: vec![],
            observes: 0,
            ticking: false,
            stale: 0,
            behind: None,
            refuse: 0,
            cancel_after: None,
            swipe_ms: 300,
            stale_after_swipe: 0,
        }
    }

    fn max_offset(&self) -> i64 {
        (self.rows.len() as i64 * ROW - i64::from(VIEW.3)).max(0)
    }

    fn render(&self) -> ObserveFrame {
        let (vx, vy, vw, vh) = VIEW;
        let mut items: Vec<Value> = vec![];
        let title = if self.ticking { format!("Title {}", self.observes) } else { "Title".to_string() };
        items.push(node("android.widget.TextView", json!({"text": title}), [0, 0, 1000, 100], vec![]));
        let list_rows: Vec<Value> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, text)| {
                let y = i64::from(vy) + i as i64 * ROW - self.offset;
                (y + ROW > i64::from(vy) && y < i64::from(vy + vh))
                    .then(|| node("android.widget.TextView", json!({"text": text}), [vx, y as i32, vw, ROW as i32], vec![]))
            })
            .collect();
        items.push(node(
            "androidx.recyclerview.widget.RecyclerView",
            json!({"flags": ["scrollable", "enabled", "visible_to_user"]}),
            [vx, vy, vw, vh],
            list_rows,
        ));
        screen(vec![window("app", items)], 1000, 2000)
    }
}

fn window(kind: &str, children: Vec<Value>) -> Value {
    let root = node("android.widget.FrameLayout", json!({}), [0, 0, 1000, 2000], children);
    json!({"id": 1, "kind": kind, "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0,
           "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root})
}

fn screen(windows: Vec<Value>, width: i32, height: i32) -> ObserveFrame {
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1,
        "source": "uiautomation", "read_ms": 1,
        "displays": [{"id": 0, "width": width, "height": height, "scale": 1.0, "rotation": 0}],
        "windows": windows,
    }))
    .expect("frame")
}

impl Surface for Device {
    fn observe(&mut self) -> Result<ObserveFrame, String> {
        self.now += 30;
        self.observes += 1;
        if self.stale > 0
            && let Some(old) = &self.behind
        {
            self.stale -= 1;
            return Ok(old.clone());
        }
        Ok(self.render())
    }

    fn swipe(&mut self, mv: &Move) -> Result<(), String> {
        self.now += self.swipe_ms;
        if self.refuse > 0 {
            self.refuse -= 1;
            return Err("the injector said no".into());
        }
        self.behind = Some(self.render());
        // The finger moves with `dy`: moving up (dy < 0) pushes the content up to its end.
        self.offset = (self.offset - mv.dy).clamp(0, self.max_offset());
        self.swipes.push(*mv);
        self.stale = self.stale_after_swipe;
        Ok(())
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }

    fn canceled(&mut self) -> bool {
        self.cancel_after.is_some_and(|n| self.swipes.len() >= n)
    }
}

// ---- Finding the element ---------------------------------------------------------------------

#[test]
fn an_element_already_in_reach_ends_the_search_with_no_swipe() {
    let mut d = Device::new(rows(40));
    let r = search(&mut d, &request(exact("Row 3"), Direction::Up)).expect("search");
    assert_eq!((r.swipes, r.moved_swipes), (0, 0));
    let Ended::Found(hit) = &r.ended else { panic!("found: {r:?}") };
    assert_eq!((hit.text.as_deref(), hit.bounds.y), (Some("Row 3"), 500));
    assert!(d.swipes.is_empty());
}

#[test]
fn it_swipes_until_the_element_scrolls_into_the_container() {
    let mut d = Device::new(rows(40));
    let r = search(&mut d, &request(exact("Row 30"), Direction::Up)).expect("search");
    // Row 30's center is at 3250 - offset: in the list once the offset passes 2250, four swipes of
    // 75% of 800 = 600 px.
    assert_eq!((r.swipes, r.moved_swipes), (4, 4), "{r:?}");
    assert!(matches!(&r.ended, Ended::Found(h) if h.text.as_deref() == Some("Row 30")), "{r:?}");
    assert!(!r.reached_end());
    assert_eq!(d.offset, 2400);
    // From the list's center, the finger going up by 75% of its height, each time.
    assert!(d.swipes.iter().all(|m| *m == Move { direction: Direction::Up, x: 500, y: 600, dx: 0, dy: -600 }), "{:?}", d.swipes);
}

#[test]
fn a_match_outside_the_container_is_not_in_reach() {
    // "Title" is in the toolbar, over the list: it matches, but a swipe of the list can't reach it.
    let mut d = Device::new(rows(5));
    let r = search(&mut d, &request(exact("Title"), Direction::Up)).expect("search");
    assert!(matches!(r.ended, Ended::Missed(Miss::BothEnds)), "{r:?}");
    // A row of the list with the same text is.
    let mut d = Device::new(vec!["Title".into(), "Row".into()]);
    let r = search(&mut d, &request(exact("Title"), Direction::Up)).expect("search");
    assert!(matches!(r.ended, Ended::Found(_)), "{r:?}");
}

#[test]
fn an_element_scrolled_past_is_found_on_the_way_back() {
    let mut d = Device::new(rows(12));
    d.offset = d.max_offset();
    let r = search(&mut d, &request(exact("Row 0"), Direction::Up)).expect("search");
    // The list is at its end: two swipes that move nothing, then back by half the container (400 px).
    assert!(matches!(&r.ended, Ended::Found(h) if h.text.as_deref() == Some("Row 0")), "{r:?}");
    assert_eq!((r.swipes, r.reverse_swipes, r.moved_swipes), (3, 1, 1), "{r:?}");
    let back = d.swipes.last().expect("a swipe");
    assert_eq!((back.direction, back.dy), (Direction::Down, 400));
}

#[test]
fn a_target_a_screen_above_the_start_is_in_reach_of_the_way_back() {
    // Started 2600 px down a 4000 px list: forward moves once (to the end), so the way back may send
    // 2 * 1 + 2 = 4 swipes. Half the container (400 px) each reaches offset 1600, where Row 16 shows;
    // a swipe of 300 px reached only 2000 and the search ended without it.
    let mut d = Device::new(rows(40));
    d.offset = 2600;
    let r = search(&mut d, &request(exact("Row 16"), Direction::Up)).expect("search");
    assert!(matches!(&r.ended, Ended::Found(h) if h.text.as_deref() == Some("Row 16")), "{r:?}");
    assert_eq!((r.swipes, r.reverse_swipes), (7, 4), "{r:?}");
    assert_eq!(d.offset, 1600);
    assert!(d.swipes.iter().filter(|m| m.direction == Direction::Down).all(|m| m.dy == 400), "{:?}", d.swipes);
}

// ---- The end of the list ---------------------------------------------------------------------

#[test]
fn a_list_that_ends_is_searched_both_ways_and_reports_it() {
    let mut d = Device::new(rows(10));
    let req = request(exact("Nope"), Direction::Up);
    let r = search(&mut d, &req).expect("search");
    // Forward: one swipe moves (200 px of travel left), two don't. Back: one moves, two don't.
    assert_eq!(r.ended, Ended::Missed(Miss::BothEnds));
    assert_eq!((r.swipes, r.moved_swipes, r.reverse_swipes), (6, 2, 3), "{r:?}");
    assert!(r.reached_end());
    let message = r.miss_message(&req, "text \"Nope\"").expect("a message");
    assert!(message.contains("both directions (up and down;") && message.contains("2 swipes moved the screen"), "{message}");
}

#[test]
fn chrome_outside_the_container_changing_is_not_movement() {
    // The toolbar's clock differs on every read, so no two frames agree; only the list's items
    // say the list stood still.
    let mut d = Device::new(rows(10));
    d.ticking = true;
    let r = search(&mut d, &request(exact("Nope"), Direction::Up)).expect("search");
    assert_eq!(r.ended, Ended::Missed(Miss::BothEnds), "{r:?}");
    assert_eq!(r.moved_swipes, 2);
}

#[test]
fn a_swipe_read_off_the_old_screen_is_not_the_end() {
    // The first read after each swipe is still the screen from before it. Judged on that read,
    // the first swipe would count as the end; one unchanged swipe is enough to end here.
    let mut d = Device::new(rows(40));
    d.stale_after_swipe = 1;
    let mut req = request(exact("Row 30"), Direction::Up);
    req.limits.max_unchanged = 1;
    let r = search(&mut d, &req).expect("search");
    assert!(matches!(r.ended, Ended::Found(_)), "{r:?}");
}

#[test]
fn a_one_row_list_ends_at_once_both_ways() {
    let mut d = Device::new(rows(3));
    let r = search(&mut d, &request(exact("Nope"), Direction::Up)).expect("search");
    assert_eq!((r.ended.clone(), r.swipes, r.moved_swipes), (Ended::Missed(Miss::BothEnds), 4, 0), "{r:?}");
}

#[test]
fn the_way_back_is_bounded_by_the_swipes_that_moved() {
    // Started 1000 px down a 3000 px list. Forward moves twice (to the end, 2200 px), then the way
    // back may send 2 * 2 + 2 = 6 swipes of 400 px: past where it started, to the top.
    let mut d = Device::new(rows(30));
    d.offset = 1000;
    let req = request(exact("Nope"), Direction::Up);
    let r = search(&mut d, &req).expect("search");
    assert_eq!(r.ended, Ended::Missed(Miss::Covered), "{r:?}");
    assert_eq!((r.swipes, r.reverse_swipes, r.moved_swipes), (10, 6, 8), "{r:?}");
    assert_eq!(d.offset, 0);
    assert!(r.reached_end());
    assert!(r.miss_message(&req, "x").expect("message").contains("covered the searched range back past the start (6 swipes)"));
}

// ---- Limits ----------------------------------------------------------------------------------

#[test]
fn max_swipes_stops_a_search_that_is_still_moving() {
    let mut d = Device::new(rows(200));
    let mut req = request(exact("Row 150"), Direction::Up);
    req.limits.max_swipes = Some(3);
    let r = search(&mut d, &req).expect("search");
    assert_eq!((r.ended.clone(), r.swipes), (Ended::Missed(Miss::Swipes), 3));
    assert!(!r.reached_end(), "a cap is not the end of the list");
    let message = r.miss_message(&req, "text \"Row 150\"").expect("a message");
    assert!(message.contains("maxSwipes=3") && message.contains("not found after scrolling"), "{message}");
}

#[test]
fn max_time_stops_a_search_that_is_still_moving() {
    let mut d = Device::new(rows(200));
    let mut req = request(exact("Row 150"), Direction::Up);
    req.limits.max_time_ms = 2000;
    let r = search(&mut d, &req).expect("search");
    assert_eq!(r.ended, Ended::Missed(Miss::Time), "{r:?}");
    assert!(r.elapsed_ms >= 2000 && r.swipes >= 1, "{r:?}");
    // Not a swipe past the budget: the search ends the moment the time is spent.
    assert!(r.elapsed_ms < 2000 + 1000, "{r:?}");
}

#[test]
fn a_cancel_stops_the_search_and_says_how_far_the_screen_scrolled() {
    let mut d = Device::new(rows(200));
    d.cancel_after = Some(2);
    let r = search(&mut d, &request(exact("Row 150"), Direction::Up)).expect("search");
    assert_eq!((r.ended.clone(), r.swipes), (Ended::Canceled, 2), "{r:?}");
    assert!(!r.reached_end());
    assert!(r.miss_message(&request(exact("x"), Direction::Up), "x").is_none());
}

#[test]
fn the_time_left_cuts_the_way_back_short() {
    let mut d = Device::new(rows(10));
    d.swipe_ms = 900;
    let mut req = request(exact("Nope"), Direction::Up);
    // Forward ends after 3 swipes (about 3 x 1.2 s); the way back needs about 1.2 s per swipe.
    req.limits.max_time_ms = 5000;
    let r = search(&mut d, &req).expect("search");
    assert_eq!(r.ended, Ended::Missed(Miss::ReverseTime), "{r:?}");
    assert!(r.reached_end(), "the forward end was reached");
    assert!(r.miss_message(&req, "x").expect("message").contains("time budget could not cover another swipe"));
}

// ---- Swipes the device refuses ---------------------------------------------------------------

#[test]
fn one_refused_swipe_is_tolerated_and_is_not_the_end() {
    let mut d = Device::new(rows(40));
    d.refuse = 1;
    let mut req = request(exact("Row 30"), Direction::Up);
    req.limits.max_unchanged = 1;
    let r = search(&mut d, &req).expect("search");
    assert!(matches!(r.ended, Ended::Found(_)), "{r:?}");
}

#[test]
fn two_refused_swipes_in_a_row_fail_the_search() {
    let mut d = Device::new(rows(40));
    d.refuse = 2;
    let e = search(&mut d, &request(exact("Row 30"), Direction::Up)).expect_err("a failure");
    assert!(e.message.contains("swipe failed: the injector said no"), "{e:?}");
    assert_eq!(e.swipes, 0);
}

#[test]
fn an_ambiguous_unique_target_fails_before_any_swipe() {
    let mut d = Device::new(vec!["Dup".into(), "Dup".into(), "Other".into()]);
    let q = query(json!({"text": "Dup", "exactText": true, "selectionStrategy": "unique"}));
    let e = search(&mut d, &request(q, Direction::Up)).expect_err("a failure");
    assert!(e.message.contains("2 elements match"), "{e:?}");
    assert_eq!(e.swipes, 0);
}

#[test]
fn index_picks_among_the_matches_in_reach() {
    let mut d = Device::new(vec!["Dup".into(), "Dup".into(), "Other".into()]);
    let q = query(json!({"text": "Dup", "exactText": true, "index": 1}));
    let r = search(&mut d, &request(q, Direction::Up)).expect("search");
    let Ended::Found(hit) = r.ended else { panic!("found") };
    assert_eq!(hit.bounds.y, 300, "the second Dup");
}

// ---- The other way, other containers ---------------------------------------------------------

#[test]
fn a_search_down_moves_the_finger_down_and_reaches_what_is_above() {
    let mut d = Device::new(rows(40));
    d.offset = d.max_offset();
    let r = search(&mut d, &request(exact("Row 5"), Direction::Down)).expect("search");
    assert!(matches!(r.ended, Ended::Found(_)), "{r:?}");
    assert!(d.swipes.iter().all(|m| m.direction == Direction::Down && m.dy == 600), "{:?}", d.swipes);
}

fn scroller(class: &str, flags: &[&str], b: [i32; 4], children: Vec<Value>) -> Value {
    node(class, json!({"flags": flags}), b, children)
}

fn one_window(children: Vec<Value>) -> ObserveFrame {
    screen(vec![window("app", children)], 1000, 2000)
}

const SCROLLABLE: [&str; 3] = ["scrollable", "enabled", "visible_to_user"];

#[test]
fn the_container_is_the_innermost_scrollable_holding_the_screens_center() {
    let inner = scroller("androidx.recyclerview.widget.RecyclerView", &SCROLLABLE, [100, 700, 800, 600], vec![]);
    let outer = scroller("android.widget.ScrollView", &SCROLLABLE, [0, 200, 1000, 1500], vec![inner]);
    let f = one_window(vec![outer]);
    let b = pick_container(&f, Direction::Up, None, None).expect("container");
    assert_eq!(b, Bounds { x: 100, y: 700, width: 800, height: 600 });
}

#[test]
fn a_scrollable_the_size_of_the_screen_is_the_last_choice() {
    let full = scroller("android.widget.ScrollView", &SCROLLABLE, [0, 0, 1000, 2000], vec![]);
    let f = one_window(vec![full.clone()]);
    assert_eq!(pick_container(&f, Direction::Up, None, None).expect("container"), Bounds { x: 0, y: 0, width: 1000, height: 2000 });
    let small = scroller("androidx.recyclerview.widget.RecyclerView", &SCROLLABLE, [0, 500, 1000, 400], vec![]);
    // Neither holds the center of a screen that has a bigger... the small one holds (500, 1000)? It ends at 900, so no:
    // the center isn't in it, and the full-screen one is only the last choice.
    let f = one_window(vec![full, small]);
    assert_eq!(pick_container(&f, Direction::Up, None, None).expect("container"), Bounds { x: 0, y: 500, width: 1000, height: 400 });
}

#[test]
fn a_scrollable_that_scrolls_the_other_way_is_not_the_container() {
    let row = scroller("android.widget.HorizontalScrollView", &SCROLLABLE, [0, 800, 1000, 400], vec![]);
    let list = scroller("android.widget.ListView", &SCROLLABLE, [0, 300, 1000, 1200], vec![]);
    let f = one_window(vec![row.clone(), list]);
    assert_eq!(pick_container(&f, Direction::Up, None, None).expect("container").height, 1200);
    assert_eq!(pick_container(&f, Direction::Left, None, None).expect("container").height, 400);
}

#[test]
fn with_no_scrollable_the_container_is_the_screen_or_the_last_one() {
    let f = one_window(vec![]);
    assert_eq!(pick_container(&f, Direction::Up, None, None).expect("container"), Bounds { x: 0, y: 0, width: 1000, height: 2000 });
    let last = Bounds { x: 0, y: 300, width: 1000, height: 1000 };
    assert_eq!(pick_container(&f, Direction::Up, None, Some(last)).expect("container"), last);
}

#[test]
fn an_explicit_container_is_the_node_it_selects() {
    let list = node("android.widget.FrameLayout", json!({"resource-id": "app:id/list"}), [50, 400, 900, 700], vec![]);
    let f = one_window(vec![list]);
    let q = query(json!({"elementId": "app:id/list"}));
    assert_eq!(pick_container(&f, Direction::Up, Some(&q), None).expect("container").height, 700);
    // A frame that has lost it keeps the last one; the first frame with none is an error.
    let gone = one_window(vec![]);
    let last = Bounds { x: 0, y: 0, width: 10, height: 10 };
    assert_eq!(pick_container(&gone, Direction::Up, Some(&q), Some(last)).expect("container"), last);
    assert_eq!(pick_container(&gone, Direction::Up, Some(&q), None).expect_err("none"), Error::NotFound);
}

#[test]
fn the_keyboard_window_is_a_container_only_when_the_app_has_none() {
    let app = window("app", vec![scroller("android.widget.ListView", &SCROLLABLE, [0, 100, 1000, 700], vec![])]);
    let keys = window("keyboard", vec![scroller("android.widget.ScrollView", &SCROLLABLE, [0, 1200, 1000, 800], vec![])]);
    let both = screen(vec![keys.clone(), app], 1000, 2000);
    assert_eq!(pick_container(&both, Direction::Up, None, None).expect("container").y, 100);
    let only = screen(vec![keys], 1000, 2000);
    assert_eq!(pick_container(&only, Direction::Up, None, None).expect("container").y, 1200);
}

#[test]
fn the_recorded_android_settings_screen_has_its_list_as_the_container() {
    let f = frame(ANDROID);
    let b = pick_container(&f, Direction::Up, None, None).expect("container");
    assert_eq!(b, Bounds { x: 0, y: 315, width: 1080, height: 2046 });
}

#[test]
fn the_recorded_ios_settings_screen_has_its_list_as_the_container() {
    // The only scrollable is a collection view the size of the screen.
    let f = frame(IOS);
    let b = pick_container(&f, Direction::Up, None, None).expect("container");
    assert_eq!(b, Bounds { x: 0, y: 0, width: 1206, height: 2622 });
}

// ---- What the step answers -------------------------------------------------------------------

#[test]
fn the_answer_names_the_element_and_what_the_search_took() {
    let mut d = Device::new(rows(40));
    let r = search(&mut d, &request(exact("Row 30"), Direction::Up)).expect("search");
    let v = r.to_json();
    assert_eq!(v["found"], true);
    assert_eq!((v["swipes"].as_u64(), v["moved_swipes"].as_u64(), v["reached_end"].as_bool()), (Some(4), Some(4), Some(false)));
    assert_eq!(v["element"]["text"], "Row 30");
    assert!(v["element"]["y"].as_i64().is_some() && v["elapsed_ms"].as_u64().is_some());
    let mut d = Device::new(rows(3));
    let miss = search(&mut d, &request(exact("Nope"), Direction::Up)).expect("search").to_json();
    assert_eq!((miss["found"].clone(), miss["reached_end"].clone()), (json!(false), json!(true)));
    assert!(miss.get("element").is_none());
}

#[test]
fn directions_parse_and_turn_around() {
    for (s, d) in [("up", Direction::Up), ("down", Direction::Down), ("left", Direction::Left), ("right", Direction::Right)] {
        assert_eq!(Direction::parse(s), Some(d));
        assert_eq!(d.as_str(), s);
        assert_eq!(d.opposite().opposite(), d);
    }
    assert_eq!(Direction::parse("sideways"), None);
}

/// iOS gives a scroll view's box with its whole content; a swipe from there would start off the
/// screen or on the status bar, which opens the notification shade.
#[test]
fn a_container_is_the_part_a_finger_can_swipe() {
    let mut f = one_window(vec![scroller("android.widget.ScrollView", &SCROLLABLE, [0, -600, 1000, 3000], vec![])]);
    let all = pick_container(&f, Direction::Down, None, None).expect("container");
    assert_eq!(all, Bounds { x: 0, y: 0, width: 1000, height: 2000 });
    f.displays[0].safe_area =
        serde_json::from_value(json!({"source": "measured", "insets": {"top": 180, "bottom": 100, "left": 0, "right": 0}})).ok();
    let clear = pick_container(&f, Direction::Down, None, None).expect("container");
    assert_eq!(clear, Bounds { x: 0, y: 180, width: 1000, height: 1720 });
    // A box wholly under a bar is still on the screen.
    let bar = pick_container(&f, Direction::Down, None, Some(Bounds { x: 0, y: 0, width: 1000, height: 90 }));
    assert_eq!(bar.expect("container").height, 1720, "the list, not the last known box");
}
