//! `widgets` on Android (#3050): an app's home-screen widgets (app widgets) listed, bound, read and
//! removed.
//!
//! - **list**: the providers installed and the widget ids bound, from the appwidget service's dump.
//!   Stock runs `dumpsys appwidget` over adb; native has simee's guest agent call the same dump
//!   (`IBinder.dump` as shell), so both paths read one text with [`parse_dump`]. On every release the
//!   dump prints a provider's sizes as the raw `TypedValue` complex its XML gave (`min=(38401x25601)`
//!   is 150x100 dp; the client converts them in `AppWidgetProviderInfo.updateDimensions`), so sizes
//!   are reported as the value and unit the XML declared, never as guessed pixels.
//! - **bind**: the native path only. The agent grants `com.android.shell` the bind permission (what
//!   the stock `appwidget grantbind` would, which `cmd appwidget` lacks as a shell command on API 35), allocates an id under simee's own host ([`SIMEE_HOST_ID`]) and binds
//!   it to the provider. The provider then sees an instance (its `onUpdate`), and `list` names it;
//!   nothing is on the home screen. No stock command binds a widget: `appwidget` only grants and
//!   revokes.
//! - **read**: the widgets on screen, from the accessibility tree (native: observe's frame; stock:
//!   `uiautomator dump`). A launcher hosts each in an `AppWidgetHostView` labeled with the widget's
//!   name (Launcher3's `LauncherAppWidgetHostView`); [`on_screen`] gives each one's bounds and the
//!   texts inside. The widget picker's previews (inside a `WidgetCell`) are left out.
//! - **remove**: the native path only, and only an id simee's host bound (`delete` as its host). A
//!   widget on a launcher's home screen belongs to the launcher's host; Launcher3 removes one only
//!   by a drag to its Remove target, so it is refused with that said.

use serde_json::{Value, json};

/// The package simee's agent binds as (the shell user's own).
pub const SHELL_PACKAGE: &str = "com.android.shell";

/// The host id simee's agent allocates widget ids under, beside the launcher's (Launcher3 uses 1024).
pub const SIMEE_HOST_ID: i32 = 0x51ee;

/// What a `widgets` call does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// The providers and bound ids, optionally of one package (`bundle_id`, or its alias `package`).
    List { package: Option<String> },
    /// Allocate an id under simee's host and bind it to `provider`.
    Bind { provider: Component },
    /// The widgets on screen, optionally only those whose name is `name` (case-insensitive).
    Read { name: Option<String> },
    /// Delete a widget id simee's host bound.
    Remove { id: i32 },
}

/// Every action, as `action` takes them.
pub const ACTIONS: &[&str] = &["list", "bind", "read", "remove"];

impl Action {
    /// The request in `p`, checked before anything reaches the device.
    pub fn parse(p: &Value) -> Result<Action, String> {
        let text = |k: &str| -> Result<Option<String>, String> {
            match p.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_owned())),
                Some(_) => Err(format!("`{k}` must be a non-empty string")),
            }
        };
        let action = text("action")?.unwrap_or_else(|| "list".to_owned());
        match action.as_str() {
            "list" => Ok(Action::List { package: text("bundle_id")? }),
            "bind" => {
                let provider = text("provider")?.ok_or("`bind` needs `provider`: a provider's component from `list` (package/class)")?;
                Ok(Action::Bind { provider: Component::parse(&provider)? })
            }
            "read" => Ok(Action::Read { name: text("name")? }),
            "remove" => {
                let id = p
                    .get("id")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or("`remove` needs `id`: a widget id from `list` that simee bound")?;
                Ok(Action::Remove { id })
            }
            other => Err(format!("`action` must be one of {}, not `{other}`", ACTIONS.join(", "))),
        }
    }

    /// Whether the action has a stock path (`list` and `read`; no shell command binds or deletes).
    pub fn has_stock(&self) -> bool {
        matches!(self, Action::List { .. } | Action::Read { .. })
    }

    /// What the stock path answers for an action it can't do.
    pub fn no_stock(&self) -> String {
        let what = match self {
            Action::Bind { .. } => "binds a widget (`appwidget` only grants and revokes the bind permission)",
            _ => "deletes a widget id (only its host can)",
        };
        format!("no stock command {what}; use backend native (simee's guest agent, API 30 and newer)")
    }
}

/// A provider's component, `package/class` (a class starting with `.` is under the package).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub package: String,
    pub class: String,
}

impl Component {
    pub fn parse(text: &str) -> Result<Component, String> {
        let bad = || format!("`{text}` isn't a provider component (package/class, as `list` gives it)");
        let (package, class) = text.split_once('/').ok_or_else(bad)?;
        let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$'));
        if !ok(package) || !ok(class) {
            return Err(bad());
        }
        let class = if class.starts_with('.') { format!("{package}{class}") } else { class.to_owned() };
        Ok(Component { package: package.to_owned(), class })
    }

    /// `package/class`, as `ComponentName.flattenToString` writes it.
    pub fn flat(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }
}

/// A size the dump prints: a `TypedValue` complex, decoded to its value and unit (dp for a layout).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
    pub unit: &'static str,
}

impl Size {
    fn from_dump(w: i64, h: i64) -> Size {
        // A width and height in two units would be a malformed XML; the width's unit is said.
        let (width, unit) = complex_dimension(w);
        Size { width, height: complex_dimension(h).0, unit }
    }

    fn to_json(self) -> Value {
        json!({"width": self.width, "height": self.height, "unit": self.unit})
    }
}

/// A `TypedValue` complex dimension, as AOSP encodes it: bits 0-3 the unit (0 px, 1 dp, 2 sp, 3 pt,
/// 4 in, 5 mm), bits 4-5 the radix (the mantissa's binary point: 23p0, 16p7, 8p15 or 0p23), bits 8-31
/// the signed mantissa (`complexToFloat`). `38401` (`0x9601`) is 150 dp.
pub fn complex_dimension(raw: i64) -> (f64, &'static str) {
    let c = raw as u32 as i32;
    const RADIX: [f64; 4] = [1.0, 1.0 / 128.0, 1.0 / 32768.0, 1.0 / 8_388_608.0];
    let value = f64::from(c & !0xff) / 256.0 * RADIX[((c >> 4) & 3) as usize];
    let unit = match c & 0xf {
        0 => "px",
        1 => "dp",
        2 => "sp",
        3 => "pt",
        4 => "in",
        5 => "mm",
        _ => "unknown",
    };
    (value, unit)
}

/// `AppWidgetProviderInfo`'s widget categories, lowest bit first.
const CATEGORIES: &[(u32, &str)] = &[(1, "home_screen"), (2, "keyguard"), (4, "search_box"), (8, "not_keyguard")];

/// One installed provider.
#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub component: Component,
    pub user: u32,
    pub uid: u32,
    pub min: Size,
    pub min_resize: Size,
    pub update_period_ms: u64,
    pub resize_mode: u32,
    pub category: u32,
    /// Its package is gone (a provider kept for a widget still bound).
    pub zombie: bool,
}

/// One bound widget id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Widget {
    pub id: i32,
    pub provider: Option<Component>,
    pub host_package: String,
    pub host_id: i32,
    pub user: u32,
}

impl Widget {
    /// Whether simee's own host holds it (so `remove` may delete it).
    pub fn simee_bound(&self) -> bool {
        self.host_package == SHELL_PACKAGE && self.host_id == SIMEE_HOST_ID
    }
}

/// What the appwidget service's dump says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dump {
    pub providers: Vec<Provider>,
    pub widgets: Vec<Widget>,
    /// Provider rows simee couldn't read (a class name outside `[A-Za-z0-9._$]`), left out.
    pub skipped: usize,
}

/// `key:value` of a `ProviderId{user:0, app:10151, cmp:ComponentInfo{pkg/cls}}` or `HostId{..}`.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let at = text.find(&format!("{key}:"))? + key.len() + 1;
    let rest = &text[at..];
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn component_in(text: &str) -> Option<Component> {
    let at = text.find("ComponentInfo{")? + "ComponentInfo{".len();
    let rest = &text[at..];
    Component::parse(&rest[..rest.find('}')?]).ok()
}

/// `name=(WxH)` in a provider's line.
fn pair(line: &str, name: &str) -> Option<(i64, i64)> {
    let at = line.find(&format!("{name}=("))? + name.len() + 2;
    let rest = &line[at..];
    let (w, h) = rest[..rest.find(')')?].split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn number<T: std::str::FromStr>(line: &str, name: &str) -> Option<T> {
    let at = line.find(&format!("{name}="))? + name.len() + 1;
    let rest = &line[at..];
    rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())].parse().ok()
}

/// The appwidget service's dump (`dumpsys appwidget`). A text with no `Providers:` section (a missing
/// service, an error) is an error, never an empty list; one provider row that can't be read is
/// skipped and counted in [`Dump::skipped`], not an error for the rest.
pub fn parse_dump(text: &str) -> Result<Dump, String> {
    if !text.lines().any(|l| l.trim_end() == "Providers:") {
        let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("nothing");
        return Err(format!("the appwidget service's dump has no Providers section (it printed: {first})"));
    }
    let mut dump = Dump::default();
    let mut section = "";
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if !line.starts_with(' ') && trimmed.ends_with(':') {
            section = trimmed;
            i += 1;
            continue;
        }
        match section {
            "Providers:" if trimmed.starts_with('[') && trimmed.contains("] provider ") => {
                let next = lines.get(i + 1).copied().unwrap_or_default();
                let Some(component) = component_in(trimmed) else {
                    dump.skipped += 1;
                    i += 2;
                    continue;
                };
                let (mw, mh) = pair(next, "min").unwrap_or_default();
                let (rw, rh) = pair(next, "minResize").unwrap_or_default();
                dump.providers.push(Provider {
                    component,
                    user: field(trimmed, "user").and_then(|v| v.parse().ok()).unwrap_or_default(),
                    uid: field(trimmed, "app").and_then(|v| v.parse().ok()).unwrap_or_default(),
                    min: Size::from_dump(mw, mh),
                    min_resize: Size::from_dump(rw, rh),
                    update_period_ms: number(next, "updatePeriodMillis").unwrap_or_default(),
                    resize_mode: number(next, "resizeMode").unwrap_or_default(),
                    category: number(next, "widgetCategory").unwrap_or_default(),
                    zombie: number::<String>(next, "zombie").is_some_and(|z| z == "true"),
                });
                i += 2;
                continue;
            }
            "Widgets:" if trimmed.starts_with('[') && trimmed.contains("] id=") => {
                let id = number(trimmed, "id").ok_or_else(|| format!("a widget row simee can't read: {trimmed}"))?;
                let mut widget = Widget { id, provider: None, host_package: String::new(), host_id: 0, user: 0 };
                let mut j = i + 1;
                while let Some(l) = lines.get(j).map(|l| l.trim()) {
                    if l.starts_with('[') || l.is_empty() {
                        break;
                    }
                    if let Some(host) = l.strip_prefix("host=") {
                        widget.host_package = field(host, "pkg").unwrap_or_default().to_owned();
                        widget.host_id = field(host, "hostId").and_then(|v| v.parse().ok()).unwrap_or_default();
                        widget.user = field(host, "user").and_then(|v| v.parse().ok()).unwrap_or_default();
                    } else if let Some(provider) = l.strip_prefix("provider=") {
                        widget.provider = component_in(provider);
                    }
                    j += 1;
                }
                dump.widgets.push(widget);
                i = j;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(dump)
}

/// `list`'s result: the providers and bound ids, only `package`'s when given.
pub fn list_json(dump: &Dump, package: Option<&str>) -> Value {
    let keep = |c: &Component| package.is_none_or(|p| c.package == p);
    let providers: Vec<Value> = dump
        .providers
        .iter()
        .filter(|p| keep(&p.component))
        .map(|p| {
            json!({
                "provider": p.component.flat(),
                "package": p.component.package,
                "user": p.user,
                "min": p.min.to_json(),
                "min_resize": p.min_resize.to_json(),
                "update_period_ms": p.update_period_ms,
                "resize_mode": p.resize_mode,
                "categories": CATEGORIES.iter().filter(|(b, _)| p.category & b != 0).map(|(_, n)| *n).collect::<Vec<_>>(),
                "zombie": p.zombie,
            })
        })
        .collect();
    let widgets: Vec<Value> = dump
        .widgets
        .iter()
        .filter(|w| package.is_none() || w.provider.as_ref().is_some_and(keep))
        .map(|w| {
            json!({
                "id": w.id,
                "provider": w.provider.as_ref().map(Component::flat),
                "user": w.user,
                "host": {"package": w.host_package, "id": w.host_id},
                "simee_bound": w.simee_bound(),
            })
        })
        .collect();
    json!({"count": providers.len(), "providers": providers, "widgets": widgets, "skipped": dump.skipped})
}

/// The guest agent's request for the appwidget service's dump (its `svc` op).
pub fn dump_request() -> Value {
    json!({"op": "svc", "call": "dump", "service": "appwidget", "args": []})
}

/// The guest agent's request to bind a new id under simee's host to `provider` for `user`.
pub fn bind_request(provider: &Component) -> Value {
    json!({"op": "widgets", "action": "bind", "package": SHELL_PACKAGE, "host": SIMEE_HOST_ID, "provider": provider.flat()})
}

/// The guest agent's request to delete `id` as simee's host.
pub fn delete_request(id: i32) -> Value {
    json!({"op": "widgets", "action": "delete", "package": SHELL_PACKAGE, "id": id})
}

/// `bind`'s result from the agent's reply (`{id, bound}`): a provider the service refused is an
/// error that says so (the agent has already deleted the id it allocated).
pub fn bind_result(reply: &Value, provider: &Component) -> Result<Value, String> {
    let id = reply["id"].as_i64().ok_or_else(|| format!("the guest agent's bind reply has no `id`: {reply}"))?;
    if reply["bound"].as_bool() != Some(true) {
        return Err(format!("the appwidget service refused to bind {} (is it a provider `list` names, for this user?)", provider.flat()));
    }
    Ok(json!({"id": id, "provider": provider.flat(), "host": {"package": SHELL_PACKAGE, "id": SIMEE_HOST_ID}, "on_home_screen": false}))
}

/// Whether `remove` may delete `id`: simee's host bound it. A launcher's widget is refused with
/// how to remove it; an id nobody bound is refused too.
pub fn check_remove(dump: &Dump, id: i32) -> Result<(), String> {
    let Some(w) = dump.widgets.iter().find(|w| w.id == id) else {
        return Err(format!("no widget id {id} is bound (`list` names the bound ids)"));
    };
    if w.simee_bound() {
        return Ok(());
    }
    Err(format!(
        "widget {id} belongs to {}'s host (id {}), not simee's: only its host can delete it. On a Launcher3 home screen, \
         remove it by dragging it to the Remove target (`drag_and_drop`)",
        w.host_package, w.host_id
    ))
}

/// One widget on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct OnScreen {
    /// The widget's name, as its host view is labeled (the picker's name: `Digital`).
    pub name: Option<String>,
    pub bounds: Value,
    /// The texts inside, in reading order, each once.
    pub texts: Vec<String>,
    /// The host view's class.
    pub class: String,
}

/// The widgets on screen in an accessibility tree: observe's frame (`windows[].root`) or an
/// `A11yNode` tree (`uiautomator dump`'s), both with `label`, `value`, `bounds`, `native.class` and
/// `children`. Only `name`'s when given (case-insensitive). The picker's previews are left out.
pub fn on_screen(tree: &Value, name: Option<&str>) -> Vec<OnScreen> {
    let mut out = Vec::new();
    match tree.get("windows").and_then(Value::as_array) {
        Some(windows) => windows.iter().for_each(|w| walk(&w["root"], false, &mut out)),
        None => walk(tree, false, &mut out),
    }
    if let Some(name) = name {
        out.retain(|w| w.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    }
    out
}

fn class_of(node: &Value) -> &str {
    node["native"]["class"].as_str().unwrap_or_default()
}

fn walk(node: &Value, in_picker: bool, out: &mut Vec<OnScreen>) {
    let class = class_of(node);
    let in_picker = in_picker || class.ends_with(".WidgetCell");
    if class.ends_with("AppWidgetHostView") && !in_picker {
        let mut texts = Vec::new();
        for child in node["children"].as_array().into_iter().flatten() {
            collect_texts(child, &mut texts);
        }
        out.push(OnScreen {
            name: node["label"].as_str().map(str::to_owned),
            bounds: node["bounds"].clone(),
            texts,
            class: class.to_owned(),
        });
        return;
    }
    for child in node["children"].as_array().into_iter().flatten() {
        walk(child, in_picker, out);
    }
}

fn collect_texts(node: &Value, texts: &mut Vec<String>) {
    for k in ["label", "value"] {
        if let Some(t) = node[k].as_str().map(str::trim).filter(|t| !t.is_empty())
            && !texts.iter().any(|have| have == t)
        {
            texts.push(t.to_owned());
        }
    }
    for child in node["children"].as_array().into_iter().flatten() {
        collect_texts(child, texts);
    }
}

/// `read`'s result.
pub fn read_json(widgets: &[OnScreen]) -> Value {
    let rows: Vec<Value> =
        widgets.iter().map(|w| json!({"name": w.name, "bounds": w.bounds, "texts": w.texts, "class": w.class})).collect();
    json!({"count": rows.len(), "widgets": rows})
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = include_str!("../testdata/dumpsys-appwidget-api35.txt");
    /// A real API 30 emulator's dump (a stock google_apis image under emu, 2026-12-10).
    const DUMP_API30: &str = include_str!("../testdata/dumpsys-appwidget-api30.txt");

    #[test]
    fn a_complex_dimension_reads_as_its_value_and_unit() {
        assert_eq!(complex_dimension(38401), (150.0, "dp"));
        assert_eq!(complex_dimension(25601), (100.0, "dp"));
        assert_eq!(complex_dimension(28161), (110.0, "dp"));
        // `minResize=(1x1)`: zero dp.
        assert_eq!(complex_dimension(1), (0.0, "dp"));
        assert_eq!(complex_dimension(0), (0.0, "px"));
    }

    #[test]
    fn the_dump_lists_providers_and_bound_ids() {
        let dump = parse_dump(DUMP).expect("dump");
        assert_eq!(dump.providers.len(), 4);
        let digital = &dump.providers[3];
        assert_eq!(digital.component.flat(), "com.google.android.deskclock/com.android.alarmclock.DigitalAppWidgetProvider");
        assert_eq!((digital.user, digital.uid), (0, 10151));
        assert_eq!(digital.min, Size { width: 150.0, height: 100.0, unit: "dp" });
        assert_eq!((digital.resize_mode, digital.category, digital.zombie), (3, 3, false));
        assert_eq!(
            dump.providers[0].component.class,
            "org.chromium.chrome.browser.quickactionsearchwidget.QuickActionSearchWidgetProvider$QuickActionSearchWidgetProviderSearch"
        );
        assert_eq!(
            dump.widgets,
            vec![Widget {
                id: 2,
                provider: Some(digital.component.clone()),
                host_package: "com.google.android.apps.nexuslauncher".into(),
                host_id: 1024,
                user: 0,
            }]
        );
        assert!(!dump.widgets[0].simee_bound());
    }

    #[test]
    fn sizes_are_complex_values_on_every_release() {
        // A release before API 31 prints the same raw complex (`TypedValue.data`) the service stores:
        // 150x100 dp is 38401x25601, never pixels.
        let dump = parse_dump(DUMP).expect("dump");
        assert_eq!(dump.providers[3].min, Size { width: 150.0, height: 100.0, unit: "dp" });
        // A fraction needs a radix: 40.5 dp is 16p7 (5184 << 8 | 1 << 4 | 1 = 1327121); 80 dp is 20481.
        let odd = DUMP.replace("min=(38401x25601)", "min=(1327121x20481)");
        let dump = parse_dump(&odd).expect("dump");
        assert_eq!(dump.providers[3].min, Size { width: 40.5, height: 80.0, unit: "dp" });
    }

    #[test]
    fn a_real_api_30_dump_decodes_clocks_declared_sizes() {
        // Clock's analog widget declares 110x110 dp (minResize 50x50), the digital one 203x117 dp
        // (minResize 130x50); the dump prints them as 28161x28161 and 51969x29953.
        let dump = parse_dump(DUMP_API30).expect("dump");
        assert_eq!(dump.skipped, 0);
        let clock = list_json(&dump, Some("com.google.android.deskclock"));
        assert_eq!(clock["count"], 2);
        assert_eq!(clock["providers"][0]["min"], json!({"width": 110.0, "height": 110.0, "unit": "dp"}));
        assert_eq!(clock["providers"][0]["min_resize"], json!({"width": 50.0, "height": 50.0, "unit": "dp"}));
        assert_eq!(clock["providers"][1]["min"], json!({"width": 203.0, "height": 117.0, "unit": "dp"}));
        assert_eq!(clock["providers"][1]["min_resize"], json!({"width": 130.0, "height": 50.0, "unit": "dp"}));
    }

    #[test]
    fn an_unreadable_provider_row_is_skipped_and_counted() {
        let all = parse_dump(DUMP).expect("dump");
        let bad =
            DUMP.replace("com.google.android.deskclock/com.android.alarmclock.DigitalAppWidgetProvider", "com.example/Caf\u{e9}-Provider");
        let dump = parse_dump(&bad).expect("the rest still lists");
        assert_eq!((dump.providers.len(), dump.skipped), (all.providers.len() - 1, 1));
        assert_eq!(list_json(&dump, None)["skipped"], 1);
        assert_eq!(list_json(&all, None)["skipped"], 0);
    }

    #[test]
    fn a_dump_with_no_providers_section_is_an_error() {
        let e = parse_dump("Can't find service: appwidget\n").expect_err("no service");
        assert!(e.contains("Can't find service: appwidget"), "{e}");
        // An empty Providers section is an empty list.
        let empty = parse_dump("Providers:\n \nWidgets:\n \nHosts:\n \nGrants:\n").expect("empty");
        assert_eq!(empty, Dump::default());
    }

    #[test]
    fn list_filters_by_package_and_names_categories() {
        let dump = parse_dump(DUMP).expect("dump");
        let all = list_json(&dump, None);
        assert_eq!(all["count"], 4);
        assert_eq!(all["widgets"][0]["host"], json!({"package": "com.google.android.apps.nexuslauncher", "id": 1024}));
        let clock = list_json(&dump, Some("com.google.android.deskclock"));
        assert_eq!(clock["count"], 2);
        assert_eq!(clock["providers"][1]["categories"], json!(["home_screen", "keyguard"]));
        assert_eq!(clock["providers"][1]["min"], json!({"width": 150.0, "height": 100.0, "unit": "dp"}));
        assert_eq!(clock["widgets"].as_array().map(Vec::len), Some(1));
        let chrome = list_json(&dump, Some("com.android.chrome"));
        assert_eq!(chrome["providers"][0]["categories"], json!(["home_screen", "search_box"]));
        assert_eq!(chrome["widgets"], json!([]));
    }

    #[test]
    fn actions_parse_and_refuse_bad_requests() {
        assert_eq!(Action::parse(&json!({})), Ok(Action::List { package: None }));
        assert_eq!(
            Action::parse(&json!({"action": "bind", "provider": "com.example/.Widget"})),
            Ok(Action::Bind { provider: Component { package: "com.example".into(), class: "com.example.Widget".into() } })
        );
        assert_eq!(Action::parse(&json!({"action": "read", "name": "Digital"})), Ok(Action::Read { name: Some("Digital".into()) }));
        assert_eq!(Action::parse(&json!({"action": "remove", "id": 7})), Ok(Action::Remove { id: 7 }));
        assert!(Action::parse(&json!({"action": "bind"})).expect_err("no provider").contains("provider"));
        assert!(Action::parse(&json!({"action": "bind", "provider": "com.example Widget"})).is_err());
        assert!(Action::parse(&json!({"action": "bind", "provider": "a/b; rm -rf /"})).is_err());
        assert!(Action::parse(&json!({"action": "remove", "id": -1})).is_err());
        assert!(Action::parse(&json!({"action": "place"})).expect_err("unknown").contains("list, bind, read, remove"));
        assert!(Action::parse(&json!({"action": "list", "bundle_id": 3})).is_err());
        assert_eq!(Action::parse(&json!({"bundle_id": "com.a"})), Ok(Action::List { package: Some("com.a".into()) }));
        assert!(Action::List { package: None }.has_stock() && !Action::Remove { id: 1 }.has_stock());
    }

    #[test]
    fn agent_requests_name_simees_host() {
        let c = Component::parse("com.example/.W").expect("component");
        assert_eq!(
            bind_request(&c),
            json!({"op": "widgets", "action": "bind", "package": "com.android.shell", "host": SIMEE_HOST_ID, "provider": "com.example/com.example.W"})
        );
        assert_eq!(delete_request(5), json!({"op": "widgets", "action": "delete", "package": "com.android.shell", "id": 5}));
        assert_eq!(dump_request()["service"], "appwidget");
        let ok = bind_result(&json!({"ok": true, "id": 5, "bound": true}), &c).expect("bound");
        assert_eq!((ok["id"].as_i64(), ok["on_home_screen"].as_bool()), (Some(5), Some(false)));
        assert!(bind_result(&json!({"ok": true, "id": 5, "bound": false}), &c).expect_err("refused").contains("refused"));
    }

    #[test]
    fn remove_takes_only_simees_ids() {
        let mut dump = parse_dump(DUMP).expect("dump");
        let e = check_remove(&dump, 2).expect_err("the launcher's");
        assert!(e.contains("com.google.android.apps.nexuslauncher") && e.contains("Remove target"), "{e}");
        assert!(check_remove(&dump, 99).expect_err("none").contains("no widget id 99"));
        dump.widgets.push(Widget { id: 3, provider: None, host_package: SHELL_PACKAGE.into(), host_id: SIMEE_HOST_ID, user: 0 });
        assert_eq!(check_remove(&dump, 3), Ok(()));
    }

    fn node(class: &str, label: Option<&str>, children: Vec<Value>) -> Value {
        json!({"label": label, "bounds": {"x": 32, "y": 215, "width": 384, "height": 302}, "native": {"class": class}, "children": children})
    }

    #[test]
    fn on_screen_reads_host_views_and_skips_the_pickers_previews() {
        let placed = node(
            "com.android.launcher3.widget.LauncherAppWidgetHostView",
            Some("Digital"),
            vec![node(
                "android.widget.LinearLayout",
                None,
                vec![
                    node("android.widget.TextView", Some("Thursday, December 10"), vec![]),
                    node("android.widget.TextView", Some("8:16"), vec![]),
                    node("android.widget.TextView", Some("8:16"), vec![]),
                ],
            )],
        );
        let preview = node(
            "com.android.launcher3.widget.WidgetCell",
            Some("Analog widget, 3 wide by 2 high"),
            vec![node("com.android.launcher3.widget.LauncherAppWidgetHostView", Some("Analog"), vec![])],
        );
        let frame = json!({"windows": [{"id": 2, "root": node("android.widget.FrameLayout", None, vec![placed.clone(), preview])}]});
        let got = on_screen(&frame, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name.as_deref(), Some("Digital"));
        assert_eq!(got[0].texts, vec!["Thursday, December 10", "8:16"]);
        assert_eq!(got[0].bounds["width"], 384);
        assert_eq!(on_screen(&frame, Some("digital")).len(), 1);
        assert!(on_screen(&frame, Some("Analog")).is_empty());
        // A tree with no windows (uiautomator's) is walked from its root.
        assert_eq!(on_screen(&node("x", None, vec![placed]), None).len(), 1);
        assert_eq!(read_json(&got)["widgets"][0]["texts"], json!(["Thursday, December 10", "8:16"]));
    }
}
