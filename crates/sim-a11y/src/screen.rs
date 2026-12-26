//! Telling screens apart from the accessibility tree alone (#4040): no code in the app, so a
//! navigation graph is built from what `watch` already reads.
//!
//! A [`ScreenFingerprint`] keeps what makes a screen that screen (the structure, resource ids and
//! identifiers, titles and tab labels, the selected tab) and drops what changes while the user
//! stays on it: the text of rows and values, bounds (a scroll moves them), which rows a list
//! currently shows, and the software keyboard. [`Detector`] settles a stream of observations into
//! screens and transitions, each with a confidence.
//!
//! Every name and node the tree gives is *inferred*: a title or tab is what the screen shows, never
//! the app's own route. Only a frame whose app embeds the AutoMobile SDK has that ([`sdk_identity`],
//! #4553). [`Names`] lets the user rename.
//!
//! A name comes from the first tier that has one (#4475): the user's, then the SDK's route, then the
//! foreground app window's accessibility pane title (Android: `View.setAccessibilityPaneTitle`, Compose
//! `semantics { paneTitle }`, which apps set to announce a screen or pane change; AutoMobile's
//! `deriveAndroidScreenIdentity` takes it as its medium-confidence key after the SDK's route), then
//! a heading or title bar, the selected tab and the activity, which are read off the layout.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::automobile::WindowRef;
use crate::wire::{ObserveFrame, Window};
use crate::{A11yNode, Role};

/// What identifies a screen. Equal `hash` and similar `content` is the same screen: see [`same_screen`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenFingerprint {
    /// 16 hex digits over the chrome (the tree outside scrolling containers, in order) and the
    /// selected tabs inside them.
    pub hash: String,
    /// The distinct kinds of element inside scrolling containers (role and class, no text or id): which rows a scroll shows changes, their kinds mostly don't.
    pub content: BTreeSet<String>,
    /// The first pane title in the tree (`native.pane_title`, Android), when it has one. It is part
    /// of `hash`: the same layout under another pane title is another screen (#4475).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_title: Option<String>,
}

/// Where a screen's name came from, most trustworthy first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameSource {
    /// The user renamed it.
    User,
    /// The app's own route, as its AutoMobile SDK last reported it (#4553).
    SdkRoute,
    /// The foreground app window's accessibility pane title (`native.pane_title`, Android): text the
    /// app set to say which screen it is, not one read off the layout.
    PaneTitle,
    /// A heading or a title bar's text.
    Title,
    /// The selected tab's label.
    Tab,
    /// The foreground activity (Android), given by the caller.
    Activity,
    /// Nothing to name it by.
    None,
}

/// How likely a pane title is what a person calls the screen: above a title read off the layout
/// (0.9), as the app declared it.
pub const PANE_TITLE_CONFIDENCE: f32 = 0.95;
/// How likely the SDK's route is what a person calls the screen: the app's own name for it.
pub const SDK_ROUTE_CONFIDENCE: f32 = 0.98;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenName {
    pub name: String,
    pub source: NameSource,
    /// 0 to 1: how likely the name is what a person calls the screen.
    pub confidence: f32,
    /// A name read off the tree is a guess, never shown as the app's route. False for the route itself.
    pub inferred: bool,
}

/// Whether a node is the software keyboard (its subtree is not part of the app's screen).
fn is_keyboard(n: &A11yNode) -> bool {
    let class = native_str(n, "class").or_else(|| native_str(n, "base_class")).unwrap_or_default();
    let package = native_str(n, "package").unwrap_or_default();
    class.contains("UIKeyboard")
        || class.contains("UIRemoteKeyboard")
        || class.contains("UIInputSetContainer")
        || class.contains("UIInputWindowController")
        || package.contains("inputmethod")
}

fn native_str<'a>(n: &'a A11yNode, key: &str) -> Option<&'a str> {
    n.native.get(key).and_then(|v| v.as_str())
}

fn scrolls(n: &A11yNode) -> bool {
    matches!(n.role, Role::ScrollView | Role::List) || n.actions.iter().any(|a| a.starts_with("scroll"))
}

/// An id's last segment: `com.app:id/title` is `title`.
fn short_id(id: &str) -> &str {
    id.rsplit(['/', ':', '.']).next().unwrap_or(id)
}

fn is_tab_like(n: &A11yNode) -> bool {
    let class = native_str(n, "class").unwrap_or_default();
    n.role == Role::Tab || class.contains("TabBar") || class.contains("BottomNavigationItem") || class.contains("TabView")
}

/// Whether the node's text names the screen: a heading, text in a title bar, or the text an
/// AppCompat or Material toolbar draws (a `TextView` without an id under a `Toolbar`). Not inside
/// a scrolling container, where `title` is every row's.
fn is_title(n: &A11yNode, parent: Option<&A11yNode>) -> bool {
    if n.label.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    if n.heading == Some(true) || n.role == Role::Heading {
        return true;
    }
    if n.role != Role::Text {
        return false;
    }
    let in_bar = parent.and_then(|p| native_str(p, "class")).is_some_and(|c| c.contains("Toolbar") || c.contains("ActionBar"));
    in_bar
        || n.identifier
            .as_deref()
            .map(|i| short_id(i).to_ascii_lowercase())
            .is_some_and(|i| i.contains("title") && !i.contains("summary") || i == "toolbar" || i == "action_bar")
}

/// The structural line of a node: its kind, never its text or place.
fn kind(n: &A11yNode) -> String {
    let class = native_str(n, "class").unwrap_or_default();
    format!("{}|{}|{}", n.role.as_str(), class, n.identifier.as_deref().unwrap_or_default())
}

/// What the walk collects: the chrome in order, the kinds of what scrolls (role and class only: a
/// row's id is per row or per datum, so a scroll shows others), and the selected tabs inside
/// scrolling bars, which stay part of the identity.
#[derive(Default)]
struct Lines {
    chrome: Vec<String>,
    content: BTreeSet<String>,
    selected: BTreeSet<String>,
}

fn walk(n: &A11yNode, parent: Option<&A11yNode>, depth: usize, in_scroll: bool, out: &mut Lines) {
    if is_keyboard(n) {
        return;
    }
    if in_scroll {
        out.content.insert(format!("{}|{}", n.role.as_str(), native_str(n, "class").unwrap_or_default()));
        if is_tab_like(n) && n.selected == Some(true) {
            out.selected.insert(format!("{}|{}", kind(n), n.label.as_deref().unwrap_or_default()));
        }
    } else {
        let mut line = format!("{depth}|{}", kind(n));
        if is_title(n, parent) || is_tab_like(n) {
            line.push('|');
            line.push_str(n.label.as_deref().unwrap_or_default());
        }
        if is_tab_like(n) && n.selected == Some(true) {
            line.push_str("|selected");
        }
        out.chrome.push(line);
    }
    let inside = in_scroll || scrolls(n);
    for c in &n.children {
        walk(c, Some(n), depth + 1, inside, out);
    }
}

/// The fingerprint of a screen's tree (an app window's root).
pub fn fingerprint(root: &A11yNode) -> ScreenFingerprint {
    let mut lines = Lines::default();
    walk(root, None, 0, false, &mut lines);
    let Lines { chrome, content, selected } = lines;
    let mut text = chrome.join("\n");
    for s in &selected {
        text.push_str("\n~");
        text.push_str(s);
    }
    // AutoMobile's `[package, paneTitle]` key: the app's own name for the screen is part of what it is.
    let pane_title = first_pane_title(root).map(str::to_owned);
    if let Some(title) = &pane_title {
        text.push_str("\n^");
        text.push_str(first_package(root).unwrap_or_default());
        text.push('|');
        text.push_str(title);
    }
    let digest = Sha256::digest(text.as_bytes());
    let hash = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    ScreenFingerprint { hash, content, pane_title }
}

/// The overlap of the two content sets: the share of the smaller one the larger holds. Scrolling
/// shows a subset of a list's kinds, so a subset is a match (two empty sets are identical).
pub fn content_similarity(a: &ScreenFingerprint, b: &ScreenFingerprint) -> f32 {
    let both = a.content.intersection(&b.content).count();
    let least = a.content.len().min(b.content.len());
    if least == 0 { 1.0 } else { both as f32 / least as f32 }
}

/// The least [`content_similarity`] of two trees on one chrome that still reads as one screen.
pub const SAME_SCREEN_SIMILARITY: f32 = 0.5;

/// Whether two fingerprints are the same screen: the same chrome and similar kinds of content.
pub fn same_screen(a: &ScreenFingerprint, b: &ScreenFingerprint) -> bool {
    a.hash == b.hash && content_similarity(a, b) >= SAME_SCREEN_SIMILARITY
}

/// The first pane title in `n`'s tree in document order (AutoMobile's `firstPaneTitle`), trimmed,
/// skipping the software keyboard.
fn first_pane_title(n: &A11yNode) -> Option<&str> {
    if is_keyboard(n) {
        return None;
    }
    native_str(n, "pane_title").map(str::trim).filter(|t| !t.is_empty()).or_else(|| n.children.iter().find_map(first_pane_title))
}

/// The package of the first node that names one in document order, the keyboard skipped.
fn first_package(n: &A11yNode) -> Option<&str> {
    if is_keyboard(n) {
        return None;
    }
    native_str(n, "package").filter(|p| !p.is_empty()).or_else(|| n.children.iter().find_map(first_package))
}

/// Where a detected screen's key came from, most trustworthy first (#4475). AutoMobile's tiers are the
/// SDK's route (high confidence), then `[package, paneTitle]` (medium); a tree alone has no route, so
/// it is only in a frame's identity ([`stamp_sdk_route`]). [`identity`] falls back to the inferred fingerprint for a screen the [`Detector`] must key;
/// what a frame says ([`identity_frame`], `screen_identity`) is AutoMobile's [`ScreenIdentity`]: none
/// without a signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityTier {
    /// The foreground app window's `[package, paneTitle]`: what the app says the screen is.
    PaneTitle,
    /// The inferred [`ScreenFingerprint`]'s hash.
    Fingerprint,
}

/// How an identity was made, AutoMobile's `ScreenIdentity.source`: `heuristic` is read off the
/// accessibility tree, `sdk` is the app's own route (#4553).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentitySource {
    Heuristic,
    Sdk,
}

/// The platform an identity was read on, AutoMobile's `ScreenIdentity.platform`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityPlatform {
    Android,
    Ios,
}

/// How far to trust an identity, AutoMobile's words (`ScreenIdentity.confidence`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityConfidence {
    High,
    Medium,
    Low,
}

/// What an identity was made of (AutoMobile's `components`, in snake case): Android's pane title is
/// `bundle_id` and `navigation_title`; iOS's are `IosScreenIdentity`'s signals ([`crate::ios_identity`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityComponents {
    /// The app's package or bundle id: AutoMobile's `bundleId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// `source: sdk`: the route the app is on, AutoMobile's `navigationRoute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation_route: Option<String>,
    /// The pane title (Android) or the navigation bar's title (iOS): AutoMobile's `navigationTitle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation_title: Option<String>,
    /// iOS: the selected tab's label or identifier. `source: sdk`: the tab the route is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_tab: Option<String>,
    /// iOS: the class of the alert or sheet showing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal_class: Option<String>,
    /// iOS: the first text of the alert, sheet or popover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal_title: Option<String>,
    /// iOS: `popover` when a popover is showing. `source: sdk`: how the app says the route is presented.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
    /// iOS: the focused element's identifier, else its label, else its class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_element_id: Option<String>,
    /// iOS: true when the software keyboard is up, absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_visible: Option<bool>,
}

/// What an observe frame says its screen is (`screen_identity`): AutoMobile's `ScreenIdentity`
/// (`{platform, source, confidence, key, components}`) in snake case. A key two reads of one screen
/// share and two screens don't, with how far to trust it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenIdentity {
    pub platform: IdentityPlatform,
    pub source: IdentitySource,
    pub confidence: IdentityConfidence,
    /// Android: AutoMobile's `[["package", p], ["paneTitle", t]]`. iOS: its `makeKey` of the signals.
    pub key: String,
    pub components: IdentityComponents,
}

/// What the [`Detector`] keeps of a screen: its key in the tier that gave it, which has the inferred
/// fingerprint as a last tier a frame's [`ScreenIdentity`] doesn't (a navigation graph needs a key for every screen).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenKey {
    pub tier: IdentityTier,
    pub source: IdentitySource,
    /// `PaneTitle`: AutoMobile's `[["package", p], ["paneTitle", t]]` (package empty when no node
    /// names one); `Fingerprint`: the fingerprint's hash.
    pub key: String,
    /// 0 to 1. A pane title's 0.7 is AutoMobile's `medium`.
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub components: IdentityComponents,
}

fn is_default(c: &IdentityComponents) -> bool {
    *c == IdentityComponents::default()
}

/// The confidence of a key from a pane title (AutoMobile's "medium") and from the inferred fingerprint.
pub const PANE_TITLE_IDENTITY_CONFIDENCE: f64 = 0.7;
pub const FINGERPRINT_IDENTITY_CONFIDENCE: f64 = 0.5;

fn pane_title_key_string(package: &str, pane_title: &str) -> String {
    serde_json::json!([["package", package], ["paneTitle", pane_title]]).to_string()
}

fn pane_title_components(package: &str, pane_title: &str) -> IdentityComponents {
    IdentityComponents { bundle_id: Some(package.to_owned()), navigation_title: Some(pane_title.to_owned()), ..Default::default() }
}

/// AutoMobile's Android identity for `package` showing `pane_title` (`deriveAndroidScreenIdentity`'s
/// second tier): `[["package", package], ["paneTitle", pane_title]]`, medium confidence.
pub fn pane_title_identity(package: &str, pane_title: &str) -> ScreenIdentity {
    ScreenIdentity {
        platform: IdentityPlatform::Android,
        source: IdentitySource::Heuristic,
        confidence: IdentityConfidence::Medium,
        key: pane_title_key_string(package, pane_title),
        components: pane_title_components(package, pane_title),
    }
}

/// What an app's AutoMobile SDK said of a navigation: a `navigation` event's fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SdkRoute {
    pub destination: String,
    pub arguments: BTreeMap<String, String>,
    pub metadata: BTreeMap<String, String>,
}

/// AutoMobile's identity of a screen its app named (`deriveSdkNavigationScreenIdentity`): the key is
/// the app, the route, the tab, the presentation and the arguments. `None` for a blank route.
pub fn sdk_identity(platform: IdentityPlatform, app: &str, route: &SdkRoute) -> Option<ScreenIdentity> {
    fn said(s: Option<&String>) -> Option<String> {
        s.map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_owned)
    }
    let destination = said(Some(&route.destination))?;
    let meta = |k: &str| said(route.metadata.get(k));
    let switched = || (route.metadata.get("type").map(String::as_str) == Some("tab_switch")).then(|| destination.clone());
    let tab = said(route.arguments.get("tab")).or_else(|| meta("tab")).or_else(switched);
    let presentation = meta("presentation").or_else(|| meta("modal")).or_else(|| meta("sheet"));
    let mut key = vec![vec!["bundle".to_owned(), app.to_owned()], vec!["route".to_owned(), destination.clone()]];
    key.extend(tab.iter().map(|t| vec!["tab".to_owned(), t.clone()]));
    key.extend(presentation.iter().map(|p| vec!["presentation".to_owned(), p.clone()]));
    let mut arguments: Vec<(String, String)> =
        route.arguments.iter().filter_map(|(k, v)| Some((said(Some(k))?, said(Some(v))?))).filter(|(k, _)| k != "tab").collect();
    // In JavaScript's order, by UTF-16 unit.
    arguments.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    key.extend(arguments.into_iter().map(|(k, v)| vec!["argument".to_owned(), k, v]));
    Some(ScreenIdentity {
        platform,
        source: IdentitySource::Sdk,
        confidence: IdentityConfidence::High,
        key: serde_json::json!(key).to_string(),
        components: IdentityComponents {
            bundle_id: Some(app.to_owned()),
            navigation_route: Some(destination),
            selected_tab: tab,
            presentation,
            ..Default::default()
        },
    })
}

/// Puts the SDK's route in an observe frame's `screen_identity`, ahead of what its tree says, as
/// AutoMobile's collectors do: `route` answers for the app in front. An iOS alert or sheet stays, as
/// it is over whatever route the app is on.
pub fn stamp_sdk_route(observe: &mut serde_json::Value, route: impl FnOnce(&str) -> Option<SdkRoute>) {
    let says = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let (platform, app) = match observe.get("platform").and_then(|p| p.as_str()) {
        Some("android") => (IdentityPlatform::Android, says(observe.pointer("/primary_window/app"))),
        Some("ios") if observe.pointer("/screen_identity/components/modal_class").is_none() => {
            (IdentityPlatform::Ios, crate::ios_identity::front_app(observe))
        }
        _ => return,
    };
    let Some(identity) = app.and_then(|app| sdk_identity(platform, &app, &route(&app)?)) else { return };
    if let Some(members) = observe.as_object_mut() {
        members.insert("screen_identity".into(), serde_json::json!(identity));
    }
}

/// The route a frame's identity holds, when it is the SDK's.
pub fn sdk_route_of(frame: &ObserveFrame) -> Option<&str> {
    let identity = frame.screen_identity.as_ref().filter(|i| i.source == IdentitySource::Sdk)?;
    identity.components.navigation_route.as_deref()
}

/// The key of the screen whose app window root is `root`: its pane title's, else its
/// fingerprint's (a screen the [`Detector`] keeps needs a key; a frame's own has none without a pane
/// title, [`identity_frame`]).
pub fn identity(root: &A11yNode) -> ScreenKey {
    identity_of(root, &fingerprint(root))
}

fn identity_of(root: &A11yNode, fp: &ScreenFingerprint) -> ScreenKey {
    match &fp.pane_title {
        Some(title) => {
            let package = first_package(root).unwrap_or_default();
            ScreenKey {
                tier: IdentityTier::PaneTitle,
                source: IdentitySource::Heuristic,
                key: pane_title_key_string(package, title),
                confidence: PANE_TITLE_IDENTITY_CONFIDENCE,
                components: pane_title_components(package, title),
            }
        }
        None => ScreenKey {
            tier: IdentityTier::Fingerprint,
            source: IdentitySource::Heuristic,
            key: fp.hash.clone(),
            confidence: FINGERPRINT_IDENTITY_CONFIDENCE,
            components: IdentityComponents::default(),
        },
    }
}

/// The identity of an Android observe frame's screen, as AutoMobile's observe result says it
/// (`screenIdentity`): the pane title of the foreground app window ([`foreground_app_window`]) under
/// the primary window's package; `None` without a package, an app window with a tree or a pane
/// title, as AutoMobile has none then and never guesses from text a scroll can move. Not
/// [`identity`]'s fingerprint fallback. (iOS: [`crate::ios_identity`].)
pub fn identity_frame(frame: &ObserveFrame) -> Option<ScreenIdentity> {
    let window = foreground_app_window(frame)?;
    let package = identity_package(frame.primary_window.as_ref(), window.app.as_deref())?;
    let root = window.root.as_ref()?.to_a11y();
    Some(pane_title_identity(package, first_pane_title(&root)?))
}

/// The package an identity is keyed by: the primary window's (AutoMobile's capture package), else the
/// foreground window's own; `None` when neither says one.
pub fn identity_package<'a>(primary: Option<&'a crate::wire::PrimaryWindow>, window_app: Option<&'a str>) -> Option<&'a str> {
    primary.and_then(|p| p.app.as_deref()).or(window_app).map(str::trim).filter(|p| !p.is_empty())
}

/// The app window the user is looking at (AutoMobile's `foregroundAppWindow`): the primary window
/// when it is an application window with a tree, else the focused, the active or the topmost
/// application window of the primary window's app (any app when it names none), on the primary
/// window's display. Answers the index in `windows`.
pub fn foreground_app(primary: Option<&crate::wire::PrimaryWindow>, windows: &[WindowRef<'_>]) -> Option<usize> {
    let named = primary.and_then(|p| windows.iter().position(|w| w.id == p.window));
    if let Some(i) = named.filter(|&i| windows[i].kind == "app" && windows[i].has_root) {
        return Some(i);
    }
    let package = primary.and_then(|p| p.app.as_deref());
    let display = named.map(|i| windows[i].display);
    let apps: Vec<usize> = (0..windows.len())
        .filter(|&i| {
            let w = &windows[i];
            w.kind == "app"
                && w.has_root
                && display.is_none_or(|d| d == w.display)
                && (package.is_none() || w.app.is_none() || w.app == package)
        })
        .collect();
    apps.iter()
        .copied()
        .find(|&i| windows[i].focused)
        .or_else(|| apps.iter().copied().find(|&i| windows[i].active))
        .or_else(|| apps.iter().copied().max_by_key(|&i| windows[i].layer))
}

/// The app window the user is looking at in `frame` ([`foreground_app`]). System windows, the
/// keyboard and dialogs of other kinds never name the app's screen: the status bar's own pane title
/// is on every capture. `None` without an application window that has a tree.
pub fn foreground_app_window(frame: &ObserveFrame) -> Option<&Window> {
    let refs: Vec<WindowRef<'_>> = frame
        .windows
        .iter()
        .map(|w| WindowRef {
            id: w.id,
            display: w.display,
            kind: &w.kind,
            app: w.app.as_deref(),
            layer: w.layer,
            focused: w.focused,
            active: w.active,
            has_root: w.root.is_some(),
        })
        .collect();
    frame.windows.get(foreground_app(frame.primary_window.as_ref(), &refs)?)
}

/// The SDK's route, else [`name`] of the foreground app window of an observe frame
/// ([`foreground_app_window`]); `None` without one.
pub fn name_frame(frame: &ObserveFrame, activity: Option<&str>) -> Option<ScreenName> {
    let root = foreground_app_window(frame)?.root.as_ref()?;
    if let Some(route) = sdk_route_of(frame) {
        return Some(ScreenName {
            name: route.to_owned(),
            source: NameSource::SdkRoute,
            confidence: SDK_ROUTE_CONFIDENCE,
            inferred: false,
        });
    }
    Some(name(&root.to_a11y(), activity))
}

/// Names a screen from its pane title, else its title, else its selected tab, else `activity`. A
/// pane title is what the app says the screen is; a title is more likely than a tab to be what a
/// person calls the screen; an activity is a class name, the least.
pub fn name(root: &A11yNode, activity: Option<&str>) -> ScreenName {
    type Want<'w> = &'w dyn Fn(&A11yNode, Option<&A11yNode>) -> bool;
    fn first<'a>(n: &'a A11yNode, parent: Option<&A11yNode>, want: Want, in_scroll: bool) -> Option<&'a str> {
        if is_keyboard(n) {
            return None;
        }
        if !in_scroll && want(n, parent) {
            return n.label.as_deref();
        }
        let inside = in_scroll || scrolls(n);
        n.children.iter().find_map(|c| first(c, Some(n), want, inside))
    }
    let guess = |name: &str, source, confidence| ScreenName { name: name.trim().to_string(), source, confidence, inferred: true };
    if let Some(t) = first_pane_title(root) {
        return guess(t, NameSource::PaneTitle, PANE_TITLE_CONFIDENCE);
    }
    if let Some(t) = first(root, None, &is_title, false) {
        return guess(t, NameSource::Title, 0.9);
    }
    if let Some(t) =
        first(root, None, &|n, _| is_tab_like(n) && n.selected == Some(true) && n.label.as_deref().is_some_and(|l| !l.is_empty()), false)
    {
        return guess(t, NameSource::Tab, 0.6);
    }
    if let Some(a) = activity.filter(|a| !a.is_empty()) {
        return guess(a.rsplit('.').next().unwrap_or(a), NameSource::Activity, 0.4);
    }
    guess("Unnamed screen", NameSource::None, 0.0)
}

/// The user's names for screens, by fingerprint hash.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Names(BTreeMap<String, String>);

impl Names {
    pub fn rename(&mut self, hash: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            self.0.remove(hash);
        } else {
            self.0.insert(hash.to_string(), name.to_string());
        }
    }

    /// `guess`, unless the user named the screen: theirs wins, with full confidence, but is still
    /// not the app's own route.
    pub fn resolve(&self, hash: &str, guess: ScreenName) -> ScreenName {
        match self.0.get(hash) {
            Some(n) => ScreenName { name: n.clone(), source: NameSource::User, confidence: 1.0, inferred: true },
            None => guess,
        }
    }
}

/// A screen the detector has settled on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    /// Numbered from 0 in the order first seen.
    pub id: usize,
    pub fingerprint: ScreenFingerprint,
    pub name: ScreenName,
    /// The tier that identified the screen when it was first seen ([`identity`]).
    pub identity: ScreenKey,
    pub visits: u32,
}

/// A move between two settled screens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub from: usize,
    pub to: usize,
    /// 1 for a screen already known exactly, lower for a match by similarity, and 0.7 for a new one.
    pub confidence: f32,
    pub new_screen: bool,
}

/// Settles a stream of trees into screens. A tree counts once it is read `settle` times in a row
/// as the same screen: mid-animation reads don't make screens.
#[derive(Debug)]
pub struct Detector {
    screens: Vec<Screen>,
    current: Option<usize>,
    pending: Option<(ScreenFingerprint, ScreenName, ScreenKey, u32)>,
    settle: u32,
}

impl Detector {
    pub fn new(settle: u32) -> Self {
        Self { screens: Vec::new(), current: None, pending: None, settle: settle.max(1) }
    }

    pub fn screens(&self) -> &[Screen] {
        &self.screens
    }

    pub fn current(&self) -> Option<&Screen> {
        self.current.map(|i| &self.screens[i])
    }

    /// One read of the app's tree. Returns the transition when the screen changed and settled.
    pub fn observe(&mut self, root: &A11yNode, activity: Option<&str>) -> Option<Transition> {
        let fp = fingerprint(root);
        let seen = match &mut self.pending {
            Some((p, _, _, n)) if same_screen(p, &fp) => {
                *n += 1;
                *n
            }
            _ => {
                self.pending = Some((fp.clone(), name(root, activity), identity_of(root, &fp), 1));
                1
            }
        };
        if seen < self.settle {
            return None;
        }
        let (fp, nm, who, _) = self.pending.take()?;
        if self.current.is_some_and(|c| same_screen(&self.screens[c].fingerprint, &fp)) {
            return None;
        }
        let best = self
            .screens
            .iter()
            .filter(|s| same_screen(&s.fingerprint, &fp))
            .map(|s| (s.id, content_similarity(&s.fingerprint, &fp)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let (to, confidence, new_screen) = match best {
            Some((id, sim)) => (id, sim, false),
            None => {
                let id = self.screens.len();
                self.screens.push(Screen { id, fingerprint: fp, name: nm, identity: who, visits: 0 });
                (id, 0.7, true)
            }
        };
        self.screens[to].visits += 1;
        let from = self.current.replace(to);
        // The first screen has no `from`: it moves from itself.
        Some(Transition { from: from.unwrap_or(to), to, confidence, new_screen })
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
