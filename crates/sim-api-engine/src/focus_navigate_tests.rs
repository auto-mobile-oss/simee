#![allow(clippy::unwrap_used)]

use super::*;

/// A row of buttons with focus on one, which right and left move.
struct Row {
    labels: Vec<&'static str>,
    at: usize,
    keys: Vec<Key>,
    fail_reads_after: Option<usize>,
    reads: usize,
}

fn row(labels: &[&'static str]) -> Row {
    Row { labels: labels.to_vec(), at: 0, keys: Vec::new(), fail_reads_after: None, reads: 0 }
}

impl Remote for Row {
    fn read(&mut self) -> Result<ObserveFrame, String> {
        self.reads += 1;
        if self.fail_reads_after.is_some_and(|n| self.reads > n) {
            return Err("the reader went away".into());
        }
        let nodes: Vec<Value> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, l)| {
                json!({"key": l, "id": l, "role": "button", "label": l, "focusable": true, "native": {"text": l},
                    "bounds": {"x": i * 100, "y": 0, "width": 90, "height": 90}, "children": []})
            })
            .collect();
        let v = json!({
            "wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1,
            "device_uptime_ms": 0, "source": "test", "read_ms": 0, "displays": [],
            "focus": {"window": 1, "node": self.labels[self.at]},
            "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 100},
                "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
                "root": {"key": "root", "id": "root", "role": "group", "children": nodes}}]
        });
        ObserveFrame::from_value(&v).map_err(|e| e.to_string())
    }

    fn press(&mut self, key: Key) -> Result<(), String> {
        self.keys.push(key);
        match key {
            Key::Move(Direction::Right) => self.at = (self.at + 1).min(self.labels.len() - 1),
            Key::Move(Direction::Left) => self.at = self.at.saturating_sub(1),
            _ => {}
        }
        Ok(())
    }
}

fn go(r: &mut Row, p: Value) -> Result<Value, String> {
    let mut p = p;
    p["settle_ms"] = json!(0);
    let req = request(Platform::Android, &p)?;
    let first = r.read()?;
    run(r, &req, first)
}

const RIGHT: Key = Key::Move(Direction::Right);

#[test]
fn it_walks_to_the_target_and_presses_select_only_when_asked() {
    let mut r = row(&["Movies", "Music", "Photos"]);
    let out = go(&mut r, json!({"label": "Photos"})).unwrap();
    assert_eq!(
        (&out["success"], &out["status"], &out["steps"], &out["selected"]),
        (&json!(true), &json!("focused"), &json!(2), &json!(false))
    );
    assert_eq!(out["focused_element"]["text"], "Photos");
    assert_eq!(out["path"].as_array().unwrap().len(), 3);
    assert_eq!(r.keys, [RIGHT, RIGHT]);

    let mut r = row(&["Movies", "Music"]);
    assert_eq!(go(&mut r, json!({"label": "Music", "select": true})).unwrap()["selected"], true);
    assert_eq!(r.keys, [RIGHT, Key::Select]);
}

#[test]
fn a_target_it_cannot_reach_is_an_answer_and_is_not_selected() {
    let mut r = row(&["Movies", "Music"]);
    let out = go(&mut r, json!({"label": "Zebra", "direction": "right", "select": true})).unwrap();
    assert_eq!((&out["success"], &out["status"], &out["selected"]), (&json!(false), &json!("stuck"), &json!(false)));
    assert!(!r.keys.contains(&Key::Select));
    assert!(out["message"].as_str().unwrap().contains("not on screen in any read"));
}

#[test]
fn a_read_that_fails_midway_says_focus_may_have_moved() {
    let mut r = row(&["Movies", "Music", "Photos"]);
    r.fail_reads_after = Some(1);
    let e = go(&mut r, json!({"label": "Photos"})).unwrap_err();
    assert_eq!(e, "the reader went away (after 1 key presses: focus may have moved)");
}

#[test]
fn a_bad_request_is_refused_by_its_parameters() {
    let refuse = |p: Value| early(Platform::Android, &p).unwrap_err();
    assert!(refuse(json!({})).contains("name the element to focus"));
    assert!(refuse(json!({"label": ""})).contains("non-empty"));
    assert!(refuse(json!({"label": "a", "direction": "in"})).contains("unknown direction"));
    assert!(refuse(json!({"label": "a", "max_steps": 101})).contains("from 1 to 100"));
    assert!(refuse(json!({"label": "a", "max_steps": 0})).contains("from 1 to 100"));
    assert!(refuse(json!({"label": "a", "settle_ms": 5001})).contains("from 0 to 5000"));
    assert!(early(Platform::Ios, &json!({"element_id": "a", "select": true, "direction": "up"})).is_ok());
}
