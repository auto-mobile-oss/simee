//! The tile and complication providers a watch has, from `cmd package query-services`
//! (#3581), so a `wear` surface id that isn't one is refused before the broadcast: the watch
//! would take it and do nothing. Pure; `sim-api` runs the commands over adb.
//!
//! Tiles ask for `--components`, one `pkg/cls` per line. Complications print each service's
//! fields, and only the ones at the service's own indent count: its `ApplicationInfo` repeats
//! `name=` and `packageName=` one level deeper. The complication action is the support-library
//! one: the AndroidX action found no services on the API 37 image.

use super::Surface;

/// The intent action every Wear tile provider service declares.
pub const TILE_ACTION: &str = "androidx.wear.tiles.action.BIND_TILE_PROVIDER";
/// The intent action Wear complication data sources declare.
pub const COMPLICATION_ACTION: &str = "android.support.wearable.complications.ACTION_COMPLICATION_UPDATE_REQUEST";

/// Lists the tile providers.
pub const TILE_QUERY: &str = "cmd package query-services --components -a androidx.wear.tiles.action.BIND_TILE_PROVIDER";
/// Lists the complication providers.
pub const COMPLICATION_QUERY: &str =
    "cmd package query-services -a android.support.wearable.complications.ACTION_COMPLICATION_UPDATE_REQUEST";

/// A provider service as `pkg/cls`, with a short `.Class` expanded against its package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub component: String,
    pub package: String,
    pub class: String,
}

impl Provider {
    fn new(package: &str, class: &str) -> Self {
        let class = if class.starts_with('.') { format!("{package}{class}") } else { class.to_owned() };
        Self { component: format!("{package}/{class}"), package: package.to_owned(), class }
    }
}

/// `pkg/cls` with the class expanded, or `s` trimmed when it isn't one.
pub fn normalize(s: &str) -> String {
    match parse_tiles(s).as_slice() {
        [one] => one.component.clone(),
        _ => s.trim().to_owned(),
    }
}

/// Parses `query-services --components`: one `pkg/cls` per line. A header or any other line is
/// skipped, no components is an empty list, and a repeated component counts once.
pub fn parse_tiles(out: &str) -> Vec<Provider> {
    let mut found: Vec<Provider> = Vec::new();
    for line in out.lines() {
        let Some((package, class)) = line.trim().split_once('/') else { continue };
        let package_ok = !package.is_empty() && package.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        let class_ok = !class.is_empty() && class.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.') || is_mark(c));
        if package_ok && class_ok {
            let p = Provider::new(package, class);
            if !found.iter().any(|f| f.component == p.component) {
                found.push(p);
            }
        }
    }
    found
}

/// Combining marks are part of a Java identifier; the ranges are the common ones.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

/// Parses `query-services -a <action>`: each service's `name=` then `packageName=` at the
/// indent of the first `name=`.
pub fn parse_complications(out: &str) -> Vec<Provider> {
    let fields: Vec<(usize, &str, &str)> = out
        .lines()
        .filter_map(|line| {
            let text = line.trim_start();
            let (key, value) = text.split_once('=')?;
            let value = value.trim_end();
            let ok = matches!(key, "name" | "packageName") && !value.is_empty() && !value.contains(char::is_whitespace);
            ok.then_some((line.len() - text.len(), key, value))
        })
        .collect();
    let Some(indent) = fields.iter().find(|f| f.1 == "name").map(|f| f.0) else { return Vec::new() };
    let mut found: Vec<Provider> = Vec::new();
    let mut class = None;
    for (_, key, value) in fields.into_iter().filter(|f| f.0 == indent) {
        match (key, class) {
            ("name", _) => class = Some(value),
            (_, Some(c)) => {
                let p = Provider::new(value, c);
                if !found.iter().any(|f| f.component == p.component) {
                    found.push(p);
                }
                class = None;
            }
            _ => {}
        }
    }
    found
}

fn require(what: &str, id: &str, providers: &[Provider]) -> Result<(), String> {
    let wanted = normalize(id);
    if providers.iter().any(|p| p.component == wanted) {
        return Ok(());
    }
    if providers.is_empty() {
        return Err(format!("`{id}` isn't a {what} provider: this watch has none installed"));
    }
    let list: Vec<&str> = providers.iter().map(|p| p.component.as_str()).collect();
    Err(format!("`{id}` isn't a {what} provider on this watch. Use one of: {}", list.join(", ")))
}

impl Surface {
    /// Refuses a tile or complication id that isn't one of the watch's providers, before any
    /// broadcast. A watch face has no provider list here and always passes.
    pub fn check_provider(&self, tiles: &[Provider], complications: &[Provider]) -> Result<(), String> {
        match self {
            Self::Tile { component } => require("tile", component, tiles),
            Self::Complication { component, .. } => require("complication", component, complications),
            Self::WatchFace { .. } | Self::RemoveTile { .. } | Self::RemoveWatchFace | Self::RemoveComplication { .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
