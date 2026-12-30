use super::*;
use serde_json::json;

use crate::wear_surface::{Act, Request};

/// The change a request asks for.
fn surface(p: serde_json::Value) -> Surface {
    match Request::parse(&p).expect("ok").surface {
        Some(Act::Change(surface)) => surface,
        other => panic!("{p}: {other:?}"),
    }
}

const TILES: &str = include_str!("../../../testdata/wear-surface/tiles-query-services-components-api37.txt");
const COMPLICATIONS: &str = include_str!("../../../testdata/wear-surface/complication-providers-query-services.txt");

const FAVORITES: &str = "com.google.android.contacts/com.google.android.wearable.contacts.tiles.FavoriteContactsTileService";
const SINGLE: &str = "com.google.android.contacts/com.google.android.wearable.contacts.tiles.singlecontact.SingleContactTileService";
const SYSUI: &str = "com.google.android.clockwork.sysui";
const CONTACTS: &str = "com.google.android.contacts/com.google.android.wearable.contacts.complications.ContactsComplicationProviderService";
const BATTERY: &str =
    "com.google.android.clockwork.sysui/com.google.android.clockwork.sysui.experiences.complications.providers.BatteryProviderService";

fn components(ps: &[Provider]) -> Vec<&str> {
    ps.iter().map(|p| p.component.as_str()).collect()
}

#[test]
fn the_queries_name_their_actions() {
    assert_eq!(TILE_QUERY, format!("cmd package query-services --components -a {TILE_ACTION}"));
    assert_eq!(COMPLICATION_QUERY, format!("cmd package query-services -a {COMPLICATION_ACTION}"));
}

#[test]
fn tile_providers_in_the_api37_capture() {
    let tiles = parse_tiles(TILES);
    assert_eq!(components(&tiles), [FAVORITES, SINGLE]);
    assert_eq!(tiles[0].package, "com.google.android.contacts");
    assert_eq!(tiles[0].class, "com.google.android.wearable.contacts.tiles.FavoriteContactsTileService");
}

#[test]
fn tile_output_forms_are_forgiving() {
    let crlf = format!("2 services found:\r\n{}\r\n\r\n", TILES.replace('\n', "\r\n"));
    assert_eq!(components(&parse_tiles(&crlf)), [FAVORITES, SINGLE]);
    for empty in ["", "\n", "0 services found:\n", "No services found\n"] {
        assert!(parse_tiles(empty).is_empty(), "{empty:?}");
    }
    assert_eq!(components(&parse_tiles("com.example/com.example.CaféTile\n")), ["com.example/com.example.CaféTile"]);
    let marked = "com.example/com.example.Cafe\u{301}Tile";
    assert_eq!(components(&parse_tiles(marked)), [marked]);
    // A short class expands against its package, and the long form of the same one is a duplicate.
    let p = parse_tiles("com.ex/.Tile\ncom.ex/com.ex.Tile\n");
    assert_eq!(components(&p), ["com.ex/com.ex.Tile"]);
    assert_eq!(normalize(" com.ex/.Tile "), "com.ex/com.ex.Tile");
    assert_eq!(normalize("not a component"), "not a component");
}

#[test]
fn complication_providers_in_the_api37_capture() {
    let ps = parse_complications(COMPLICATIONS);
    assert_eq!(ps.len(), 14);
    assert_eq!(ps.iter().filter(|p| p.package == SYSUI).count(), 11);
    let contacts = ps.iter().find(|p| p.component == CONTACTS).expect("contacts");
    assert_eq!(contacts.package, "com.google.android.contacts");
    assert_eq!(contacts.class, "com.google.android.wearable.contacts.complications.ContactsComplicationProviderService");
    assert_eq!(
        ps.last().expect("last").component,
        "com.google.android.wearable.media.sessions/com.google.android.clockwork.media.complication.ComplicationProviderService"
    );
    assert!(components(&ps).contains(&BATTERY));
    // The ApplicationInfo rows repeat name= one level deeper: none of them is a provider.
    assert!(!ps.iter().any(|p| p.class.ends_with("ContactsApplication")));
    assert!(parse_complications("No services found\n").is_empty());
}

#[test]
fn an_unknown_id_is_refused_with_the_list() {
    let tiles = parse_tiles(TILES);
    let comps = parse_complications(COMPLICATIONS);
    let tile = |id: &str| surface(json!({"surface": "tile", "id": id}));
    assert_eq!(tile(SINGLE).check_provider(&tiles, &comps), Ok(()));
    let e = tile("com.ex/.Missing").check_provider(&tiles, &comps).expect_err("refused");
    assert!(e.contains("`com.ex/.Missing` isn't a tile provider") && e.contains(&format!("Use one of: {FAVORITES}, {SINGLE}")), "{e}");

    let comp = |id: &str| surface(json!({"surface": "complication", "id": id, "slot": 11, "type": 5}));
    assert_eq!(comp(BATTERY).check_provider(&tiles, &comps), Ok(()));
    // A tile service is not a complication provider.
    let e = comp(FAVORITES).check_provider(&tiles, &comps).expect_err("refused");
    assert!(e.contains("complication provider") && e.contains(BATTERY), "{e}");
    let e = comp(BATTERY).check_provider(&tiles, &[]).expect_err("none");
    assert!(e.contains("none installed"), "{e}");

    let face = surface(json!({"surface": "watch_face", "id": "com.google.wear.offhand"}));
    assert_eq!(face.check_provider(&[], &[]), Ok(()));
}
