use serde_json::json;

use super::*;

fn stamp(epoch: &str, seq: u64) -> Stamp {
    Stamp { epoch: epoch.into(), seq }
}

#[test]
fn a_frame_is_named_by_its_epoch_and_seq_or_as_autos_token() {
    assert_eq!(Stamp::parse(None), Ok(None));
    assert_eq!(Stamp::parse(Some(&json!(null))), Ok(None));
    assert_eq!(Stamp::parse(Some(&json!({"epoch": "9c41", "seq": 42}))), Ok(Some(stamp("9c41", 42))));
    assert_eq!(Stamp::parse(Some(&json!("9c41:42"))), Ok(Some(stamp("9c41", 42))));
    // The last `:` splits, so an epoch that holds one survives.
    assert_eq!(Stamp::parse(Some(&json!("a:b:7"))), Ok(Some(stamp("a:b", 7))));
}

#[test]
fn a_frame_that_names_no_read_is_refused_before_anything_is_sent() {
    for bad in [
        json!({"epoch": "9c41"}),
        json!({"seq": 1}),
        json!({"epoch": "", "seq": 1}),
        json!({"epoch": 7, "seq": 1}),
        json!({"epoch": "9c41", "seq": -1}),
        json!({"epoch": "9c41", "seq": "1"}),
        json!({"epoch": "9c41", "seq": 1, "extra": true}),
        json!("9c41"),
        json!(":3"),
        json!("9c41:x"),
        json!(5),
        json!(true),
    ] {
        let e = Stamp::parse(Some(&bad)).expect_err(&bad.to_string());
        assert!(e.starts_with("`frame` is {epoch, seq}"), "{bad}: {e}");
    }
}

#[test]
fn an_observe_frames_stamp_is_read_back() {
    assert_eq!(Stamp::of_frame(&json!({"frame": "observe", "epoch": "9c41", "seq": 3})), Some(stamp("9c41", 3)));
    assert_eq!(Stamp::of_frame(&json!({"frame": "observe"})), None);
    assert_eq!(stamp("9c41", 3).to_json(), json!({"epoch": "9c41", "seq": 3}));
}

#[test]
fn the_refusal_is_autos() {
    assert_eq!(stale_message("tap"), "Stale frame context for input/tap; observe a fresh frame before retrying");
    assert_eq!(stale_message("swipe"), "Stale frame context for input/swipe; observe a fresh frame before retrying");
}

#[test]
fn stock_reads_are_remembered_per_device_and_the_oldest_forgotten() {
    let mut prints = Prints::new();
    prints.record("emulator-5554", stamp("e", 1), 11);
    prints.record("emulator-5556", stamp("e", 1), 22);
    assert_eq!(prints.get("emulator-5554", &stamp("e", 1)), Some(11));
    assert_eq!(prints.get("emulator-5556", &stamp("e", 1)), Some(22));
    assert_eq!(prints.get("emulator-5554", &stamp("e", 2)), None, "a read never made");
    assert_eq!(prints.get("emulator-5554", &stamp("other", 1)), None, "another process's epoch");
    for seq in 2..=40 {
        prints.record("emulator-5554", stamp("e", seq), seq);
    }
    assert_eq!(prints.get("emulator-5554", &stamp("e", 1)), None, "forgotten past the bound");
    assert_eq!(prints.get("emulator-5554", &stamp("e", 40)), Some(40));
    assert!(prints.rows.len() <= KEPT);
}
