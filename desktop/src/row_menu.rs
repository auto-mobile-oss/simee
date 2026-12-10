//! The row menu (#2021): the in-window card a right click, Shift+F10 or the Menu key opens on a
//! row of the Logs and Network panes and the Recordings list, drawn the way the device menu
//! ([`crate::device_menu`]) draws its own: the same card, the same lines, an item's letter picks it
//! while the menu is open, Escape or a press outside closes it. Rune turns Shift+F10 and the Menu
//! key on a focused element into the secondary press the row already handles, so every host
//! reaches the menu through one `on_secondary_press` and the row only has to be focusable.
//!
//! The menu knows nothing of what a row is. A pane keeps an [`Open`] (its row's identity, the
//! element the card hangs under and the [`Item`]s the row allows now) in its own state, builds the
//! card with [`card`] and does what a pick says in the `pick` function it passes. Anything that
//! destroys data goes through [`crate::palette::confirm`], whose buttons follow the host's order
//! ([`crate::palette::dialog_buttons`]).

use rune::tok::{Theme, radius, type_};
use rune::{Align, El, Icon, Key, KeyEvent, Side, Tx, row, text};

use crate::device_menu::{card, error_color, hint};

/// One item of a row's menu.
#[derive(Clone)]
pub struct Item {
    /// The item's key part and what the pane's `pick` is told: `copy-line`.
    pub id: &'static str,
    pub label: String,
    /// The letter that picks it while the menu is open.
    pub letter: char,
    pub icon: &'static Icon,
    /// Why it can't be picked now (dimmed, with this as its tooltip); `None` when it can.
    pub why: Option<String>,
    /// Drawn in red: it destroys something (after a confirmation).
    pub destructive: bool,
}

impl Item {
    pub fn new(id: &'static str, label: impl Into<String>, letter: char, icon: &'static Icon) -> Item {
        Item { id, label: label.into(), letter, icon, why: None, destructive: false }
    }

    /// Dims the item with `why` when there is a reason, else leaves it.
    pub fn unless(mut self, why: Option<String>) -> Item {
        self.why = why;
        self
    }

    pub fn destructive(mut self) -> Item {
        self.destructive = true;
        self
    }

    pub fn enabled(&self) -> bool {
        self.why.is_none()
    }
}

/// A menu that is open: the row it is for (`T`, whatever the pane identifies a row by), the key of
/// the element it hangs under, and its items as they were when it opened.
#[derive(Clone)]
pub struct Open<T> {
    pub target: T,
    pub anchor: String,
    pub items: Vec<Item>,
}

impl<T> Open<T> {
    /// The item `id`, if the menu has it and it can be picked.
    pub fn pickable(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id && i.enabled())
    }
}

/// The key of an item in the menu `prefix`: `logs-row-menu-copy-line`.
pub fn item_key(prefix: &str, id: &str) -> String {
    format!("{prefix}-{id}")
}

/// Whether no two items share a letter: the letters are how the menu is driven from the keyboard.
pub fn letters_distinct(items: &[Item]) -> bool {
    items.iter().enumerate().all(|(i, a)| items[..i].iter().all(|b| !b.letter.eq_ignore_ascii_case(&a.letter)))
}

/// Whether `t` is a dark theme: its ink is lighter than its ground. The panes draw with a `Theme`
/// and no flag, and the red of a destructive item follows the theme.
pub fn dark_of(t: Theme) -> bool {
    let luma = |c: rune::Color| c.r + c.g + c.b;
    luma(t.text) > luma(t.bg)
}

/// The card, under `anchor`, over the window. A pick, a press outside or Escape closes it; an
/// item's letter picks it, and the arrow keys move between items (the first that can be picked has
/// the focus). `pick` gets the item's id; the pane closes the menu there, as it knows what else
/// the pick changes. `close` is what a press outside and Escape do.
pub fn card_for<S: 'static>(
    prefix: &str,
    label: String,
    anchor: &str,
    items: &[Item],
    t: Theme,
    pick: fn(&mut S, &'static str, &mut Tx),
    close: fn(&mut S),
) -> El {
    debug_assert!(letters_distinct(items), "two items share a letter");
    let letters: Vec<(char, &'static str)> = items.iter().filter(|i| i.enabled()).map(|i| (i.letter.to_ascii_lowercase(), i.id)).collect();
    let mut menu = card(rune::col().key(prefix.to_owned()).label(label), t)
        .anchored(anchor.to_owned(), Side::Bottom, Align::Start, 4.0)
        .focus_group()
        .modal(true, close)
        .on_key(move |s: &mut S, k: &KeyEvent, tx: &mut Tx| {
            if k.mods.cmd || k.mods.ctrl || k.mods.alt {
                return false;
            }
            let Key::Text(typed) = &k.key else { return false };
            let mut chars = typed.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return false };
            if let Some((_, id)) = letters.iter().find(|(l, _)| *l == c.to_ascii_lowercase()) {
                pick(s, id, tx);
            }
            // Every other letter is the menu's too: none reaches the row behind it.
            true
        });
    let first = items.iter().position(Item::enabled);
    for (n, i) in items.iter().enumerate() {
        menu = menu.child(line(prefix, i, first == Some(n), t, pick));
    }
    menu
}

/// One item's line: its icon, label and letter; dimmed, with the reason as its tooltip, when it
/// can't be picked.
fn line<S: 'static>(prefix: &str, i: &Item, first: bool, t: Theme, pick: fn(&mut S, &'static str, &mut Tx)) -> El {
    let enabled = i.enabled();
    let color = if !enabled {
        t.text_secondary.alpha(0.55)
    } else if i.destructive {
        error_color(dark_of(t))
    } else {
        t.text
    };
    let line = row()
        .key(item_key(prefix, i.id))
        .role("menuitem")
        .label(i.label.clone())
        .help(i.why.clone().unwrap_or_else(|| i.label.clone()))
        .disabled(!enabled)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .child(rune::icon(i.icon, 15.0).color(color))
        .child(text(i.label.clone()).font(type_::LABEL).color(color).grow(1.0).min_w(0.0).truncate())
        .child(hint(i.letter.to_ascii_uppercase().to_string(), t));
    if !enabled {
        return line;
    }
    let id = i.id;
    let line = line.focusable(true).hover(t.hover).on_press(move |s: &mut S, tx: &mut Tx| pick(s, id, tx));
    if first { line.autofocus() } else { line }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons;

    fn items() -> Vec<Item> {
        vec![
            Item::new("a", "Alpha", 'a', &icons::COPY),
            Item::new("b", "Beta", 'B', &icons::COPY).unless(Some("not now".into())),
            Item::new("c", "Gamma", 'c', &icons::TRASH).destructive(),
        ]
    }

    #[test]
    fn an_item_with_a_reason_cannot_be_picked() {
        let open = Open { target: 7_u32, anchor: "row".into(), items: items() };
        assert!(open.pickable("a").is_some());
        assert!(open.pickable("b").is_none(), "dimmed: it has a reason");
        assert!(open.pickable("missing").is_none());
        assert!(open.pickable("c").is_some_and(|i| i.destructive));
    }

    #[test]
    fn letters_are_distinct_ignoring_case() {
        assert!(letters_distinct(&items()));
        let mut twice = items();
        twice.push(Item::new("d", "Delta", 'A', &icons::COPY));
        assert!(!letters_distinct(&twice));
    }

    #[test]
    fn an_items_key_follows_its_menu() {
        assert_eq!(item_key("logs-row-menu", "copy-line"), "logs-row-menu-copy-line");
    }
}
