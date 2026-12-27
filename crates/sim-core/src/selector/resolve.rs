//! AutoMobile's element resolver (#4459, #4456): how a selector finds a node of an observe frame.
//!
//! Owner decision, 2026-12-19: these are the defaults on both platforms, and [`Matching::legacy`]
//! (`exact: true` on a call) is the way back: the lookup from before, field for field. `exactText`
//! and `caseSensitive` on a selector tighten the new comparison one step at a time.
//!
//! - **Text** (`text`, `textAny`) reads a node's text, content description, label and value;
//!   `contentDescription` reads its content description (iOS: its label). Quotes, dashes and
//!   whitespace are normalized, and case is ignored. The exact tier goes first: when any node's
//!   field equals the query, only those nodes match; otherwise the nodes whose field contains it
//!   do, except SystemUI's status bar. `match` (`exact`, `contains`, `regex`) and `exactText`
//!   name a tier and skip the fallback. With no match at all, the hint of an input field
//!   (its placeholder: an Android `editable` node or text-field role, an iOS text field) is tried
//!   the same way. `textAny` tries its texts in order, and the first
//!   one that matches anything decides, as AutoMobile's `tapOn` does.
//! - **Ids** (`elementId`, `id`, `resourceId`) match the full resource id or identifier; with no
//!   such node, the short name after `:id/`. `testTag` has two tiers (`matchTestTag`, [`by_test_tag`]):
//!   the nodes carrying the tag, and only when none does the untagged nodes whose resource id is it;
//!   neither reads `match` or `caseSensitive`. `className` matches exactly.
//! - Only nodes a person can see count (see [`super::flatten`]; on iOS a row scrolled out of the list
//!   or scroll view that holds it does not, #4508), so a duplicate scrolled away neither wins nor makes
//!   a selector ambiguous. An iOS element the read marks as another's copy (`native.duplicate_of`,
//!   #4453), and what is under it, doesn't count either, and `unique` counts a cell and the content
//!   element under it with the same identifier and label once (#4520).
//! - **Ranking** (`ElementResolver.rankCandidates`, `selectionRank.ts`): topmost window, then for a
//!   tap the clickable ones, then the smaller box, then reading order. `index` picks from that
//!   order, `selectionStrategy: unique` demands exactly one, `first` (the default) takes the best.
//! - **A tap goes to its clickable owner** (`promoteClickableAncestor`): the nearest ancestor (or
//!   the node) that is clickable. On iOS, a label nothing clickable holds that AutoMobile attributes
//!   to a switch, checkbox, radio or slider (the text drawn right before an unlabeled one,
//!   `sim_a11y::ios_owner`, #4452) goes to that control. Any other label is tapped where it is.
//! - **The soft keyboard** (#5106): a text finds what the app shows, never a key that says the same:
//!   on Android the keyboard's own elements aren't looked at, so they neither win, nor count for
//!   `index`, nor hide a match that only contains the text; a tap whose text only a key has is an
//!   [`Error::OnlyKey`]. On iOS, as in AutoMobile, a key is found when nothing in the app is. An id or a `testTag`
//!   still names an element of the keyboard, and so does anything under a `container` in it.
//! - `container` confines the search to what is under the node it selects; of iOS views nested in one
//!   another under one identifier, that is the outermost (#5136).
//! - **One display**: only the main display's elements are looked at, as a gesture goes there (#5112). A tap
//!   that names an element of another one is an [`Error::OtherDisplay`].
//! - `sibling` acts beside the node it selects, in the same row (`sibling.rs`, #4456).
//!
//! - **The old lookup** ([`Matching::legacy`]): the first node in reading order whose text, id or
//!   description equals the query's, case-sensitively and as written, boxes off screen and all, with
//!   no ranking and no promotion. Every key of the selector must hold, so `text` combines with
//!   `contentDescription` and with `textAny` there ([`Query::from_json_for`]); a default lookup takes
//!   one of the three. It has no `container`, `sibling`, `index` or `selectionStrategy: unique`, and
//!   [`Query::legacy`] refuses a query that asks for one, or for `contains` or `regex`.
//! - **A covered node** (#4527): a tap that finds nothing visible but names a node a window hides is
//!   an [`Error::Covered`] naming that window (`covered.rs`), not [`Error::NotFound`].
//!
//! Left for later, with a hook: where inside a node's box a tap lands is [`Resolved::tap_point`]
//! (#4460, done for Android); scrolling to an element not yet on screen builds on [`resolve_all`] and this module's
//! `NotFound` (#4461); `selectionStrategy: random` is refused by name.
//!
//! Pure, no I/O. Regular expressions are Rust's (`regex`), not JavaScript's: no look-around or
//! back-references; an expression that doesn't compile is an [`Error::Invalid`].

use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};
use sim_a11y::android_press::{Blocked, Cover};
use sim_a11y::wire::{Node, ObserveFrame};
use sim_a11y::{Bounds, Role, ios_owner};

use super::{Flat, class, covered, description, element_id, flatten, native_str, non_empty, password, sibling};

/// How a text or id query compares with a node's field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Exact,
    Contains,
    Regex,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Exact => "exact",
            Mode::Contains => "contains",
            Mode::Regex => "regex",
        }
    }
}

/// How a query's text is compared; the default is AutoMobile's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matching {
    /// A tier to use alone (`match`, `exactText`). `None`: exact if anything matches exactly, else
    /// contains.
    pub mode: Option<Mode>,
    /// `caseSensitive`.
    pub case_sensitive: bool,
    /// Compare the strings as given: no quote, dash or whitespace normalization.
    pub verbatim: bool,
    /// The lookup from before AutoMobile's rules were the default (see [`Matching::legacy`]).
    pub legacy: bool,
}

impl Matching {
    /// The lookup from before AutoMobile's rules were the default (`exact: true`): the first node
    /// in reading order, topmost window first, whose own field equals the text, case-sensitively
    /// and as written. The fields are the old ones (`text`: label, value, native text;
    /// `contentDescription`: description, label); nodes off screen count; nothing is ranked and a
    /// tap is not promoted to a clickable owner.
    pub const fn legacy() -> Matching {
        Matching { mode: Some(Mode::Exact), case_sensitive: true, verbatim: true, legacy: true }
    }
}

/// How the ranked matches yield one node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    /// The best ranked.
    #[default]
    First,
    /// Exactly one, else an [`Error::Ambiguous`].
    Unique,
}

/// What the node is wanted for: a tap goes to the clickable owner and prefers clickable nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Inspect,
    Tap,
}

/// A selector as AutoMobile's tools take it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub element_id: Option<String>,
    pub test_tag: Option<String>,
    pub class_name: Option<String>,
    /// `text`.
    pub text: Option<String>,
    /// `textAny`: a node matches when any does. Beside `text`, only the old lookup takes both
    /// ([`Query::legacy`]), where each narrows the other.
    pub text_any: Vec<String>,
    pub content_description: Option<String>,
    pub matching: Matching,
    /// The nth ranked candidate.
    pub index: Option<usize>,
    pub strategy: Strategy,
    /// The search stays under the node this selects.
    pub container: Option<Box<Query>>,
    /// The node found is in the same row as the one this selects, and not in it (`sibling.rs`). A
    /// query with no other key of its own selects what is clickable there.
    pub sibling: Option<Box<Query>>,
}

/// Why a query gave no node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The query is malformed: a blank text, a bad regular expression, a key it doesn't know.
    Invalid(String),
    /// Nothing on screen matches (or `index` is past the last).
    NotFound,
    /// `selectionStrategy: unique` and more than one matches.
    Ambiguous { count: usize, candidates: Vec<String> },
    /// A tap's selector names only a node that a window over it hides (#4527): nothing of it can
    /// be pressed. The cover is the window on top.
    Covered(Cover),
    /// A tap's selector finds nothing in a frame that holds only the window on top, because the
    /// device's stock dump reads no other (#4527): a node under that window may exist, unseen.
    NotSearched(Cover),
    /// A tap's text is on a key of the soft keyboard (its text) and nowhere in the app (#5106).
    OnlyKey(String),
    /// A tap's selector names an element of another display (its id) and none of the main one (#5112).
    OtherDisplay(i64),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid(m) => f.write_str(m),
            Error::NotFound => f.write_str("no element matches"),
            Error::Ambiguous { count, candidates } => {
                write!(f, "{count} elements match, and the selector is unique: {}; add `index` or narrow it", candidates.join("; "))
            }
            Error::Covered(cover) => f.write_str(&Blocked::Covered(cover.clone()).reason()),
            Error::NotSearched(top) => write!(
                f,
                "no element matches in the window on top, {}: a uiautomator dump reads only that window, so a window under it isn't searched \
                 (dismiss the window on top, or read with the native backend, which lists every window)",
                top.describe()
            ),
            Error::OnlyKey(text) => write!(
                f,
                "no element of the app matches, only the soft keyboard's key {text:?}: `type` types and `key` presses a key, \
                 or close the keyboard and observe again"
            ),
            Error::OtherDisplay(id) => write!(
                f,
                "no element of the main display matches, only one on display {id}: a selector is looked for on the main display, \
                 where its gesture goes"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// A node a query found.
#[derive(Clone, Debug)]
pub struct Resolved<'a> {
    /// What to act on: the clickable owner of `matched` for a tap, else `matched`.
    pub node: &'a Node,
    /// The node whose text or id satisfied the query.
    pub matched: &'a Node,
    /// `node`'s box in display pixels.
    pub bounds: Bounds,
    /// The tier that matched (an id query reports `Exact`).
    pub mode: Mode,
    /// The window the node is in, as `Window::id`.
    pub window: i64,
    /// The other matches a `unique` query counted as one with `node`, iOS's row drawn twice
    /// ([`names_its_content`]). AutoMobile refuses such a query, so an answer says so (#4580).
    pub merged: Vec<&'a Node>,
}

impl Resolved<'_> {
    /// The pixel a tap on the node hits ([`press_point`]). `frame` is the one the node was found in.
    pub fn tap_point(&self, frame: &ObserveFrame) -> Result<(i64, i64), String> {
        press_point(frame, self.window, &self.node.key)
    }
}

/// The pixel a tap on the node `key` of `frame`'s window `window` hits: in the part of the node that
/// shows, off the keyboard and whatever else is over it (`sim_a11y::android_press`, #4460;
/// `sim_a11y::ios_press`, #5107), its center when that is clear. An `Err` names what covers a node
/// nothing of which shows.
pub fn press_point(frame: &ObserveFrame, window: i64, key: &str) -> Result<(i64, i64), String> {
    let (x, y) = if frame.platform == "android" {
        sim_a11y::android_press::press_point(frame, window, key).map_err(|b| b.reason())?
    } else {
        sim_a11y::ios_press::press_point(frame, window, key)?
    };
    Ok((i64::from(x), i64::from(y)))
}

// ---- Reading a query -------------------------------------------------------------------------

/// The keys a selector object may have.
const KEYS: &[&str] = &[
    "text",
    "textAny",
    "id",
    "elementId",
    "resourceId",
    "contentDescription",
    "testTag",
    "className",
    "exactText",
    "caseSensitive",
    "match",
    "index",
    "selectionStrategy",
    "container",
    "sibling",
];

impl Query {
    /// A selector as plan steps and AutoMobile's tools write it. An unknown key is an error that
    /// names it, so a typo can't match nothing silently.
    pub fn from_json(map: &Map<String, Value>) -> Result<Query, String> {
        Query::read(map, false)
    }

    /// A selector for the lookup `exact` asks for. [`Query::from_json`]'s keys, and with `exact`,
    /// the combinations the old lookup took: each key a node must satisfy, so `text` with
    /// `contentDescription`, or with `textAny`, narrow one another as they did. A default lookup
    /// takes one of the three, as AutoMobile's selectors do.
    pub fn from_json_for(map: &Map<String, Value>, exact: bool) -> Result<Query, String> {
        Query::read(map, exact)
    }

    fn read(map: &Map<String, Value>, exact: bool) -> Result<Query, String> {
        let mut q = Query::default();
        let mut exact_text = false;
        let mut beside_match = false;
        let string = |k: &str, v: &Value| -> Result<String, String> {
            match v {
                Value::String(s) => Ok(s.clone()),
                Value::Number(n) => Ok(n.to_string()),
                _ => Err(format!("`{k}` is text")),
            }
        };
        let flag = |k: &str, v: &Value| v.as_bool().ok_or_else(|| format!("`{k}` is true or false"));
        for (k, v) in map {
            if v.is_null() {
                continue;
            }
            match k.as_str() {
                "text" => q.text = Some(string(k, v)?),
                "textAny" => {
                    let list = v.as_array().ok_or("`textAny` is a list of texts")?;
                    q.text_any = list.iter().map(|t| string(k, t)).collect::<Result<_, _>>()?;
                }
                "id" | "elementId" | "resourceId" => q.element_id = Some(string(k, v)?),
                "contentDescription" => q.content_description = Some(string(k, v)?),
                "testTag" => q.test_tag = Some(string(k, v)?),
                "className" => q.class_name = Some(string(k, v)?),
                "exactText" => exact_text = flag(k, v)?,
                "caseSensitive" => q.matching.case_sensitive = flag(k, v)?,
                "match" => {
                    q.matching.mode = Some(match v.as_str() {
                        Some("exact") => Mode::Exact,
                        Some("contains") => Mode::Contains,
                        Some("regex") => Mode::Regex,
                        _ => return Err("`match` is exact, contains or regex".into()),
                    });
                }
                "index" => {
                    let n = v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or("`index` is a count from 0")?;
                    q.index = Some(n);
                }
                "selectionStrategy" => {
                    q.strategy = match v.as_str() {
                        Some("first") => Strategy::First,
                        Some("unique") => Strategy::Unique,
                        Some("random") => return Err("`selectionStrategy: random` is not supported: a run must repeat".into()),
                        _ => return Err("`selectionStrategy` is first or unique".into()),
                    };
                }
                "container" => {
                    let m = v.as_object().ok_or("`container` is a selector")?;
                    q.container = Some(Box::new(Query::read(m, exact)?));
                }
                "sibling" => match v {
                    Value::Bool(on) => beside_match = *on,
                    Value::Object(m) => q.sibling = Some(Box::new(Query::read(m, exact)?)),
                    _ => return Err("`sibling` is true, or the selector of the element beside the one meant".into()),
                },
                other => return Err(format!("`{other}` is not a selector key (the keys are {})", KEYS.join(", "))),
            }
        }
        // `exactText` is for the one `text`: AutoMobile's `textAny` variants keep the substring
        // fallback. An explicit `match` says which tier and wins.
        if exact_text && q.text_any.is_empty() && q.matching.mode.is_none() {
            q.matching.mode = Some(Mode::Exact);
        }
        if !q.names_a_node() && q.sibling.is_none() {
            return Err(
                "a selector names an element: `text`, `textAny`, `elementId`, `contentDescription`, `testTag` or `className`".into()
            );
        }
        // AutoMobile's `exactText` belongs to `text`: on `contentDescription` or `elementId` alone it
        // would compare nothing, and a selector that quietly never matches is worse than a refusal.
        if exact_text && q.text.is_none() && q.text_any.is_empty() {
            return Err(
                "`exactText` goes with `text`: add `text`, or drop `exactText` (use `match: exact` for `contentDescription`)".into()
            );
        }
        let texts = usize::from(q.text.is_some()) + usize::from(!q.text_any.is_empty()) + usize::from(q.content_description.is_some());
        if texts > 1 && !exact {
            return Err(
                "a selector takes one of `text`, `textAny` and `contentDescription`, not several (`exact: true` combines them)".into()
            );
        }
        if beside_match { q.beside(exact_text) } else { Ok(q) }
    }

    /// Whether the query has a key of its own that a node must satisfy.
    pub(super) fn names_a_node(&self) -> bool {
        self.element_id.is_some()
            || self.test_tag.is_some()
            || self.class_name.is_some()
            || self.text.is_some()
            || !self.text_any.is_empty()
            || self.content_description.is_some()
    }

    /// AutoMobile's `tapOn {selector, sibling: true}`: this query's text or id names the anchor, and
    /// the query selects what is clickable beside it. `container`, `index` and the strategy stay with
    /// the outer query, as `selectSiblingText` and `selectSiblingElementId` pass them; the anchor's
    /// text matches by contains, with no exact tier first (their `fuzzyMatch`).
    fn beside(self, exact_text: bool) -> Result<Query, String> {
        if exact_text {
            return Err(
                "`exactText` cannot be combined with `sibling: true` (`sibling: {text, exactText: true}` names the anchor exactly)".into(),
            );
        }
        if self.strategy == Strategy::Unique {
            return Err("`selectionStrategy: unique` cannot be combined with `sibling: true`".into());
        }
        if self.sibling.is_some() || self.test_tag.is_some() || self.class_name.is_some() || self.content_description.is_some() {
            return Err("`sibling: true` goes with `text`, `textAny` or `elementId` (`sibling: {...}` takes any selector)".into());
        }
        let Query { index, strategy, container, mut matching, .. } = self;
        if matching.mode.is_none() && (self.text.is_some() || !self.text_any.is_empty()) {
            matching.mode = Some(Mode::Contains);
        }
        let anchor = Query { element_id: self.element_id, text: self.text, text_any: self.text_any, matching, ..Query::default() };
        Ok(Query { index, strategy, container, sibling: Some(Box::new(anchor)), ..Query::default() })
    }

    /// The query, and the queries of its containers and siblings, with `matching` as their way of comparing.
    #[must_use]
    pub fn with_matching(mut self, matching: Matching) -> Query {
        self.matching = matching;
        self.container = self.container.map(|c| Box::new(c.with_matching(matching)));
        self.sibling = self.sibling.map(|s| Box::new(s.with_matching(matching)));
        self
    }

    /// The query as the old lookup ([`Matching::legacy`]) reads it. It refuses what that lookup
    /// can't do, so `exact` never quietly drops a key: `container`, `index`,
    /// `selectionStrategy: unique`, and `match: contains` or `regex`, which contradict it.
    pub fn legacy(self) -> Result<Query, String> {
        let refuse =
            |what: &str| Err(format!("`exact` is the lookup from before AutoMobile's rules, and it has no {what}: drop one of them"));
        if matches!(self.matching.mode, Some(Mode::Contains | Mode::Regex)) {
            return refuse(&format!("`match: {}`", self.matching.mode.map_or("", Mode::as_str)));
        }
        if self.container.is_some() {
            return refuse("`container`");
        }
        if self.sibling.is_some() {
            return refuse("`sibling`");
        }
        if self.index.is_some() {
            return refuse("`index`");
        }
        if self.strategy == Strategy::Unique {
            return refuse("`selectionStrategy: unique` (`first` is accepted)");
        }
        Ok(self.with_matching(Matching::legacy()))
    }

    pub(super) fn text_clause(&self) -> Option<(&[String], bool)> {
        if let Some(t) = &self.text {
            Some((std::slice::from_ref(t), false))
        } else if !self.text_any.is_empty() {
            Some((&self.text_any, false))
        } else {
            self.content_description.as_ref().map(|d| (std::slice::from_ref(d), true))
        }
    }
}

// ---- Matching --------------------------------------------------------------------------------

/// Unicode quotes, dashes and the ellipsis as their ASCII forms (`TextMatcher.normalizeQuotes`):
/// system dialogs write curly quotes where a plan types straight ones.
pub fn normalize_quotes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' | '\u{0060}' | '\u{00B4}' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' | '\u{00AB}' | '\u{00BB}' => out.push('"'),
            '\u{2010}'..='\u{2015}' => out.push('-'),
            '\u{2026}' => out.push_str("..."),
            c => out.push(c),
        }
    }
    out
}

/// A string as compared: quotes normalized, trimmed, runs of whitespace one space, lower-cased
/// unless case matters (`ElementResolverMatching.normalize`).
fn normalize(s: &str, m: Matching, collapse: bool) -> String {
    if m.verbatim {
        return s.to_owned();
    }
    let q = normalize_quotes(s);
    let q = q.trim();
    let text = if collapse { q.split_whitespace().collect::<Vec<_>>().join(" ") } else { q.to_owned() };
    if m.case_sensitive { text } else { text.to_lowercase() }
}

/// What a person reads in `node`: what is typed in a text field, else its text. Never a description.
fn shown_text(node: &Node, ios: bool) -> Option<&str> {
    if super::password(node) {
        return None;
    }
    let typed = if node.role == Role::TextField { non_empty(node.value.as_deref()) } else { None };
    typed.or(super::text(node, ios))
}

/// Whether an element on the main display shows `want`: with `exact` as its whole text in the same
/// case, else as a part of it in any case (AutoMobile's `textSource: displayed`, #5120). `q` narrows
/// the elements asked; `None` asks everything on screen but Android's keyboard, whose keys are no text of the app.
pub fn shows(frame: &ObserveFrame, q: Option<&Query>, want: &str, exact: bool) -> Result<bool, Error> {
    let ios = frame.platform == "ios";
    let m = Matching { case_sensitive: exact, ..Matching::default() };
    let want = normalize(want, m, true);
    let holds = |n: &Node| {
        shown_text(n, ios).is_some_and(|s| {
            let s = normalize(s, m, true);
            if exact { s == want } else { s.contains(&want) }
        })
    };
    let Some(q) = q else { return Ok(flatten(frame).iter().any(|f| f.on_screen && (ios || !f.key) && holds(f.node))) };
    let found = if q.index.is_some() || q.strategy == Strategy::Unique {
        resolve(frame, q, Intent::Inspect).map(|r| holds(r.matched))
    } else {
        resolve_all(frame, q, Intent::Inspect).map(|all| all.iter().any(|r| holds(r.matched)))
    };
    match found {
        Err(Error::NotFound) => Ok(false),
        found => found,
    }
}

/// The compiled regular expression, case-insensitive unless asked.
fn regex_of(query: &str, m: Matching) -> Result<Regex, Error> {
    RegexBuilder::new(&if m.verbatim { query.to_owned() } else { normalize_quotes(query) })
        .case_insensitive(!m.case_sensitive)
        .build()
        .map_err(|e| Error::Invalid(format!("`{query}` is not a regular expression: {e}")))
}

/// The strings of a node a text query reads.
fn text_fields<'a>(node: &'a Node, ios: bool, description_only: bool) -> Vec<&'a str> {
    let mut v: Vec<&str> = Vec::new();
    let mut add = |s: Option<&'a str>| {
        if let Some(s) = non_empty(s)
            && !v.contains(&s)
        {
            v.push(s);
        }
    };
    if description_only {
        add(description(node));
        if ios {
            add(node.label.as_deref());
        }
    } else {
        // A password's text and value are bullets the reader masked; its label (`Password`, an
        // iOS secure field's name, #4494) is what names it.
        add(node.label.as_deref());
        if !password(node) {
            add(node.value.as_deref());
            add(native_str(node, "text"));
        }
        add(description(node));
    }
    v
}

fn status_bar_id(id: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(
                r"^com\.android\.systemui:id/(status_bar[a-zA-Z_]*|clock|battery[a-zA-Z_]*|wifi_[a-zA-Z_]*|system_icons|statusIcons|notification_icon_area|notificationIcons)$",
            )
            .expect("the status bar pattern is a regular expression")
        })
        .is_match(id)
}

/// SystemUI's status bar (clock, battery, signal) or something in it; a notification row is not.
fn in_status_bar(flat: &[Flat<'_>], at: usize) -> bool {
    let mut up = Some(at);
    while let Some(i) = up {
        match element_id(flat[i].node) {
            Some("com.android.systemui:id/status_bar_notification" | "com.android.systemui:id/expandableNotificationRow") => return false,
            Some(id) if status_bar_id(id) => return true,
            _ => {}
        }
        up = flat[i].parent;
    }
    false
}

/// The nodes (flat indexes) of `pool` whose `fields` satisfy the text clause, and the tier used.
fn tier(
    flat: &[Flat<'_>],
    pool: &[usize],
    queries: &[String],
    fields: &dyn Fn(&Node) -> Vec<String>,
    m: Matching,
) -> Result<(Vec<usize>, Mode), Error> {
    let wanted: Vec<String> = queries.iter().map(|q| normalize(q, m, true)).collect();
    if wanted.iter().any(String::is_empty) {
        return Err(Error::Invalid("a text selector must not be blank".into()));
    }
    let any = |node: &Node, test: &dyn Fn(&str) -> bool| fields(node).iter().any(|f| test(f));
    let exact: Vec<usize> = pool.iter().copied().filter(|&i| any(flat[i].node, &|f| wanted.contains(&normalize(f, m, true)))).collect();
    let mode = m.mode.unwrap_or(if exact.is_empty() { Mode::Contains } else { Mode::Exact });
    let found = match mode {
        Mode::Exact => exact,
        Mode::Contains => {
            let implicit = m.mode.is_none();
            pool.iter()
                .copied()
                .filter(|&i| {
                    any(flat[i].node, &|f| {
                        let f = normalize(f, m, true);
                        wanted.iter().any(|w| f.contains(w.as_str()))
                    }) && !(implicit && in_status_bar(flat, i))
                })
                .collect()
        }
        Mode::Regex => {
            let res: Vec<Regex> = queries.iter().map(|q| regex_of(q, m)).collect::<Result<_, _>>()?;
            pool.iter()
                .copied()
                .filter(|&i| {
                    any(flat[i].node, &|f| {
                        let f = if m.verbatim { f.to_owned() } else { normalize_quotes(f) };
                        res.iter().any(|r| r.is_match(&f))
                    })
                })
                .collect()
        }
    };
    Ok((found, mode))
}

/// Nodes of `pool` with the id `want`: the full id first, then the short name after `:id/`.
fn by_id(flat: &[Flat<'_>], pool: &[usize], want: &str, m: Matching) -> Result<(Vec<usize>, Mode), Error> {
    let ids = |node: &Node| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for s in [native_str(node, "resource-id"), non_empty(node.identifier.as_deref())].into_iter().flatten() {
            if !v.iter().any(|x| x == s) {
                v.push(s.to_owned());
            }
        }
        v
    };
    match m.mode {
        Some(Mode::Regex) => Err(Error::Invalid("an element id selector doesn't take a regular expression".into())),
        Some(Mode::Contains) => {
            let w = normalize(want, m, false);
            Ok((
                pool.iter().copied().filter(|&i| ids(flat[i].node).iter().any(|id| normalize(id, m, false).contains(&w))).collect(),
                Mode::Contains,
            ))
        }
        _ => {
            let full: Vec<usize> = pool.iter().copied().filter(|&i| ids(flat[i].node).iter().any(|id| id == want)).collect();
            if !full.is_empty() {
                return Ok((full, Mode::Exact));
            }
            let short = |id: &String| id.rsplit_once(":id/").is_some_and(|(_, tail)| tail == want);
            Ok((pool.iter().copied().filter(|&i| ids(flat[i].node).iter().any(short)).collect(), Mode::Exact))
        }
    }
}

/// The test tag a node carries: an Android `test-tag` (Compose's `Modifier.testTag`, read from the
/// accessibility extras), an iOS accessibility identifier. An Android identifier is the resource
/// id, so it is no tag.
fn own_tag(node: &Node, ios: bool) -> Option<&str> {
    native_str(node, "test-tag").or_else(|| if ios { non_empty(node.identifier.as_deref()) } else { None })
}

/// Nodes of `pool` with the test tag `tag`, as AutoMobile's `matchTestTag` ranks them: the nodes
/// that carry that tag alone; only when none does, the nodes with no tag of their own whose resource
/// id is exactly `tag`, for Compose with `testTagsAsResourceId`, which reports a tag as the resource
/// id alone. Neither tier reads `match` or `caseSensitive`, and no mode skips the tag.
fn by_test_tag(flat: &[Flat<'_>], pool: &[usize], tag: &str, ios: bool) -> Vec<usize> {
    let tagged: Vec<usize> = pool.iter().copied().filter(|&i| own_tag(flat[i].node, ios) == Some(tag)).collect();
    if !tagged.is_empty() {
        return tagged;
    }
    pool.iter().copied().filter(|&i| own_tag(flat[i].node, ios).is_none() && native_str(flat[i].node, "resource-id") == Some(tag)).collect()
}

/// An input field: the only kind of node whose hint (its placeholder) names it. Android marks one
/// `editable`; both platforms give a text field's role.
pub(super) fn editable(node: &Node) -> bool {
    node.role == Role::TextField || node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == "editable"))
}

/// Whether a tap on the node does something: Android's `clickable` or `checkable`, a `click`
/// action, and on iOS, where nodes carry no such flags, a control's role
/// ([`sim_a11y::ios_owner::pressable`]).
pub(super) fn clickable(node: &Node, ios: bool) -> bool {
    let flag = |name: &str| node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == name));
    flag("clickable") || flag("checkable") || node.actions.iter().any(|a| a == "click") || (ios && ios_owner::pressable(node))
}

// ---- Finding and ranking ---------------------------------------------------------------------

/// A match: the node acted on and the node that matched.
#[derive(Clone, Copy)]
pub(super) struct Hit {
    pub(super) target: usize,
    pub(super) source: usize,
}

/// The flat indexes a query selects before ranking, in reading order, with the tier that matched.
/// `scope` limits the search to the nodes under flat index `scope` (`None`: the whole frame).
pub(super) fn matched(flat: &[Flat<'_>], q: &Query, ios: bool, scope: Option<usize>) -> Result<(Vec<usize>, Mode), Error> {
    matched_in(flat, (visible(flat, scope), scope), q, ios, Hints::Last)
}

/// When a text is compared with an input's hint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hints {
    /// Never.
    No,
    /// When it matches no node's text or description.
    Last,
    /// With nothing else.
    Only,
}

/// The nodes a person can see under `scope` (`None`: in the whole frame), in reading order.
pub(super) fn visible(flat: &[Flat<'_>], scope: Option<usize>) -> Vec<usize> {
    let under = match scope {
        Some(s) => s + 1..flat[s].end,
        None => 0..flat.len(),
    };
    under.filter(|&i| flat[i].on_screen).collect()
}

/// [`matched`] over the nodes of `pool` alone, all of them under `scope`.
pub(super) fn matched_in(
    flat: &[Flat<'_>],
    (mut pool, scope): (Vec<usize>, Option<usize>),
    q: &Query,
    ios: bool,
    hints: Hints,
) -> Result<(Vec<usize>, Mode), Error> {
    let mut mode = Mode::Exact;
    if let Some(id) = &q.element_id {
        (pool, mode) = by_id(flat, &pool, id, q.matching)?;
    }
    if let Some(tag) = &q.test_tag {
        pool = by_test_tag(flat, &pool, tag, ios);
    }
    if let Some(c) = &q.class_name {
        pool.retain(|&i| class(flat[i].node) == Some(c));
    }
    if let Some((queries, description_only)) = q.text_clause() {
        let fields = move |n: &Node| text_fields(n, ios, description_only).into_iter().map(str::to_owned).collect::<Vec<_>>();
        // An input field named only by its placeholder.
        let hint = move |n: &Node| {
            Some(n).filter(|n| editable(n)).and_then(|n| non_empty(n.hint.as_deref())).map(str::to_owned).into_iter().collect::<Vec<_>>()
        };
        // The app's elements first, then the keyboard's where they count at all (#5106).
        let keys_meant = q.element_id.is_some() || q.test_tag.is_some() || scope.is_some_and(|s| flat[s].key);
        let (keys, app): (Vec<usize>, Vec<usize>) = pool.into_iter().partition(|&i| !keys_meant && flat[i].key);
        let mut found = Vec::new();
        for pool in [app, if ios { keys } else { Vec::new() }] {
            // Each text is a lookup of its own, in order: the first that finds anything decides.
            for query in queries {
                let one = std::slice::from_ref(query);
                if hints != Hints::Only {
                    (found, mode) = tier(flat, &pool, one, &fields, q.matching)?;
                }
                if found.is_empty() && !description_only && hints != Hints::No {
                    (found, mode) = tier(flat, &pool, one, &hint, q.matching)?;
                }
                if !found.is_empty() {
                    break;
                }
            }
            if !found.is_empty() {
                break;
            }
        }
        pool = found;
    }
    Ok((pool, mode))
}

/// The nearest node from `at` up (itself first) that is clickable and drawn, not above `scope`;
/// on iOS, failing that, the switch, checkbox, radio or slider that `at` is the label of
/// (AutoMobile's preceding-sibling label, `ios_owner`, #4452) when it is drawn under `scope` too.
pub(super) fn clickable_owner(flat: &[Flat<'_>], at: usize, ios: bool, scope: Option<usize>) -> Option<usize> {
    let mut up = Some(at);
    while let Some(i) = up {
        if flat[i].on_screen && clickable(flat[i].node, ios) {
            return Some(if ios { toggle_around(flat, i, scope) } else { i });
        }
        if Some(i) == scope {
            break;
        }
        up = flat[i].parent;
    }
    let control = flat[at].labels.filter(|&c| flat[c].on_screen && scope.is_none_or(|s| c > s && c < flat[s].end))?;
    Some(control)
}

/// The switch, checkbox or radio around `at`, under `scope`, that `at` is only the text of
/// ([`ios_owner::is_text_of_toggle`], #4855); else `at`.
fn toggle_around(flat: &[Flat<'_>], at: usize, scope: Option<usize>) -> usize {
    let mut up = flat[at].parent;
    while let Some(i) = up.filter(|i| Some(*i) != scope) {
        if flat[i].on_screen && ios_owner::is_text_of_toggle(flat[i].node, flat[at].node) {
            return i;
        }
        up = flat[i].parent;
    }
    at
}

/// What a tap on `at` acts on: its clickable owner, else the node.
pub(super) fn tap_owner(flat: &[Flat<'_>], at: usize, ios: bool) -> usize {
    clickable_owner(flat, at, ios, None).unwrap_or(at)
}

/// The flat index `q` yields under `intent`, with no container: what `resolve` would pick.
pub(super) fn first_target(flat: &[Flat<'_>], q: &Query, ios: bool, intent: Intent) -> Option<usize> {
    let (ranked, _) = hits(flat, q, ios, intent, None).ok()?;
    pick(flat, q, &ranked, ios).ok().map(|h| h.target)
}

/// The flat indexes `q` yields under `intent`, best first, with no container.
pub(super) fn ranked_targets(flat: &[Flat<'_>], q: &Query, ios: bool, intent: Intent) -> Vec<usize> {
    hits(flat, q, ios, intent, None).map(|(r, _)| r.into_iter().map(|h| h.target).collect()).unwrap_or_default()
}

fn area(flat: &Flat<'_>) -> i64 {
    flat.node.bounds.map_or(i64::MAX, |b| i64::from(b.width) * i64::from(b.height))
}

/// Ranks flat indexes best first (`compareSelectionRank`): window, clickable first for a tap,
/// smaller box, reading order.
pub(super) fn rank(flat: &[Flat<'_>], idx: &mut [usize], intent: Intent, ios: bool) {
    idx.sort_by_key(|&i| {
        let interactive = intent == Intent::Tap && clickable(flat[i].node, ios);
        (flat[i].window, !interactive, area(&flat[i]), i)
    });
}

fn describe(flat: &[Flat<'_>], i: usize) -> String {
    let n = flat[i].node;
    let text = text_fields(n, false, false).first().map(|t| format!(", text {t:?}")).unwrap_or_default();
    let id = element_id(n).map(|id| format!(" {id}")).unwrap_or_default();
    let at = n.bounds.map(|b| format!(" at {},{} {}x{}", b.x, b.y, b.width, b.height)).unwrap_or_default();
    format!("{}{id}{text}{at}", n.key)
}

/// The ranked hits of a query inside `scope`.
fn hits(flat: &[Flat<'_>], q: &Query, ios: bool, intent: Intent, scope: Option<usize>) -> Result<(Vec<Hit>, Mode), Error> {
    if let Some(anchor) = &q.sibling {
        return sibling::hits(flat, q, anchor, ios, intent, scope);
    }
    let (found, mode) = matched(flat, q, ios, scope)?;
    let mut seen = HashSet::new();
    let mut all: Vec<Hit> = Vec::new();
    for source in found {
        let target = if intent == Intent::Tap { clickable_owner(flat, source, ios, scope).unwrap_or(source) } else { source };
        if seen.insert(target) {
            all.push(Hit { target, source });
        }
    }
    let mut order: Vec<usize> = all.iter().map(|h| h.target).collect();
    rank(flat, &mut order, intent, ios);
    let by_target: std::collections::HashMap<usize, Hit> = all.into_iter().map(|h| (h.target, h)).collect();
    Ok((order.into_iter().map(|t| by_target[&t]).collect(), mode))
}

/// The flat index the containers of `q` select, outermost scope first resolved; `base` with none.
/// The outermost is looked for under `base`.
pub(super) fn scope_of(flat: &[Flat<'_>], q: &Query, ios: bool, base: Option<usize>, parent_unique: bool) -> Result<Option<usize>, Error> {
    let Some(c) = &q.container else { return Ok(base) };
    let mut c = (**c).clone();
    if parent_unique {
        c.strategy = Strategy::Unique;
    }
    let outer = scope_of(flat, &c, ios, base, parent_unique)?;
    let (mut ranked, _) = hits(flat, &c, ios, Intent::Inspect, outer)?;
    if ios && by_id_alone(&c) {
        // iOS repeats an element's identifier on a view inside it: a cell and its content view, a
        // SwiftUI container and what it draws. The outermost holds all that either does (#5136).
        let all: Vec<usize> = ranked.iter().map(|h| h.source).collect();
        ranked.retain(|h| {
            !all.iter().any(|&o| o < h.source && h.source < flat[o].end && element_id(flat[o].node) == element_id(flat[h.source].node))
        });
    }
    Ok(Some(pick(flat, &c, &ranked, ios)?.source))
}

/// Whether the query names its node by an identifier and nothing else. A text's container is the
/// innermost node that has the text.
fn by_id_alone(q: &Query) -> bool {
    (q.element_id.is_some() || q.test_tag.is_some()) && q.text_clause().is_none() && q.class_name.is_none() && q.sibling.is_none()
}

pub(super) fn pick<'h>(flat: &[Flat<'_>], q: &Query, ranked: &'h [Hit], ios: bool) -> Result<&'h Hit, Error> {
    if let Some(n) = q.index {
        return ranked.get(n).ok_or(Error::NotFound);
    }
    match (q.strategy, ranked) {
        (_, []) => Err(Error::NotFound),
        (Strategy::First, [best, ..]) => Ok(best),
        (Strategy::Unique, many) => {
            // Only iOS nests one element in another under one name; an Android node that does is
            // two nodes, and a selector naming both stays ambiguous.
            let distinct: Vec<&Hit> =
                many.iter().filter(|h| !(ios && many.iter().any(|outer| names_its_content(flat, outer.target, h.target)))).collect();
            match distinct[..] {
                [one] => Ok(one),
                _ => Err(Error::Ambiguous {
                    count: distinct.len(),
                    candidates: distinct.iter().take(5).map(|h| describe(flat, h.target)).collect(),
                }),
            }
        }
    }
}

/// The matches [`pick`] counted as one with `hit`, for a `unique` query.
fn merged<'a>(flat: &[Flat<'a>], q: &Query, ranked: &[Hit], hit: Hit, ios: bool) -> Vec<&'a Node> {
    if !ios || q.index.is_some() || q.strategy != Strategy::Unique {
        return Vec::new();
    }
    ranked.iter().filter(|h| names_its_content(flat, hit.target, h.target)).map(|h| flat[h.target].node).collect()
}

/// Whether `inner` is what UIKit puts in `outer` under the same name (#4520): a descendant with
/// `outer`'s label inside a clickable `outer`, and either `outer`'s identifier or none and not
/// clickable itself. iOS 27.2's Settings gives each row a cell, the content it draws (same
/// identifier and label) and that content's text (the label alone). They are one thing to a
/// person, so `unique` counts the row once, as its outermost element: the one a `container` scopes
/// to and a look highlights whole. Two rows are never nested, so two rows that share a label stay
/// two. A label alone is not enough: an alert's group carries its title, a group may share a label
/// with the buttons under it, and a button of its own inside a clickable cell is a control of its
/// own, so none of those fold (a tap on the outer node would land between or beside the controls).
fn names_its_content(flat: &[Flat<'_>], outer: usize, inner: usize) -> bool {
    let (o, i) = (flat[outer].node, flat[inner].node);
    inner > outer
        && inner < flat[outer].end
        && clickable(o, true)
        && non_empty(o.label.as_deref()).is_some()
        && o.label == i.label
        && match non_empty(i.identifier.as_deref()) {
            Some(id) => o.identifier.as_deref() == Some(id),
            None => !clickable(i, true),
        }
}

/// The nodes the old lookup finds, in reading order: topmost window first, pre-order, with a box
/// that has area, every key of the selector holding as an exact, case-sensitive equality: `text`
/// and one of `textAny` and `contentDescription` beside it, each narrowing the others. A `testTag`
/// has AutoMobile's two tiers ([`by_test_tag`]), over the nodes the id left.
fn legacy_hits(flat: &[Flat<'_>], q: &Query, ios: bool) -> Vec<usize> {
    // An empty field (iOS sends `""` for one, #4494) is no name.
    let same = |have: &[Option<&str>], want: &str| !want.is_empty() && have.iter().flatten().any(|h| *h == want);
    // A password's value and text are bullets the reader masked: a selector naming bullets must not
    // match it by them, as in the other paths (its label still names it).
    let named = |n: &Node, t: &String| {
        let masked = password(n);
        same(&[n.label.as_deref(), n.value.as_deref().filter(|_| !masked), native_str_raw(n, "text").filter(|_| !masked)], t)
    };
    let mut pool: Vec<usize> = (0..flat.len())
        .filter(|&i| flat[i].here)
        .filter(|&i| {
            let n = flat[i].node;
            n.bounds.is_some_and(|b| b.width > 0 && b.height > 0)
                && q.element_id.as_ref().is_none_or(|w| {
                    [n.identifier.as_deref(), native_str_raw(n, "resource-id")]
                        .iter()
                        .flatten()
                        .any(|h| !w.is_empty() && (h == w || h.rsplit_once(":id/").is_some_and(|(_, tail)| tail == w)))
                })
        })
        .collect();
    if let Some(tag) = &q.test_tag {
        pool = by_test_tag(flat, &pool, tag, ios);
    }
    pool.retain(|&i| {
        let n = flat[i].node;
        q.text.as_ref().is_none_or(|t| named(n, t))
            && (q.text_any.is_empty() || q.text_any.iter().any(|t| named(n, t)))
            && q.content_description.as_ref().is_none_or(|w| same(&[native_str_raw(n, "desc"), n.label.as_deref()], w))
            && q.class_name.as_ref().is_none_or(|w| class(n) == Some(w.as_str()))
    });
    pool
}

/// A native string field as the old lookup read it: present, even when empty.
fn native_str_raw<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.native.get(name).and_then(Value::as_str)
}

fn legacy<'a>(frame: &'a ObserveFrame, q: &Query) -> Result<Vec<Resolved<'a>>, Error> {
    let flat = flatten(frame);
    let hit = |i: usize| Hit { target: i, source: i };
    Ok(legacy_hits(&flat, q, frame.platform == "ios").into_iter().filter_map(|i| resolved(&flat, frame, hit(i), Mode::Exact)).collect())
}

fn resolved<'a>(flat: &[Flat<'a>], frame: &'a ObserveFrame, h: Hit, mode: Mode) -> Option<Resolved<'a>> {
    let node = flat[h.target].node;
    let window = frame.windows.iter().filter(|w| w.root.is_some()).nth(flat[h.target].window)?.id;
    Some(Resolved { node, matched: flat[h.source].node, bounds: node.bounds?, mode, window, merged: Vec::new() })
}

/// Every node the query finds, best first: what `index` counts. For a caller that wants more than
/// the best (scrolling until an element shows, #4461).
pub fn resolve_all<'a>(frame: &'a ObserveFrame, q: &Query, intent: Intent) -> Result<Vec<Resolved<'a>>, Error> {
    if q.matching.legacy {
        return legacy(frame, q);
    }
    let flat = flatten(frame);
    let ios = frame.platform == "ios";
    let scope = scope_of(&flat, q, ios, None, q.strategy == Strategy::Unique)?;
    let (ranked, mode) = hits(&flat, q, ios, intent, scope)?;
    Ok(ranked.into_iter().filter_map(|h| resolved(&flat, frame, h, mode)).collect())
}

/// The node `q` selects: the best ranked, the `index`th, or the only one, as the query says.
///
/// A tap whose selector finds nothing a person can see says what covers it when the selector names
/// a node a window hides ([`Error::Covered`]); a look, or a selector that names nothing at all,
/// is [`Error::NotFound`].
pub fn resolve<'a>(frame: &'a ObserveFrame, q: &Query, intent: Intent) -> Result<Resolved<'a>, Error> {
    let found =
        if q.matching.legacy { legacy(frame, q)?.into_iter().next().ok_or(Error::NotFound) } else { resolve_visible(frame, q, intent) };
    match found {
        // Only a selector that finds nothing: an `index` past the last of several is not a cover.
        Err(Error::NotFound) if intent == Intent::Tap => Err(match resolve_all(frame, q, intent) {
            Ok(all) if all.is_empty() => covered::covering(frame, q)
                .map(Error::Covered)
                .or_else(|| only_key(frame, q).map(Error::OnlyKey))
                .or_else(|| other_display(frame, q).map(Error::OtherDisplay))
                .or_else(|| covered::only_on_top(frame).map(Error::NotSearched))
                .unwrap_or(Error::NotFound),
            // Its container isn't here: both can be on the other display.
            Err(Error::NotFound) => other_display(frame, q).map_or(Error::NotFound, Error::OtherDisplay),
            _ => Error::NotFound,
        }),
        found => found,
    }
}

/// The text of the keyboard's key `q` would find if keys counted; for a query that finds nothing.
fn only_key(frame: &ObserveFrame, q: &Query) -> Option<String> {
    let mut flat = flatten(frame);
    if q.matching.legacy || !flat.iter().any(|f| f.key) {
        return None;
    }
    flat.iter_mut().for_each(|f| f.key = false);
    let ios = frame.platform == "ios";
    let scope = scope_of(&flat, q, ios, None, false).ok()?;
    let (ranked, _) = hits(&flat, q, ios, Intent::Tap, scope).ok()?;
    let key = flat[ranked.first()?.source].node;
    text_fields(key, ios, false).first().map(|t| (*t).to_owned())
}

/// The display that has what `q` names, for a query the main one has nothing for.
pub fn other_display(frame: &ObserveFrame, q: &Query) -> Option<i64> {
    let ios = frame.platform == "ios";
    let main = super::main_display(frame);
    frame.displays.iter().map(|d| d.id).filter(|&id| id != main).find(|&id| {
        let flat = super::flatten_on(frame, id);
        if q.matching.legacy {
            return !legacy_hits(&flat, q, ios).is_empty();
        }
        let found = scope_of(&flat, q, ios, None, false).and_then(|scope| hits(&flat, q, ios, Intent::Tap, scope));
        found.is_ok_and(|(ranked, _)| !ranked.is_empty())
    })
}

/// The input field `q` names, for text that is to be typed (#5113). A text is looked for among the
/// fields' hints as well when what it matched is no field: a caption beside a field often says what
/// the field's hint does. An `index` or `unique` picks among those hints, and among all that matched
/// when a field did. `None` when that is [`resolve`]'s to pick, or `q` names no field.
pub fn resolve_field<'a>(frame: &'a ObserveFrame, q: &Query) -> Option<Resolved<'a>> {
    let certain = q.index.is_some() || q.strategy != Strategy::First;
    let is_field = |r: &Resolved<'_>| r.node.role == Role::TextField || r.matched.role == Role::TextField;
    if let Some(r) = resolve_all(frame, q, Intent::Tap).ok()?.into_iter().find(is_field) {
        return (!certain).then_some(r);
    }
    if q.matching.legacy || q.sibling.is_some() || q.text_clause().is_none() {
        return None;
    }
    let flat = flatten(frame);
    let ios = frame.platform == "ios";
    let scope = scope_of(&flat, q, ios, None, false).ok()?;
    let (mut found, mode) = matched_in(&flat, (visible(&flat, scope), scope), q, ios, Hints::Only).ok()?;
    rank(&flat, &mut found, Intent::Tap, ios);
    let ranked: Vec<Hit> = found.into_iter().map(|n| Hit { target: n, source: n }).collect();
    let hit = *pick(&flat, q, &ranked, ios).ok()?;
    Some(Resolved { merged: merged(&flat, q, &ranked, hit, ios), ..resolved(&flat, frame, hit, mode)? })
}

fn resolve_visible<'a>(frame: &'a ObserveFrame, q: &Query, intent: Intent) -> Result<Resolved<'a>, Error> {
    let flat = flatten(frame);
    let ios = frame.platform == "ios";
    let scope = scope_of(&flat, q, ios, None, q.strategy == Strategy::Unique)?;
    let (ranked, mode) = hits(&flat, q, ios, intent, scope)?;
    let hit = *pick(&flat, q, &ranked, ios)?;
    let found = resolved(&flat, frame, hit, mode).ok_or(Error::NotFound)?;
    Ok(Resolved { merged: merged(&flat, q, &ranked, hit, ios), ..found })
}
