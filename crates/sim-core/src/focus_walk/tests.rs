#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

/// A node of a fake screen: key, label, box, focusable.
#[derive(Clone)]
struct Cell {
    key: String,
    label: String,
    at: (i32, i32, i32, i32),
    focusable: bool,
}

fn cell(label: &str, x: i32, y: i32) -> Cell {
    Cell { key: label.to_lowercase().replace(' ', "-"), label: label.into(), at: (x, y, 90, 90), focusable: true }
}

fn json_of(c: &Cell, platform: &str) -> Value {
    let (x, y, w, h) = c.at;
    let (label, native) = match platform {
        "ios" => (json!(c.label), json!({})),
        _ => (json!(c.label), json!({"text": c.label, "class": "android.widget.Button"})),
    };
    json!({"key": c.key, "id": c.key, "role": "button", "label": label, "bounds": {"x": x, "y": y, "width": w, "height": h},
        "focusable": c.focusable, "enabled": true, "native": native, "children": []})
}

fn frame(platform: &str, nodes: Vec<Value>, focus: Option<&str>) -> ObserveFrame {
    let v = json!({
        "wire": 1, "frame": "observe", "platform": platform, "epoch": "e", "seq": 1,
        "device_uptime_ms": 0, "source": "test", "read_ms": 0, "displays": [],
        "focus": focus.map(|f| json!({"window": 1, "node": f})),
        "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 1000},
            "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
            "root": {"key": "root", "id": "root", "role": "group", "children": nodes}}]
    });
    ObserveFrame::from_value(&v).unwrap()
}

fn cells(c: &[Cell], focus: &str) -> ObserveFrame {
    frame("ios", c.iter().map(|c| json_of(c, "ios")).collect(), Some(focus))
}

fn label(l: &str) -> Until {
    Until { label: Some(l.into()), ..Until::default() }
}

fn walk(until: Until) -> Walk {
    Walk::new(Options { until, direction: None, max_steps: DEFAULT_MAX_STEPS, escapes: false }).unwrap()
}

/// Runs `w` against a screen: `show` draws it for a state, `press` moves the state.
fn run<S>(
    w: &mut Walk,
    mut state: S,
    show: impl Fn(&S) -> ObserveFrame,
    mut press: impl FnMut(&mut S, Direction),
) -> (Outcome, Vec<Direction>) {
    let mut pressed = Vec::new();
    for _ in 0..400 {
        match w.read(&show(&state)) {
            Step::Press(d) => {
                pressed.push(d);
                press(&mut state, d);
            }
            Step::Reread => {}
            Step::Escape(keys) => panic!("asked for {keys:?}"),
            Step::Done(out) => return (*out, pressed),
        }
    }
    panic!("the walk never ended: {pressed:?}");
}

/// Rows of labels; each row remembers the column focus left it at, as tvOS's focus engine does.
struct Rows {
    rows: Vec<Vec<&'static str>>,
    row: usize,
    col: Vec<usize>,
}

impl Rows {
    fn new(rows: Vec<Vec<&'static str>>) -> Rows {
        let col = vec![0; rows.len()];
        Rows { rows, row: 0, col }
    }

    fn frame(&self) -> ObserveFrame {
        let all: Vec<Cell> = self
            .rows
            .iter()
            .enumerate()
            .flat_map(|(r, row)| row.iter().enumerate().map(move |(c, l)| cell(l, c as i32 * 100, r as i32 * 100)))
            .collect();
        cells(&all, &self.focus().to_lowercase().replace(' ', "-"))
    }

    fn focus(&self) -> &'static str {
        self.rows[self.row][self.col[self.row]]
    }

    fn press(&mut self, d: Direction) {
        let c = self.col[self.row];
        match d {
            Direction::Up => self.row = self.row.saturating_sub(1),
            Direction::Down => self.row = (self.row + 1).min(self.rows.len() - 1),
            Direction::Left => self.col[self.row] = c.saturating_sub(1),
            Direction::Right => self.col[self.row] = (c + 1).min(self.rows[self.row].len() - 1),
        }
    }
}

use Direction::{Down, Left, Right, Up};

#[test]
fn a_target_in_view_is_reached_by_its_row_then_its_column() {
    let rows = Rows::new(vec![vec!["Movies", "Music", "Photos"], vec!["Search", "Arcade", "Settings"]]);
    let mut w = walk(label("settings"));
    let (out, pressed) = run(&mut w, rows, Rows::frame, Rows::press);
    assert_eq!(pressed, [Down, Right, Right]);
    assert_eq!((out.status, out.steps), (Status::Focused, 3));
    let path: Vec<&str> = out.path.iter().filter_map(|e| e.text.as_deref()).collect();
    assert_eq!(path, ["Movies", "Search", "Arcade", "Settings"]);
    assert_eq!(out.focused_element.unwrap().node, "settings");
    assert_eq!(out.message, None);
}

/// The engine puts focus back on the item the row had, not the nearest one: a plan made from
/// geometry would press on past the target.
#[test]
fn a_row_that_remembers_its_item_is_followed_from_the_next_read() {
    let mut rows = Rows::new(vec![vec!["Movies", "Music", "Photos"], vec!["Search", "Arcade", "Settings"]]);
    rows.col[1] = 2;
    let (out, pressed) = run(&mut walk(label("Search")), rows, Rows::frame, Rows::press);
    assert_eq!(pressed, [Down, Left, Left]);
    assert_eq!(out.status, Status::Focused);
}

#[test]
fn focus_already_on_the_target_presses_nothing() {
    let rows = Rows::new(vec![vec!["Movies", "Music"]]);
    let (out, pressed) = run(&mut walk(label("Movies")), rows, Rows::frame, Rows::press);
    assert_eq!((out.status, out.steps, pressed.len()), (Status::Focused, 0, 0));
}

#[test]
fn an_exact_label_beats_one_that_contains_it() {
    let rows = Rows::new(vec![vec!["Movies Plus", "Music", "Movies"]]);
    let (out, _) = run(&mut walk(label("Movies")), rows, Rows::frame, Rows::press);
    assert_eq!(out.focused_element.unwrap().text.as_deref(), Some("Movies"));
}

#[test]
fn every_field_given_must_match() {
    let rows = Rows::new(vec![vec!["Movies", "Music"]]);
    let until = Until { text: Some("mus".into()), element_id: Some("music".into()), ..Until::default() };
    let (out, pressed) = run(&mut walk(until), rows, Rows::frame, Rows::press);
    assert_eq!((out.status, pressed), (Status::Focused, vec![Right]));
}

#[test]
fn a_dead_end_stops_after_every_direction_and_says_so() {
    let at = [cell("Here", 0, 0), Cell { focusable: false, ..cell("There", 300, 300) }];
    let (out, pressed) = run(&mut walk(label("There")), (), |()| cells(&at, "here"), |(), _| {});
    assert_eq!(out.status, Status::Stuck);
    assert_eq!(BTreeSet::from_iter(pressed).len(), 4);
    assert!(out.message.unwrap().contains("focus did not move after 4 presses"));
}

#[test]
fn a_wall_on_the_way_is_walked_around() {
    // Focus starts left of a wall: right is refused in the top row, open in the row below.
    let labels = [["A", "B"], ["C", "D"]];
    let all: Vec<Cell> = (0..2).flat_map(|r| (0..2).map(move |c| cell(labels[r][c], c as i32 * 100, r as i32 * 100))).collect();
    let show = |s: &(usize, usize)| cells(&all, &labels[s.0][s.1].to_lowercase());
    let press = |s: &mut (usize, usize), d| match d {
        Down => s.0 = 1,
        Up => s.0 = 0,
        Right if s.0 == 1 => s.1 = 1,
        Left if s.0 == 1 => s.1 = 0,
        _ => {}
    };
    let (out, pressed) = run(&mut walk(label("B")), (0, 0), show, press);
    assert_eq!(out.status, Status::Focused, "{out:?}");
    assert_eq!(pressed, [Right, Up, Down, Right, Up]);
}

#[test]
fn a_callers_direction_is_pressed_until_two_presses_change_nothing() {
    let rows = Rows::new(vec![vec!["A", "B", "C"]]);
    let mut w = Walk::new(Options { until: label("Z"), direction: Some(Right), max_steps: 30, escapes: false }).unwrap();
    let (out, pressed) = run(&mut w, rows, Rows::frame, Rows::press);
    assert_eq!((out.status, pressed.len()), (Status::Stuck, 4));
}

#[test]
fn the_step_limit_ends_the_walk() {
    let rows = Rows::new(vec![vec!["A", "B", "C", "D"]]);
    let mut w = Walk::new(Options { until: label("D"), direction: None, max_steps: 2, escapes: false }).unwrap();
    let (out, pressed) = run(&mut w, rows, Rows::frame, Rows::press);
    assert_eq!((out.status, out.steps, pressed.len()), (Status::MaxSteps, 2, 2));
    assert!(out.message.unwrap().starts_with("reached max_steps (2);"));
}

/// A rail that only holds the cards on screen: the target appears once focus gets near it.
#[test]
fn a_card_not_loaded_yet_is_looked_for_along_the_row_named_like_it() {
    let show = |s: &(usize, i32)| {
        let (row, card) = *s;
        let first = (card - 2).max(1);
        let mut all = vec![cell("Home", 0, 0)];
        all.extend((first..first + 3).map(|n| cell(&format!("Trending card {n}"), (n - first) * 100, 200)));
        let focus = if row == 0 { "home".to_owned() } else { format!("trending-card-{card}") };
        cells(&all, &focus)
    };
    let press = |s: &mut (usize, i32), d| match (d, s.0) {
        (Down, 0) => s.0 = 1,
        (Up, 1) => s.0 = 0,
        (Right, 1) => s.1 = (s.1 + 1).min(9),
        (Left, 1) => s.1 = (s.1 - 1).max(1),
        _ => {}
    };
    let (out, pressed) = run(&mut walk(label("Trending card 8")), (0, 1), show, press);
    assert_eq!(out.status, Status::Focused, "{out:?}");
    assert_eq!(pressed.len(), 8);

    let (out, pressed) = run(&mut walk(label("Trending card 12")), (1, 5), show, press);
    assert_eq!(out.status, Status::Stuck);
    let message = out.message.unwrap();
    assert!(message.contains("both ends of the row of \"Trending card ...\" items"), "{message}");
    // Right to the end, one refused; then left to the start, one refused.
    assert_eq!(pressed.len(), 5 + 9);
}

#[test]
fn a_target_nowhere_is_looked_for_downward() {
    let rows = Rows::new(vec![vec!["A"], vec!["B"], vec!["C"]]);
    let (out, pressed) = run(&mut walk(label("Zebra")), rows, Rows::frame, Rows::press);
    assert_eq!((out.status, pressed), (Status::Stuck, vec![Down, Down, Down]));
    assert!(out.message.unwrap().contains("\"Zebra\" was not on screen in any read"));
}

/// A label inside the focused row is the row's own name; a button inside it isn't.
#[test]
fn a_focused_row_is_named_by_its_label_but_not_by_a_button_in_it() {
    let inner = |key: &str, focusable: bool| {
        json!({"key": key, "id": key, "role": "text", "label": key, "focusable": focusable,
            "bounds": {"x": 10, "y": 10, "width": 40, "height": 40}, "native": {}, "children": []})
    };
    let row = |child: Value| {
        json!({"key": "row", "id": "row", "role": "button", "focusable": true,
            "bounds": {"x": 0, "y": 0, "width": 300, "height": 100}, "native": {}, "children": [child]})
    };
    let Step::Done(out) = walk(label("Title")).read(&frame("ios", vec![row(inner("Title", false))], Some("row"))) else { panic!() };
    assert_eq!(out.status, Status::Focused);
    assert_eq!(out.focused_element.unwrap().descendant_label.as_deref(), Some("Title"));
    assert_eq!(walk(label("Delete")).read(&frame("ios", vec![row(inner("Delete", true))], Some("row"))), Step::Reread);
}

/// Between screens tvOS gives nothing focus for a moment: that read isn't a refused press.
#[test]
fn a_read_with_no_focus_is_read_again_before_anything_is_pressed() {
    let mut w = walk(label("B"));
    let none = frame("ios", vec![json_of(&cell("B", 100, 0), "ios")], None);
    assert_eq!(w.read(&none), Step::Reread);
    assert_eq!(w.read(&none), Step::Reread);
    assert_eq!(w.read(&none), Step::Press(Down));
}

fn android(nodes: Vec<Value>, focus: &str, ime: bool) -> ObserveFrame {
    let mut f = frame("android", nodes, Some(focus));
    if ime {
        let mut w = f.windows[0].clone();
        (w.id, w.kind, w.root, w.focused) = (2, "keyboard".into(), None, false);
        f.windows.push(w);
    }
    f
}

fn field(class: &str) -> Value {
    let edit = json!({"key": "edit", "id": "edit", "role": "text_field", "label": "Name", "focusable": true,
        "bounds": {"x": 0, "y": 0, "width": 90, "height": 90},
        "native": {"text": "Name", "class": "android.widget.EditText", "flags": ["editable", "focusable"]}, "children": []});
    json!({"key": "host", "id": "host", "role": "group", "native": {"class": class}, "children": [edit]})
}

/// Presses until the walk asks for something else.
fn until_other(w: &mut Walk, f: &ObserveFrame) -> Step {
    for _ in 0..20 {
        match w.read(f) {
            Step::Press(_) | Step::Reread => {}
            other => return other,
        }
    }
    panic!("the walk never ended");
}

#[test]
fn a_keyboard_over_a_field_is_hidden_then_a_compose_field_is_left_with_tab() {
    let screen = |class, ime| android(vec![field(class), json_of(&cell("Go", 300, 300), "android")], "edit", ime);
    let options = Options { until: label("Go"), direction: None, max_steps: 30, escapes: true };
    let mut w = Walk::new(options.clone()).unwrap();
    let compose = "androidx.compose.ui.platform.AndroidComposeView";
    assert_eq!(until_other(&mut w, &screen(compose, true)), Step::Escape(vec![Escape::Back]));
    assert_eq!(until_other(&mut w, &screen(compose, false)), Step::Escape(vec![Escape::Tab]));
    let Step::Done(out) = until_other(&mut w, &screen(compose, false)) else { panic!() };
    assert_eq!((out.status, out.blocked_by), (Status::Stuck, Some(Blocker::Editable)));
    assert_eq!(out.escapes, [Escape::Back, Escape::Tab]);

    // Tab would type into a View field.
    let mut w = Walk::new(options).unwrap();
    let Step::Done(out) = until_other(&mut w, &screen("android.widget.FrameLayout", false)) else { panic!() };
    assert_eq!((out.blocked_by, out.escapes.len()), (Some(Blocker::Editable), 0));

    // Apple TV has neither key.
    let mut w = walk(label("Go"));
    let Step::Done(out) = until_other(&mut w, &screen(compose, true)) else { panic!() };
    assert_eq!(out.blocked_by, Some(Blocker::Ime));
}

#[test]
fn a_walk_needs_a_target_and_a_step_limit_in_range() {
    let options = |until, max_steps| Options { until, direction: None, max_steps, escapes: false };
    assert!(Walk::new(options(Until::default(), 30)).is_err());
    assert!(Walk::new(options(label(""), 30)).is_err());
    assert!(Walk::new(options(label("a"), 0)).is_err());
    assert!(Walk::new(options(label("a"), 101)).is_err());
}
