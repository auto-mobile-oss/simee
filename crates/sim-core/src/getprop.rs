//! `getprop` (#2474): Android's system properties from the bare `getprop` listing (`[key]: [value]`
//! per property). One call reads them all and the caller's keys are picked here, so no caller
//! text reaches the guest's shell. A value can span lines (a certificate fingerprint list, a
//! multi-line `ro.build.description` on some OEM images): its continuation lines run to the one
//! that ends in `]`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// The listing as a map, sorted by key. Lines that aren't a property are skipped.
pub fn parse(out: &str) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    let mut open: Option<(String, String)> = None;
    for line in out.lines() {
        if let Some((key, mut value)) = open.take() {
            value.push('\n');
            match line.strip_suffix(']') {
                Some(last) => {
                    value.push_str(last);
                    props.insert(key, value);
                }
                None => {
                    value.push_str(line);
                    open = Some((key, value));
                }
            }
            continue;
        }
        let Some((key, value)) = line.strip_prefix('[').and_then(|l| l.split_once("]: [")) else { continue };
        match value.strip_suffix(']') {
            Some(value) => {
                props.insert(key.to_owned(), value.to_owned());
            }
            None => open = Some((key.to_owned(), value.to_owned())),
        }
    }
    props
}

/// `getprop`'s result: `{count, properties: {key: value|null}, missing?: [key]}`. With `keys`, one
/// entry per key asked, null (and listed in `missing`) for a property the device doesn't have;
/// without, every property. A property the device sets to an empty string is `""`, not missing.
pub fn to_json(props: &BTreeMap<String, String>, keys: Option<&[String]>) -> Value {
    match keys {
        None => json!({"count": props.len(), "properties": props}),
        Some(keys) => {
            let picked: BTreeMap<&String, Option<&String>> = keys.iter().map(|k| (k, props.get(k))).collect();
            let missing: Vec<&String> = picked.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| *k).collect();
            json!({"count": picked.len() - missing.len(), "properties": picked, "missing": missing})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "[dalvik.vm.heapsize]: [512m]\n[ro.build.type]: [userdebug]\n[ro.build.version.sdk]: [36]\n[persist.sys.empty]: []\n[ro.multi]: [a\nb\nc]\n[ro.has]: [x]: [y]\nnoise line\n";

    #[test]
    fn every_property_parses_with_empty_and_multiline_values() {
        let p = parse(DUMP);
        assert_eq!(p.len(), 6);
        assert_eq!(p["ro.build.type"], "userdebug");
        assert_eq!(p["persist.sys.empty"], "");
        assert_eq!(p["ro.multi"], "a\nb\nc");
        // A value with its own `]: [` keeps it: the key ends at the first one.
        assert_eq!(p["ro.has"], "x]: [y");
    }

    #[test]
    fn keys_pick_values_and_name_what_is_missing() {
        let p = parse(DUMP);
        let keys = ["ro.build.version.sdk", "ro.nope", "persist.sys.empty"].map(String::from);
        let v = to_json(&p, Some(&keys));
        assert_eq!(v["properties"]["ro.build.version.sdk"], "36");
        assert_eq!(v["properties"]["ro.nope"], Value::Null);
        assert_eq!(v["properties"]["persist.sys.empty"], "");
        assert_eq!((v["count"].as_u64(), &v["missing"]), (Some(2), &json!(["ro.nope"])));
        let all = to_json(&p, None);
        assert_eq!(all["count"], 6);
        assert!(all.get("missing").is_none());
    }

    #[test]
    fn an_unterminated_value_at_the_end_is_dropped() {
        assert!(parse("[ro.a]: [1\n2").is_empty());
    }
}
