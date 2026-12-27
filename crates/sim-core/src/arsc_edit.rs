//! `resources.arsc`, an APK's compiled resource table, read by resource name and changed in place
//! (#4050): a color's value, a style item's value, and the file a drawable names. An entry's value is 8
//! bytes wherever it is, so a color or a reference is replaced without moving anything.
//!
//! What it reads is what `aapt2 link` writes for an app without flags: one package, dense type chunks.
//! A sparse or compact table, or one that names no such resource, is an error that says so. The table
//! comes from an APK, so every offset and length in it is checked.

use crate::axml::{RES_STRING_POOL, TYPE_STRING, string, u16_at, u32_at};

const RES_TABLE: u16 = 0x0002;
const PACKAGE: u16 = 0x0200;
const TYPE: u16 = 0x0201;
/// An entry whose value is a map (a style, an array).
const COMPLEX: u16 = 1;
/// An entry packed into 8 bytes (`aapt2 --enable-compact-entries`).
const COMPACT: u16 = 8;
/// The longest type or entry name compared, and the longest file path read.
const MAX_NAME: usize = 1024;

/// `Res_value`'s type for `#AARRGGBB`.
pub const COLOR_ARGB8: u8 = 0x1c;

/// One entry in one configuration: where its `ResTable_entry` starts in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    at: usize,
    /// Where the chunk it is in ends.
    end: usize,
    id: u32,
}

/// A resource table's bytes.
#[derive(Clone, Debug)]
pub struct Table {
    bytes: Vec<u8>,
}

/// The chunks of `b[at..end]`: each one's type, start, header length and end.
fn chunks(b: &[u8], mut at: usize, end: usize) -> impl Iterator<Item = Option<(u16, usize, usize, usize)>> {
    std::iter::from_fn(move || {
        if at >= end {
            return None;
        }
        let read = (|| {
            let (kind, header) = (u16_at(b, at)?, usize::from(u16_at(b, at + 2)?));
            let size = usize::try_from(u32_at(b, at + 4)?).ok()?;
            let stop = at.checked_add(size).filter(|s| *s <= end && size >= 8 && header >= 8 && header <= size)?;
            Some((kind, at, header, stop))
        })();
        at = read.map_or(end, |(.., stop)| stop);
        Some(read)
    })
}

/// The index in the string pool chunk `pool` of `text`.
fn index_of(pool: &[u8], text: &str) -> Option<u32> {
    // A pool's count is its own word; no more indexes are tried than fit in it.
    let count = u32_at(pool, 8)?.min(u32::try_from(pool.len() / 4).ok()?);
    (0..count).find(|i| string(pool, *i, MAX_NAME).as_deref() == Some(text))
}

impl Table {
    pub fn new(bytes: Vec<u8>) -> Result<Table, String> {
        if u16_at(&bytes, 0) != Some(RES_TABLE) || u32_at(&bytes, 4).and_then(|n| usize::try_from(n).ok()) != Some(bytes.len()) {
            return Err("resources.arsc isn't a resource table".into());
        }
        Ok(Table { bytes })
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// `kind/name`'s entry in each configuration that has one; never empty.
    fn entries(&self, kind: &str, name: &str) -> Result<Vec<Entry>, String> {
        let b = &self.bytes;
        let damaged = || format!("resources.arsc is damaged (reading {kind}/{name})");
        let mut found = Vec::new();
        let header = usize::from(u16_at(b, 2).ok_or_else(damaged)?);
        for c in chunks(b, header, b.len()) {
            let (PACKAGE, at, header, end) = c.ok_or_else(damaged)? else { continue };
            let word = |o: usize| u32_at(b, at + o);
            let pool = |o: usize| {
                let start = at.checked_add(usize::try_from(word(o)?).ok()?)?;
                let size = usize::try_from(u32_at(b, start + 4)?).ok()?;
                (u16_at(b, start)? == RES_STRING_POOL).then_some(b.get(start..start.checked_add(size)?)?)
            };
            let package = word(8).ok_or_else(damaged)?;
            // The type strings' and key strings' offsets, after the id and the 256 byte name.
            let (types, keys) = pool(268).zip(pool(276)).ok_or_else(damaged)?;
            let Some((type_id, key)) = index_of(types, kind).map(|t| t + 1).zip(index_of(keys, name)) else { continue };
            for c in chunks(b, at + header, end) {
                let (TYPE, at, header, end) = c.ok_or_else(damaged)? else { continue };
                if u32::from(*b.get(at + 8).ok_or_else(damaged)?) != type_id {
                    continue;
                }
                if b.get(at + 9) != Some(&0) {
                    return Err(format!("resources.arsc has a sparse table for {kind}; only what aapt2 writes by default is read"));
                }
                let count = usize::try_from(u32_at(b, at + 12).ok_or_else(damaged)?).map_err(|_| damaged())?;
                let first = at.checked_add(usize::try_from(u32_at(b, at + 16).ok_or_else(damaged)?).map_err(|_| damaged())?);
                let first = first.filter(|f| *f <= end).ok_or_else(damaged)?;
                if count > (end - at) / 4 {
                    return Err(damaged());
                }
                for i in 0..count {
                    let offset = u32_at(b, at + header + 4 * i).ok_or_else(damaged)?;
                    if offset == u32::MAX {
                        continue;
                    }
                    let entry = usize::try_from(offset).ok().and_then(|o| first.checked_add(o)).ok_or_else(damaged)?;
                    let flags = u16_at(b, entry + 2).filter(|_| entry + 8 <= end).ok_or_else(damaged)?;
                    if flags & COMPACT != 0 {
                        return Err("resources.arsc has compact entries; only what aapt2 writes by default is read".into());
                    }
                    if u32_at(b, entry + 4) == Some(key) {
                        found.push(Entry { at: entry, end, id: package << 24 | type_id << 16 | i as u32 });
                    }
                }
            }
        }
        if found.is_empty() { Err(format!("resources.arsc has no {kind}/{name}")) } else { Ok(found) }
    }

    /// The resource id of `kind/name`.
    pub fn id(&self, kind: &str, name: &str) -> Result<u32, String> {
        Ok(self.entries(kind, name)?[0].id)
    }

    /// Where `kind/name`'s `Res_value` is, in each configuration.
    fn values(&self, kind: &str, name: &str) -> Result<Vec<usize>, String> {
        let one = |e: Entry| {
            let (size, flags) = (usize::from(u16_at(&self.bytes, e.at)?), u16_at(&self.bytes, e.at + 2)?);
            (flags & COMPLEX == 0 && e.at + size + 8 <= e.end).then_some(e.at + size)
        };
        self.entries(kind, name)?
            .into_iter()
            .map(|e| one(e).ok_or_else(|| format!("resources.arsc: {kind}/{name} isn't one value")))
            .collect()
    }

    fn set(&mut self, value: usize, kind: u8, data: u32) {
        // `Res_value`: size (2), zero (1), type (1), data (4). Its place was checked when it was found.
        self.bytes[value + 3] = kind;
        self.bytes[value + 4..value + 8].copy_from_slice(&data.to_le_bytes());
    }

    /// Makes `color/name` `argb` in every configuration.
    pub fn set_color(&mut self, name: &str, argb: u32) -> Result<(), String> {
        for at in self.values("color", name)? {
            self.set(at, COLOR_ARGB8, argb);
        }
        Ok(())
    }

    /// Makes the item of `style/name` for the attribute `attr` the color `argb` in every configuration.
    pub fn set_style_color(&mut self, name: &str, attr: &str, argb: u32) -> Result<(), String> {
        let id = self.id("attr", attr)?;
        let missing = || format!("resources.arsc: style/{name} doesn't set {attr}");
        let mut items = Vec::new();
        for e in self.entries("style", name)? {
            let item = (|| {
                // A map entry's header is 16 bytes: the entry's 8, its parent and its count of items.
                let (size, flags) = (usize::from(u16_at(&self.bytes, e.at)?), u16_at(&self.bytes, e.at + 2)?);
                let count = usize::try_from(u32_at(&self.bytes, e.at + 12)?).ok()?;
                if flags & COMPLEX == 0 || size < 16 || count > (e.end - e.at) / 12 {
                    return None;
                }
                (0..count).map(|i| e.at + size + 12 * i).find(|at| at + 12 <= e.end && u32_at(&self.bytes, *at) == Some(id))
            })();
            items.push(item.ok_or_else(missing)? + 4);
        }
        items.into_iter().for_each(|at| self.set(at, COLOR_ARGB8, argb));
        Ok(())
    }

    /// The files `kind/name` names, one a configuration.
    pub fn files(&self, kind: &str, name: &str) -> Result<Vec<String>, String> {
        let b = &self.bytes;
        let header = usize::from(u16_at(b, 2).unwrap_or(0));
        let pool = chunks(b, header, b.len()).flatten().find(|c| c.0 == RES_STRING_POOL).map(|(_, at, _, end)| &b[at..end]);
        let pool = pool.ok_or("resources.arsc has no string pool")?;
        let mut out: Vec<String> = Vec::new();
        for at in self.values(kind, name)? {
            let path = (b[at + 3] == TYPE_STRING).then(|| u32_at(b, at + 4).and_then(|i| string(pool, i, MAX_NAME))).flatten();
            let path = path.filter(|p| p.starts_with("res/")).ok_or_else(|| format!("resources.arsc: {kind}/{name} isn't a file"))?;
            if !out.contains(&path) {
                out.push(path);
            }
        }
        Ok(out)
    }

    /// The colors of `color/name`, for tests and checks.
    pub fn colors(&self, name: &str) -> Result<Vec<u32>, String> {
        Ok(self.values("color", name)?.into_iter().filter_map(|at| u32_at(&self.bytes, at + 4)).collect())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::apk_stamp::testing::template_file;

    fn table() -> Table {
        Table::new(template_file("resources.arsc")).unwrap()
    }

    #[test]
    fn a_resource_is_found_by_its_name() {
        let t = table();
        // The ids `aapt2 dump resources` prints for the fixture.
        assert_eq!(t.id("color", "prototype_icon_background").unwrap(), 0x7f02_0000);
        assert_eq!(t.id("style", "Theme.PrototypeApp.Splash").unwrap(), 0x7f06_0001);
        assert_eq!(t.files("drawable", "prototype_icon_monochrome").unwrap(), ["res/drawable-nodpi-v4/prototype_icon_monochrome.png"]);
        assert!(t.id("color", "nothing").unwrap_err().contains("no color/nothing"));
        assert!(t.files("color", "prototype_icon_background").unwrap_err().contains("isn't a file"));
        assert!(t.files("style", "Theme.PrototypeApp").unwrap_err().contains("isn't one value"));
    }

    #[test]
    fn a_color_changes_in_place_and_nothing_else_does() {
        let (before, mut t) = (table().into_bytes(), table());
        assert_eq!(t.colors("prototype_icon_background").unwrap(), [0xfff5_f5f5]);
        t.set_color("prototype_icon_background", 0xff11_2233).unwrap();
        t.set_style_color("Theme.PrototypeApp.Splash", "windowSplashScreenBackground", 0xff44_5566).unwrap();
        assert_eq!(t.colors("prototype_icon_background").unwrap(), [0xff11_2233]);
        let after = t.clone().into_bytes();
        let changed: Vec<usize> = (0..before.len()).filter(|i| before[*i] != after[*i]).collect();
        // The color's type (it was one with no alpha) and its three bytes, then the style item's type and its four
        // (it was a reference).
        assert_eq!((before.len(), changed.len()), (after.len(), 9), "{changed:?}");
        assert!(t.set_style_color("Theme.PrototypeApp", "windowSplashScreenBackground", 0).unwrap_err().contains("doesn't set"));
    }

    #[test]
    fn a_damaged_table_is_an_error_and_never_a_panic() {
        let good = table().into_bytes();
        assert!(Table::new(good[..good.len() - 1].to_vec()).is_err());
        assert!(Table::new(Vec::new()).is_err());
        for at in 0..good.len() {
            for byte in [0x00, 0x08, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = byte;
                let Ok(mut t) = Table::new(bad) else { continue };
                let _ = t.files("drawable", "prototype_icon_foreground");
                let _ = t.set_color("prototype_icon_background", 1);
                let _ = t.set_style_color("Theme.PrototypeApp.Splash", "windowSplashScreenBackground", 1);
            }
        }
    }
}
