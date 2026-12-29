//! The phone's own fonts, by the paths they have there. A library that draws its text itself reads `/system/etc/fonts.xml`
//! and then the files it names, or asks `libandroid.so` for the list; those of the image are elsewhere on this host.

use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;

use crate::jni::{Env, Object};

static FOLDER: OnceLock<CString> = OnceLock::new();

/// `Natives.systemFonts`: the folder with the fonts and their list.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_systemFonts(e: Env, _class: Object, folder: Object) {
    if let Some(folder) = e.text(folder) {
        // A second folder would be a mistake of simee's: the first one stays.
        let _ = FOLDER.set(folder);
    }
}

/// Where the file at a phone's `path` is, when it is a font or their list.
pub(super) unsafe fn file(path: *const c_char) -> Option<CString> {
    let folder = FOLDER.get()?;
    if path.is_null() {
        return None;
    }
    // SAFETY: a string, as every function that takes a path is given.
    let rest = unsafe { CStr::from_ptr(path) }.to_bytes().strip_prefix(b"/system/")?;
    let name = if rest == b"etc/fonts.xml" { &b"fonts.xml"[..] } else { rest.strip_prefix(b"fonts/")? };
    // One of that folder, and no way out of it.
    if name.is_empty() || name.contains(&b'/') {
        return None;
    }
    CString::new([folder.to_bytes(), b"/", name].concat()).ok()
}

/// `AFont`: one of the phone's fonts, as `fonts.xml` describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Font {
    /// Where a phone has it, which `file` finds.
    path: CString,
    weight: u16,
    italic: bool,
    collection: usize,
    locale: Option<CString>,
    axes: Vec<(u32, f32)>,
}

/// An element's attribute.
fn attribute<'a>(element: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = element;
    while let Some((before, after)) = rest.split_once('=') {
        let quote = after.trim_start().chars().next().filter(|q| matches!(q, '"' | '\''))?;
        let (value, next) = after.trim_start().get(1..)?.split_once(quote)?;
        if before.split_whitespace().next_back() == Some(name) {
            return Some(value);
        }
        rest = next;
    }
    None
}

/// The fonts of the phone's list, in its order, as Android's own reader gives them: those whose file is there.
pub fn listed(xml: &str, there: impl Fn(&str) -> bool) -> Vec<Font> {
    let mut plain = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some((before, comment)) = rest.split_once("<!--") {
        plain.push_str(before);
        rest = comment.split_once("-->").map_or("", |c| c.1);
    }
    plain.push_str(rest);
    let mut fonts = Vec::new();
    let mut locale = None;
    let mut open: Option<Font> = None;
    for part in plain.split('<').skip(1) {
        let Some((element, text)) = part.split_once('>') else { break };
        let name = element.split([' ', '\t', '\n', '\r', '/']).next().unwrap_or("");
        match name {
            "family" => locale = attribute(element, "lang").and_then(|l| CString::new(l).ok()),
            "font" => {
                let number = |name| attribute(element, name).and_then(|n| n.parse::<u16>().ok());
                open = there(text.trim()).then(|| Font {
                    path: CString::new(format!("/system/fonts/{}", text.trim())).unwrap_or_default(),
                    weight: number("weight").unwrap_or(400),
                    italic: attribute(element, "style") == Some("italic"),
                    collection: number("index").unwrap_or(0).into(),
                    locale: locale.clone(),
                    axes: Vec::new(),
                });
            }
            "axis" => {
                let tag = attribute(element, "tag").and_then(|t| <[u8; 4]>::try_from(t.as_bytes()).ok());
                let value = attribute(element, "stylevalue").and_then(|v| v.parse().ok());
                if let (Some(font), Some(tag), Some(value)) = (&mut open, tag, value) {
                    font.axes.push((u32::from_be_bytes(tag), value));
                }
            }
            // `</font>`: its name is empty.
            "" if element.trim_end() == "/font" => fonts.extend(open.take()),
            _ => {}
        }
    }
    fonts
}

pub extern "C" fn iterator_open() -> *mut std::vec::IntoIter<Font> {
    let Some(folder) = FOLDER.get().and_then(|f| f.to_str().ok()).map(std::path::Path::new) else { return std::ptr::null_mut() };
    let xml = std::fs::read_to_string(folder.join("fonts.xml")).unwrap_or_default();
    let fonts = listed(&xml, |name| !name.is_empty() && !name.contains('/') && folder.join(name).is_file());
    Box::into_raw(Box::new(fonts.into_iter()))
}
pub unsafe extern "C" fn iterator_next(i: *mut std::vec::IntoIter<Font>) -> *mut Font {
    // SAFETY: one of `iterator_open`'s that is still open, or null, says the caller.
    let next = unsafe { i.as_mut() }.and_then(Iterator::next);
    next.map_or(std::ptr::null_mut(), |f| Box::into_raw(Box::new(f)))
}
pub unsafe extern "C" fn iterator_close(i: *mut std::vec::IntoIter<Font>) {
    if !i.is_null() {
        // SAFETY: as above, and the caller is done with it.
        drop(unsafe { Box::from_raw(i) });
    }
}
pub unsafe extern "C" fn close(f: *mut Font) {
    if !f.is_null() {
        // SAFETY: one of `iterator_next`'s, which the caller is done with.
        drop(unsafe { Box::from_raw(f) });
    }
}
pub extern "C" fn path(f: &Font) -> *const c_char {
    f.path.as_ptr()
}
pub extern "C" fn weight(f: &Font) -> u16 {
    f.weight
}
pub extern "C" fn is_italic(f: &Font) -> bool {
    f.italic
}
pub extern "C" fn locale(f: &Font) -> *const c_char {
    f.locale.as_ref().map_or(std::ptr::null(), |l| l.as_ptr())
}
pub extern "C" fn collection(f: &Font) -> usize {
    f.collection
}
pub extern "C" fn axis_count(f: &Font) -> usize {
    f.axes.len()
}
pub extern "C" fn axis_tag(f: &Font, n: u32) -> u32 {
    f.axes.get(n as usize).map_or(0, |a| a.0)
}
pub extern "C" fn axis_value(f: &Font, n: u32) -> f32 {
    f.axes.get(n as usize).map_or(0.0, |a| a.1)
}
