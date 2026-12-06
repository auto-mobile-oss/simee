use super::*;

/// An observation as the server writes it: a launcher window, the IME over it, and a status bar.
const OBSERVE: &str = r#"{"t":"observe","seq":7,"up":123456,"ms":9,"api":36,
 "displays":[{"id":0,"w":1080,"h":2400,"rot":0,"dpi":420,"name":"Built-in Screen"}],
 "focus":{"input":{"w":12,"k":"a1"},"a11y":null},"ime":40,
 "windows":[
  {"id":40,"type":"input_method","layer":3,"b":[0,1500,1080,2400],"active":false,"focused":false,"display":0,"pkg":"com.google.android.inputmethod.latin","title":"Gboard",
   "root":{"k":"i0","cls":"android.widget.FrameLayout","f":4608,"b":[0,1500,1080,2400],
     "c":[{"k":"i1","cls":"android.widget.FrameLayout","desc":"q","f":2101761,"a":["click"],"b":[0,1600,108,1700]}]}},
  {"id":12,"type":"application","layer":1,"b":[0,0,1080,2400],"active":true,"focused":true,"display":0,"pkg":"com.example","title":"Form",
   "root":{"k":"r","cls":"android.widget.FrameLayout","f":4608,"b":[0,0,1080,2400],
     "c":[{"k":"a1","cls":"android.widget.EditText","text":"jo","hint":"Name","id":"com.example:id/name","f":6669,"a":["click","set_text"],"it":1,"b":[40,200,1040,300]},
          {"k":"a2","cls":"android.widget.CheckBox","text":"Agree","f":4805,"a":["click"],"b":[40,320,1040,420]},
          {"k":"a3","cls":"android.widget.TextView","text":"Title","f":12800,"b":[40,100,1040,180]},
          {"k":"a4","cls":"android.widget.SeekBar","f":4608,"range":[0,0,100,30],"a":["set_progress"],"b":[40,440,1040,500]}]}},
  {"id":2,"type":"system","layer":2,"b":[0,0,1080,80],"active":false,"focused":false,"display":0,"pkg":"com.android.systemui","title":"StatusBar","root":null}
 ]}"#;

fn observation() -> Observation {
    match Message::parse(OBSERVE.as_bytes()).expect("observe") {
        Message::Observe(s) => s,
        other => panic!("not an observe: {other:?}"),
    }
}

fn node_mut<'a>(s: &'a mut Observation, w: i32, k: &str) -> &'a mut WireNode {
    fn find<'a>(n: &'a mut WireNode, k: &str) -> Option<&'a mut WireNode> {
        if n.k == k {
            return Some(n);
        }
        n.c.iter_mut().find_map(|c| find(c, k))
    }
    let window = s.windows.iter_mut().find(|x| x.meta.id == w).expect("window");
    find(window.root.as_mut().expect("root"), k).expect("node")
}

#[test]
fn frames_split_anywhere_and_come_back_whole() {
    let mut bytes = encode_frame(b"{\"t\":\"pong\",\"up\":1}").expect("frame");
    bytes.extend(encode_frame(b"").expect("frame"));
    bytes.extend(encode_frame("é".as_bytes()).expect("frame"));
    for cut in 0..bytes.len() {
        let mut r = FrameReader::new();
        let mut got = Vec::new();
        for part in [&bytes[..cut], &bytes[cut..]] {
            r.push(part);
            while let Some(f) = r.next_frame().expect("frame") {
                got.push(f);
            }
        }
        assert_eq!(got, [b"{\"t\":\"pong\",\"up\":1}".to_vec(), Vec::new(), "é".as_bytes().to_vec()], "cut at {cut}");
        assert_eq!(r.pending(), 0);
    }
}

#[test]
fn a_frame_past_the_limit_is_not_this_protocol() {
    let mut r = FrameReader::new();
    r.push(&u32::MAX.to_be_bytes());
    let err = r.next_frame().expect_err("too long");
    assert!(err.contains("isn't the simee-ui server"), "{err}");
    let mut short = FrameReader::new();
    short.push(&[0, 0]);
    assert_eq!(short.next_frame(), Ok(None), "half a length is not a frame yet");
}

#[test]
fn a_body_past_the_limit_is_refused_not_truncated() {
    let err = encode_frame(&vec![b' '; MAX_FRAME + 1]).expect_err("past the limit");
    assert!(err.contains("the largest is"), "{err}");
}

#[test]
fn requests_are_one_op_each() {
    let mut r = FrameReader::new();
    r.push(&Request::Watch.frame());
    let body = r.next_frame().expect("ok").expect("frame");
    assert_eq!(serde_json::from_slice::<Value>(&body).expect("json"), json!({"op": "watch"}));
    let ops: Vec<&str> = [Request::Observe, Request::Watch, Request::Unwatch, Request::Ping, Request::Release].map(Request::op).into();
    assert_eq!(ops, ["observe", "watch", "unwatch", "ping", "release"]);
}

#[test]
fn an_observe_frame_reads_every_field() {
    let s = observation();
    assert_eq!((s.head.seq, s.head.up, s.head.ms, s.head.api), (7, 123456, 9, 36));
    assert_eq!(s.head.displays, [Display { id: 0, w: 1080, h: 2400, rot: 0, dpi: 420, name: Some("Built-in Screen".into()) }]);
    assert_eq!(s.head.focus.input, Some(NodeRef { w: 12, k: "a1".into() }));
    assert_eq!(s.head.focus.a11y, None);
    assert_eq!(s.head.ime, Some(40));
    assert_eq!(s.windows.iter().map(|w| w.meta.kind.as_str()).collect::<Vec<_>>(), ["input_method", "application", "system"]);
    assert!(s.windows[2].root.is_none());
    let field = node_mut(&mut s.clone(), 12, "a1").clone();
    assert_eq!(field.hint.as_deref(), Some("Name"));
    assert!(field.has(flag::EDITABLE) && field.has(flag::FOCUSED) && field.has(flag::ENABLED));
    assert_eq!(field.it, Some(1));
    let seek = node_mut(&mut s.clone(), 12, "a4").clone();
    assert_eq!(seek.range, Some([0.0, 0.0, 100.0, 30.0]));
}

#[test]
fn errors_and_small_answers_parse() {
    let busy = br#"{"t":"error","code":"busy","msg":"another UiAutomation client holds it"}"#;
    assert_eq!(Message::parse(busy), Ok(Message::Error { code: "busy".into(), msg: "another UiAutomation client holds it".into() }));
    assert_eq!(Message::parse(br#"{"t":"pong","up":5}"#), Ok(Message::Pong { up: 5 }));
    assert_eq!(Message::parse(br#"{"t":"released"}"#), Ok(Message::Released));
    assert_eq!(Message::parse(br#"{"t":"unwatched"}"#), Ok(Message::Unwatched));
    let err = Message::parse(b"{\"t\":\"nope\"}").expect_err("unknown");
    assert!(err.contains("can't read"), "{err}");
}

#[test]
fn a_screen_gives_back_the_observation_it_was_made_from() {
    let s = observation();
    assert_eq!(Screen::new(&s).observation(), s);
}

/// The changes `watch` sees: text typed, a node moved, one added and one removed, a window gone
/// and one opened, focus and the IME changing.
fn changed(base: &Observation) -> Observation {
    let mut s = base.clone();
    s.head.seq = 9;
    s.head.up += 300;
    node_mut(&mut s, 12, "a1").text = Some("joe".into());
    node_mut(&mut s, 12, "a2").b = [40, 330, 1040, 430];
    let root = node_mut(&mut s, 12, "r");
    root.c.retain(|c| c.k != "a3");
    root.c.push(WireNode {
        k: "a5".into(),
        cls: Some("android.widget.Button".into()),
        text: Some("Send".into()),
        f: flag::CLICKABLE | flag::ENABLED,
        b: [40, 520, 1040, 620],
        ..WireNode::default()
    });
    s.windows.retain(|w| w.meta.id != 40);
    s.head.ime = None;
    s.head.focus.input = None;
    s.windows.push(Window {
        meta: WindowMeta {
            id: 50,
            kind: "system".into(),
            layer: 5,
            b: [0, 0, 1080, 2400],
            active: false,
            focused: false,
            display: 0,
            pkg: Some("com.android.systemui".into()),
            title: Some("Notification shade".into()),
            a11y_focused: false,
            pip: false,
        },
        root: Some(WireNode {
            k: "s".into(),
            cls: Some("android.widget.FrameLayout".into()),
            b: [0, 0, 1080, 2400],
            ..WireNode::default()
        }),
    });
    s
}

#[test]
fn a_diff_carries_only_what_changed_and_applies_to_its_base() {
    let base = observation();
    let next = changed(&base);
    let (a, b) = (Screen::new(&base), Screen::new(&next));
    let diff = a.diff(&b);
    assert_eq!((diff.base, diff.head.seq), (7, 9));
    assert_eq!(diff.gone, [40]);
    assert_eq!(diff.order, [12, 2, 50]);
    assert_eq!(diff.windows.iter().map(|w| w.meta.id).collect::<Vec<_>>(), [50], "only the new window's fields");
    let upserts: Vec<&str> = diff.nodes.iter().map(|n| n.node.k.as_str()).collect();
    assert_eq!(upserts, ["a1", "a2", "a5", "r", "s"], "edited, moved, added, the parent whose children changed, the new window's root");
    assert_eq!(diff.drop, [NodeRef { w: 12, k: "a3".into() }]);
    let mut screen = a.clone();
    screen.apply(&diff).expect("apply");
    assert_eq!(screen.observation(), next);
    assert_eq!(screen.seq(), 9);
    // Over the wire and back, as the server sends it.
    let json = serde_json::to_value(Message::Diff(diff.clone())).expect("json");
    assert_eq!(json["t"], "diff");
    assert_eq!(Message::parse(json.to_string().as_bytes()), Ok(Message::Diff(diff)));
}

#[test]
fn nothing_changed_is_an_empty_diff() {
    let s = observation();
    let mut later = s.clone();
    later.head.seq = 8;
    let diff = Screen::new(&s).diff(&Screen::new(&later));
    assert!(diff.windows.is_empty() && diff.nodes.is_empty() && diff.drop.is_empty() && diff.gone.is_empty());
}

#[test]
fn a_diff_for_another_frame_or_unknown_nodes_is_refused_and_changes_nothing() {
    let base = observation();
    let mut screen = Screen::new(&base);
    let mut diff = screen.diff(&Screen::new(&changed(&base)));
    diff.base = 6;
    let err = screen.apply(&diff).expect_err("stale");
    assert!(err.contains("frame 6") && err.contains("frame 7"), "{err}");
    diff.base = 7;
    diff.nodes.retain(|n| n.node.k != "a5");
    let err = screen.apply(&diff).expect_err("dangling");
    assert!(err.contains("a5") && err.contains("never described"), "{err}");
    diff.nodes.push(NodeUpsert { w: 99, node: WireNode { k: "x".into(), ..WireNode::default() }, ck: Vec::new() });
    assert!(screen.apply(&diff).expect_err("no window").contains("window 99"));
    assert_eq!(screen.observation(), base, "a refused diff leaves the screen as it was");
}

/// The diff exactly as `SimeeUi.java` writes one (members in its order, `r` for the root key).
#[test]
fn the_servers_diff_text_applies() {
    let base = observation();
    let text = r#"{"t":"diff","seq":8,"up":123700,"ms":6,"api":36,"displays":[{"id":0,"w":1080,"h":2400,"rot":0,"dpi":420,"name":"Built-in Screen"}],
      "focus":{"input":{"w":12,"k":"a1"},"a11y":null},"ime":40,"base":7,"order":[40,12,2],
      "windows":[{"id":2,"type":"system","layer":2,"b":[0,0,1080,80],"active":false,"focused":false,"display":0,"pkg":"com.android.systemui","title":"StatusBar","r":"sb"}],
      "gone":[],
      "nodes":[{"w":12,"k":"a1","cls":"android.widget.EditText","text":"joe","hint":"Name","id":"com.example:id/name","f":6669,"a":["click","set_text"],"it":1,"b":[40,200,1040,300],"ck":[]},
               {"w":2,"k":"sb","cls":"android.widget.FrameLayout","f":4608,"b":[0,0,1080,80],"ck":[]}],
      "drop":[]}"#;
    let Message::Diff(diff) = Message::parse(text.as_bytes()).expect("diff") else { panic!("not a diff") };
    let mut screen = Screen::new(&base);
    screen.apply(&diff).expect("apply");
    let after = screen.observation();
    assert_eq!(after.windows[2].root.as_ref().map(|r| r.k.as_str()), Some("sb"));
    let field = &after.windows[1].root.as_ref().expect("root").c[0];
    assert_eq!(field.text.as_deref(), Some("joe"));
}

#[test]
fn an_observation_maps_onto_the_shared_tree() {
    let tree = to_a11y(&observation());
    assert_eq!(tree.role, Role::Application);
    assert_eq!(tree.bounds, Some(Bounds { x: 0, y: 0, width: 1080, height: 2400 }));
    assert_eq!(tree.native["package"], "com.example");
    // Bottom window first: the app (layer 1), the status bar (2), the IME (3) on top.
    let kinds: Vec<&str> = tree.children.iter().map(|w| w.native["window_type"].as_str().unwrap_or_default()).collect();
    assert_eq!(kinds, ["application", "system", "input_method"]);
    assert_eq!(tree.children[2].native["ime"], true);
    assert_eq!(tree.children[2].label.as_deref(), Some("Gboard"));
    let app = &tree.children[0].children[0];
    // Reading order: the title (y 100) before the field (y 200).
    let labels: Vec<Option<&str>> = app.children.iter().map(|c| c.label.as_deref()).collect();
    assert_eq!(labels, [Some("Title"), None, Some("Agree"), None]);
    let field = &app.children[1];
    assert_eq!((field.role, field.value.as_deref(), field.hint.as_deref()), (Role::TextField, Some("jo"), Some("Name")));
    assert_eq!(field.identifier.as_deref(), Some("com.example:id/name"));
    assert_eq!(field.focused, Some(true));
    assert_eq!(field.checked, None, "a field isn't checkable");
    assert_eq!(field.native["package"], "com.example");
    assert_eq!(field.native["key"], "a1");
    let check = &app.children[2];
    assert_eq!((check.role, check.checked), (Role::Checkbox, Some(true)));
    assert_eq!(app.children[0].heading, Some(true));
    assert_eq!(app.children[3].native["range"]["current"], 30.0);
    assert_eq!(app.children[3].role, Role::Slider);
    // Ids are paths and order counts the whole tree.
    assert_eq!(tree.id, "0");
    assert_eq!(field.id, "0.0.0.1");
    // Hit-testing finds the IME's key over the app.
    let path = super::super::hit(&tree, 50, 1650).expect("hit");
    assert_eq!(path.last().and_then(|n| n.label.as_deref()), Some("q"));
}
