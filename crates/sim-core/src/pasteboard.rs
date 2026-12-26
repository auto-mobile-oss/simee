//! What a device's pasteboard holds, from `simctl pbinfo`, and what restoring its text leaves
//! behind (#1174). `type` with `restore_clipboard` on iOS saves the pasteboard's text and puts it
//! back after pasting; this module decides which of the other things the pasteboard held (an image)
//! that loses, so the answer can name them.
//!
//! `pbinfo` prints one line per item and type, `Item <n>: <uniform type>: Promised`, in the order
//! the item lists its types ("Pasteboard is empty." for none). Captured on iOS 26.5 (23F77) and
//! 27.2 (24B8117) with Xcode 27.2: text is `public.utf8-plain-text`, `public.plain-text` and
//! `public.text`; an image is `public.png`; an item with both is `public.png` then
//! `public.utf8-plain-text`. The tests pin those listings.

/// One pasteboard item: the types it holds, in the order `pbinfo` lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The item's number as `pbinfo` prints it.
    pub number: String,
    pub types: Vec<String>,
}

/// The items of a `pbinfo` listing, in order. Lines that aren't `Item <n>: <type>[: <state>]`
/// ("Pasteboard is empty.") are skipped.
pub fn parse_pbinfo(pbinfo: &str) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for line in pbinfo.lines() {
        let Some(rest) = line.trim().strip_prefix("Item ") else { continue };
        let mut parts = rest.splitn(3, ": ");
        let (Some(number), Some(kind)) = (parts.next(), parts.next()) else { continue };
        match items.last_mut() {
            Some(item) if item.number == number => item.types.push(kind.into()),
            _ => items.push(Item { number: number.into(), types: vec![kind.into()] }),
        }
    }
    items
}

/// Whether a type is plain text, the one kind `simctl pbpaste` reads and `pbcopy` writes.
pub fn is_text_type(kind: &str) -> bool {
    matches!(kind, "public.text" | "public.plain-text" | "public.utf8-plain-text" | "public.utf16-plain-text")
}

/// The types restoring the pasteboard's text loses: every type that isn't plain text, of every
/// item, in order. A mixed item (text and an image) loses its image while its text comes back; an
/// item with no text loses all its types.
pub fn lost_types(items: &[Item]) -> Vec<String> {
    items.iter().flat_map(|i| i.types.iter()).filter(|t| !is_text_type(t)).cloned().collect()
}

/// [`lost_types`] of a `pbinfo` listing. Output with no items that isn't "Pasteboard is empty."
/// (or blank) isn't understood, so what the pasteboard held is unknown: an error, never "nothing lost".
pub fn lost_types_in(pbinfo: &str) -> Result<Vec<String>, String> {
    let items = parse_pbinfo(pbinfo);
    let text = pbinfo.trim();
    if items.is_empty() && !text.is_empty() && text != "Pasteboard is empty." {
        return Err(format!("simctl pbinfo: unrecognized output: {}", text.lines().next().unwrap_or("")));
    }
    Ok(lost_types(&items))
}

/// The link in a `public.url` item's data. iOS writes a property list of the link, the URL it is
/// relative to (empty for a whole one) and its details (`{title}`); a Mac app writes the text. None
/// for a relative link, which on its own names nothing.
pub fn link(data: &[u8]) -> Option<String> {
    use crate::plist::binary;
    let link = match binary::read(data) {
        Ok(held) => held.as_array()?.first()?.as_str()?.to_owned(),
        Err(_) => String::from_utf8(data.to_vec()).ok()?,
    };
    let scheme = link.split_once(':')?.0;
    (scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)))
        .then_some(link)
}

/// What `clipboard_get` answers of an iOS pasteboard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Held {
    /// Its plain text: empty when it holds none.
    pub text: String,
    /// Its link, where the backend can read one (`simctl` can't).
    pub url: Option<String>,
    /// The types it holds besides plain text, each once: a copied link or image leaves no text, and
    /// this is what tells it from an empty pasteboard (#5321).
    pub types: Vec<String>,
}

impl Held {
    /// `{text}`, with `url` and `types` when there are any.
    pub fn json(&self) -> serde_json::Value {
        let mut out = serde_json::json!({ "text": self.text });
        if let Some(url) = &self.url {
            out["url"] = url.as_str().into();
        }
        let mut types: Vec<&str> = Vec::new();
        for t in &self.types {
            if !types.contains(&t.as_str()) {
                types.push(t);
            }
        }
        if !types.is_empty() {
            out["types"] = types.into();
        }
        out
    }
}

/// What `type`'s `restore_clipboard` did to the pasteboard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Restore {
    /// The types that were not put back: known from `pbinfo`.
    pub lost: Vec<String>,
    /// Why `pbinfo` couldn't tell what the pasteboard held, when it couldn't. Then what it held
    /// beyond its text is unknown, and `lost` doesn't say. The text itself is always put back (a
    /// call that can't read or restore it is an error).
    pub reason: Option<String>,
}

impl Restore {
    /// Everything on the pasteboard came back: its text was all it held.
    pub fn complete(&self) -> bool {
        self.lost.is_empty() && self.reason.is_none()
    }

    /// What to tell the caller about the part that wasn't put back, when there is one.
    pub fn note(&self) -> Option<String> {
        if self.complete() {
            return None;
        }
        let mut note = String::from("only the old pasteboard's text was put back");
        if !self.lost.is_empty() {
            note.push_str(&format!("; its other types ({}) are gone", self.lost.join(", ")));
        }
        if let Some(reason) = &self.reason {
            note.push_str(&format!("; what else it held is unknown: {reason}"));
        }
        Some(note)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// `simctl pbinfo` on iOS 26.5 and 27.2 (Xcode 27.2), the pasteboard set with `simctl pbcopy`.
    const TEXT: &str = "Item 1: public.utf8-plain-text: Promised\nItem 1: public.plain-text: Promised\nItem 1: public.text: Promised\n";
    /// An image set by an app (`UIPasteboard.items = [["public.png": data]]`).
    const IMAGE: &str = "Item 1: public.png: Promised\n";
    /// An item holding an image and text (`public.png` and `public.utf8-plain-text` in one item).
    const MIXED: &str = "Item 1: public.png: Promised\nItem 1: public.utf8-plain-text: Promised\n";
    const EMPTY: &str = "Pasteboard is empty.\n";

    #[test]
    fn text_is_one_item_of_three_text_types() {
        let items = parse_pbinfo(TEXT);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].types, ["public.utf8-plain-text", "public.plain-text", "public.text"]);
        assert!(lost_types(&items).is_empty());
    }

    #[test]
    fn a_links_data_is_a_property_list_or_its_text() {
        use crate::plist::binary::{Plist, write};
        let list = |link: &str, base: &str| {
            let title = Plist::Dict(vec![("title".into(), Plist::String("Example Domain".into()))]);
            write(&Plist::Array(vec![Plist::String(link.into()), Plist::String(base.into()), title])).unwrap()
        };
        // What Safari's Copy left on iOS 27.2, read back from the host pasteboard (#5321).
        let safari = b"bplist00\xa3\x01\x02\x03_\x10\x14https://example.com/P\xd1\x04\x05Utitle^Example Domain\
            \x08\x0c#$'-\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0<";
        assert_eq!(safari.len(), 98);
        assert_eq!(link(safari).as_deref(), Some("https://example.com/"));
        assert_eq!(link(&list("mailto:a@example.com", "")).as_deref(), Some("mailto:a@example.com"));
        assert_eq!(link(b"https://example.com/a").as_deref(), Some("https://example.com/a"));
        assert_eq!(link(&list("a/b", "https://example.com/")), None, "relative");
        assert_eq!(link(b""), None);
        assert_eq!(link(b"\xff\xfe"), None);
        assert_eq!(link(b"bplist00"), None);
    }

    #[test]
    fn a_copied_link_is_told_from_an_empty_pasteboard() {
        // Safari's share sheet > Copy on iOS 27.2: one item, one type, no text (#5321).
        let types = lost_types_in("Item 1: public.url: Promised\n").unwrap();
        let link = Held { text: String::new(), url: Some("https://example.com/".into()), types };
        assert_eq!(link.json(), serde_json::json!({"text": "", "url": "https://example.com/", "types": ["public.url"]}));
        let empty = Held { types: lost_types_in(EMPTY).unwrap(), ..Held::default() };
        assert_eq!(empty.json(), serde_json::json!({"text": ""}));
        let two = Held { text: "a".into(), url: None, types: vec!["public.png".into(), "public.png".into()] };
        assert_eq!(two.json(), serde_json::json!({"text": "a", "types": ["public.png"]}), "each type once");
    }

    #[test]
    fn an_image_item_loses_its_type() {
        assert_eq!(parse_pbinfo(IMAGE), [Item { number: "1".into(), types: vec!["public.png".into()] }]);
        assert_eq!(lost_types_in(IMAGE).unwrap(), ["public.png"]);
    }

    #[test]
    fn a_mixed_item_loses_its_image_and_keeps_its_text() {
        let items = parse_pbinfo(MIXED);
        assert_eq!(items.len(), 1, "one item with two types, not two items");
        assert_eq!(lost_types(&items), ["public.png"]);
    }

    #[test]
    fn items_are_told_apart_by_their_number() {
        let two = "Item 1: public.png: Promised\nItem 2: public.utf8-plain-text: Promised\nItem 3: public.jpeg: Promised\n";
        assert_eq!(parse_pbinfo(two).len(), 3);
        assert_eq!(lost_types_in(two).unwrap(), ["public.png", "public.jpeg"]);
    }

    #[test]
    fn an_empty_pasteboard_and_other_lines_hold_nothing() {
        assert!(parse_pbinfo(EMPTY).is_empty());
        assert!(parse_pbinfo("").is_empty());
        assert!(parse_pbinfo("garbage\nItem\nItem 1\n").is_empty());
        assert_eq!(lost_types_in(EMPTY), Ok(vec![]));
        assert_eq!(lost_types_in(""), Ok(vec![]));
    }

    #[test]
    fn unrecognized_output_is_unknown_not_a_complete_restore() {
        let err = lost_types_in("Pasteboard has 3 things\n").unwrap_err();
        assert!(err.contains("unrecognized output"), "{err}");
    }

    #[test]
    fn a_complete_restore_has_no_note() {
        let ok = Restore::default();
        assert!(ok.complete());
        assert_eq!(ok.note(), None);
    }

    #[test]
    fn the_note_names_what_was_lost_and_why_it_is_unknown() {
        let lost = Restore { lost: vec!["public.png".into()], reason: None };
        assert_eq!(lost.note().unwrap(), "only the old pasteboard's text was put back; its other types (public.png) are gone");
        let unknown = Restore { lost: vec![], reason: Some("simctl pbinfo: boom".into()) };
        assert!(!unknown.complete());
        assert_eq!(
            unknown.note().unwrap(),
            "only the old pasteboard's text was put back; what else it held is unknown: simctl pbinfo: boom"
        );
    }
}
