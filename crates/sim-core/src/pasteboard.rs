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

/// [`lost_types`] of a `pbinfo` listing.
pub fn lost_types_in(pbinfo: &str) -> Vec<String> {
    lost_types(&parse_pbinfo(pbinfo))
}

/// What `type`'s `restore_clipboard` did to the pasteboard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Restore {
    /// The old text was put back.
    pub restored: bool,
    /// The types that were not put back: known from `pbinfo`.
    pub lost: Vec<String>,
    /// Why the pasteboard's contents couldn't be saved or checked, when they couldn't. Then what
    /// the pasteboard held beyond its text is unknown, and `lost` doesn't say.
    pub reason: Option<String>,
}

impl Restore {
    /// Everything on the pasteboard came back: its text was all it held.
    pub fn complete(&self) -> bool {
        self.restored && self.lost.is_empty() && self.reason.is_none()
    }

    /// What to tell the caller about the part that wasn't put back, when there is one.
    pub fn note(&self) -> Option<String> {
        if self.complete() {
            return None;
        }
        let mut note = String::new();
        if !self.restored {
            note.push_str("the old pasteboard was not put back");
        } else {
            note.push_str("only the old pasteboard's text was put back");
        }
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
    fn an_image_item_loses_its_type() {
        assert_eq!(parse_pbinfo(IMAGE), [Item { number: "1".into(), types: vec!["public.png".into()] }]);
        assert_eq!(lost_types_in(IMAGE), ["public.png"]);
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
        assert_eq!(lost_types_in(two), ["public.png", "public.jpeg"]);
    }

    #[test]
    fn an_empty_pasteboard_and_other_lines_hold_nothing() {
        assert!(parse_pbinfo(EMPTY).is_empty());
        assert!(parse_pbinfo("").is_empty());
        assert!(parse_pbinfo("garbage\nItem\nItem 1\n").is_empty());
        assert!(lost_types_in(EMPTY).is_empty());
    }

    #[test]
    fn a_complete_restore_has_no_note() {
        let ok = Restore { restored: true, ..Restore::default() };
        assert!(ok.complete());
        assert_eq!(ok.note(), None);
    }

    #[test]
    fn the_note_names_what_was_lost_and_why_it_is_unknown() {
        let lost = Restore { restored: true, lost: vec!["public.png".into()], reason: None };
        assert_eq!(lost.note().unwrap(), "only the old pasteboard's text was put back; its other types (public.png) are gone");
        let unknown = Restore { restored: true, lost: vec![], reason: Some("simctl pbinfo: boom".into()) };
        assert!(!unknown.complete());
        assert_eq!(
            unknown.note().unwrap(),
            "only the old pasteboard's text was put back; what else it held is unknown: simctl pbinfo: boom"
        );
        let none = Restore { restored: false, lost: vec![], reason: Some("x".into()) };
        assert!(none.note().unwrap().starts_with("the old pasteboard was not put back"));
    }
}
