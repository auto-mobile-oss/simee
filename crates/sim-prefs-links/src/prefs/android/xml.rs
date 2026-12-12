//! SharedPreferences files (`shared_prefs/<name>.xml`) as Android's `XmlUtils` reads and writes
//! them: a `<map>` of `<string name="k">text</string>`, `<int|long|float|boolean name="k"
//! value="v" />` and `<set name="k"><string>a</string></set>`.
//!
//! What else a map can hold (`<null>`, `<double>`, the arrays and nested maps `XmlUtils` knows, an
//! element no version writes) reads as `unsupported`: `null` with no text, `double` with its
//! `value`, anything else with its XML as stored. A write keeps each of them as it was, so editing
//! one key never drops another the app reads.
//!
//! The writer is `FastXmlSerializer`'s: the same declaration, four-space indent, `<map />` for an
//! empty store, `&quot; &amp; &lt; &gt;` and every control character as a numeric reference, and
//! floats as Java's `Float.parseFloat` reads them. Android 12's binary XML (`ABX`) is used for
//! system files, never an app's preferences; one is refused by name.

use std::collections::BTreeSet;

use crate::prefs::{Entries, PrefValue};

/// The declaration `XmlUtils.writeMapXml` starts a file with.
const DECLARATION: &str = "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>\n";

/// One element as parsed: its name, attributes, text and children, and where it was in the
/// input (for an unsupported value's `raw`).
#[derive(Debug)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<Node>,
    span: (usize, usize),
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Every key of a SharedPreferences file. An empty file is an empty store (the app made it and
/// was stopped before writing it).
pub fn parse(bytes: &[u8]) -> Result<Entries, String> {
    if bytes.starts_with(b"ABX") {
        return Err("binary XML (ABX), which Android uses for system files: not a SharedPreferences file".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = Parser { s: text, at: 0 };
    p.misc()?;
    if p.at == p.s.len() {
        return Ok(Entries::new());
    }
    let map = p.element()?;
    p.misc()?;
    if p.at != p.s.len() {
        return Err(p.error("text after the closing </map>"));
    }
    if map.name != "map" {
        return Err(format!("the root element is <{}>, not <map>", map.name));
    }
    let mut entries = Entries::new();
    for child in &map.children {
        let key = child.attr("name").ok_or_else(|| format!("a <{}> in the map has no `name`", child.name))?;
        entries.insert(key.to_owned(), value(child, &text[child.span.0..child.span.1])?);
    }
    Ok(entries)
}

/// One map element as a typed value; `raw` is its XML as stored.
fn value(node: &Node, raw: &str) -> Result<PrefValue, String> {
    let key = node.attr("name").unwrap_or_default();
    let attr = |what: &str| node.attr("value").ok_or_else(|| format!("`{key}`: <{what}> has no `value`"));
    let bad = |what: &str, v: &str| format!("`{key}`: `{v}` isn't a {what}");
    Ok(match node.name.as_str() {
        "string" => PrefValue::String(node.text.clone()),
        "int" => {
            let v = attr("int")?;
            PrefValue::Int(v.trim().parse().map_err(|_| bad("32-bit integer", v))?)
        }
        "long" => {
            let v = attr("long")?;
            PrefValue::Long(v.trim().parse().map_err(|_| bad("64-bit integer", v))?)
        }
        "float" => {
            let v = attr("float")?;
            PrefValue::Float(v.trim().parse().map_err(|_| bad("float", v))?)
        }
        // Java's Boolean.parseBoolean: "true" in any case, anything else false.
        "boolean" => PrefValue::Bool(attr("boolean")?.trim().eq_ignore_ascii_case("true")),
        "set" => {
            let mut set = BTreeSet::new();
            for item in &node.children {
                match item.name.as_str() {
                    "string" => set.insert(item.text.clone()),
                    // A set's null element (`<null />`) has no string to hold: kept whole, as stored.
                    _ => return Ok(PrefValue::Unsupported { native: "set".into(), raw: raw.to_owned() }),
                };
            }
            PrefValue::StringSet(set)
        }
        "null" => PrefValue::Unsupported { native: "null".into(), raw: String::new() },
        "double" => PrefValue::Unsupported { native: "double".into(), raw: attr("double")?.to_owned() },
        other => PrefValue::Unsupported { native: other.to_owned(), raw: raw.to_owned() },
    })
}

/// The file `XmlUtils.writeMapXml` writes for `entries`. Refuses a type a SharedPreferences file
/// can't hold (the API checks writes first; this is for what a read brought back).
pub fn write(entries: &Entries) -> Result<Vec<u8>, String> {
    let mut out = String::from(DECLARATION);
    if entries.is_empty() {
        out.push_str("<map />\n");
        return Ok(out.into_bytes());
    }
    out.push_str("<map>\n");
    for (key, value) in entries {
        let name = escape(key);
        let line = match value {
            PrefValue::String(s) => format!("<string name=\"{name}\">{}</string>", escape(s)),
            PrefValue::Int(n) => format!("<int name=\"{name}\" value=\"{n}\" />"),
            PrefValue::Long(n) => format!("<long name=\"{name}\" value=\"{n}\" />"),
            PrefValue::Float(f) => format!("<float name=\"{name}\" value=\"{}\" />", java_float(*f)),
            PrefValue::Bool(b) => format!("<boolean name=\"{name}\" value=\"{b}\" />"),
            PrefValue::StringSet(set) if set.is_empty() => format!("<set name=\"{name}\" />"),
            PrefValue::StringSet(set) => {
                let items: String = set.iter().map(|s| format!("        <string>{}</string>\n", escape(s))).collect();
                format!("<set name=\"{name}\">\n{items}    </set>")
            }
            PrefValue::Unsupported { native, .. } if native == "null" => format!("<null name=\"{name}\" />"),
            PrefValue::Unsupported { native, raw } if native == "double" => {
                format!("<double name=\"{name}\" value=\"{}\" />", escape(raw))
            }
            // Kept as it was read: its whole element, `name` included.
            PrefValue::Unsupported { raw, .. } if raw.trim_start().starts_with('<') => raw.trim().to_owned(),
            other => return Err(format!("`{key}`: a SharedPreferences file can't hold a `{}`", other.ty().as_str())),
        };
        out.push_str("    ");
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("</map>\n");
    Ok(out.into_bytes())
}

/// A float as Java's `Float.parseFloat` reads it back exactly: Rust's shortest round-trip digits,
/// with Java's names for the specials.
fn java_float(f: f32) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else {
        format!("{f:?}")
    }
}

/// `FastXmlSerializer`'s escapes, for text and attribute values alike.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if (c as u32) < 0x20 => out.push_str(&format!("&#{};", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A small XML reader for the files above: elements, attributes, text, the five named entities
/// and numeric references, CDATA, comments, processing instructions and a DOCTYPE skipped.
struct Parser<'a> {
    s: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }

    fn error(&self, what: &str) -> String {
        let line = self.s[..self.at].matches('\n').count() + 1;
        format!("{what} at line {line}")
    }

    /// Skips past `end`, or fails naming `what`.
    fn skip_past(&mut self, end: &str, what: &str) -> Result<(), String> {
        match self.rest().find(end) {
            Some(i) => {
                self.at += i + end.len();
                Ok(())
            }
            None => Err(self.error(&format!("an unclosed {what}"))),
        }
    }

    /// Whitespace, comments, processing instructions and a DOCTYPE.
    fn misc(&mut self) -> Result<(), String> {
        loop {
            let trimmed = self.rest().trim_start();
            self.at = self.s.len() - trimmed.len();
            if trimmed.starts_with("<?") {
                self.skip_past("?>", "<?")?;
            } else if trimmed.starts_with("<!--") {
                self.skip_past("-->", "comment")?;
            } else if trimmed.starts_with("<!DOCTYPE") {
                self.skip_past(">", "DOCTYPE")?;
            } else {
                return Ok(());
            }
        }
    }

    fn name(&mut self) -> Result<String, String> {
        let len = self.rest().find(|c: char| c.is_whitespace() || matches!(c, '/' | '>' | '=')).unwrap_or(self.rest().len());
        if len == 0 {
            return Err(self.error("a missing name"));
        }
        let name = self.rest()[..len].to_owned();
        self.at += len;
        Ok(name)
    }

    fn element(&mut self) -> Result<Node, String> {
        let start = self.at;
        if !self.rest().starts_with('<') {
            return Err(self.error("expected an element"));
        }
        self.at += 1;
        let name = self.name()?;
        let mut attrs = Vec::new();
        loop {
            let trimmed = self.rest().trim_start();
            self.at = self.s.len() - trimmed.len();
            if let Some(after) = trimmed.strip_prefix("/>") {
                self.at = self.s.len() - after.len();
                return Ok(Node { name, attrs, text: String::new(), children: Vec::new(), span: (start, self.at) });
            }
            if trimmed.starts_with('>') {
                self.at += 1;
                break;
            }
            let key = self.name()?;
            let trimmed = self.rest().trim_start();
            let Some(after) = trimmed.strip_prefix('=') else { return Err(self.error(&format!("`{key}` has no value"))) };
            let after = after.trim_start();
            let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                return Err(self.error(&format!("`{key}`'s value isn't quoted")));
            };
            let body = &after[1..];
            let Some(end) = body.find(quote) else { return Err(self.error(&format!("`{key}`'s value isn't closed"))) };
            let value = unescape(&body[..end]).map_err(|e| self.error(&e))?;
            self.at = self.s.len() - body.len() + end + 1;
            attrs.push((key, value));
        }
        let mut text = String::new();
        let mut children = Vec::new();
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return Err(self.error(&format!("<{name}> isn't closed")));
            }
            if let Some(after) = rest.strip_prefix("</") {
                let close = after.find('>').ok_or_else(|| self.error("an unclosed end tag"))?;
                let closing = after[..close].trim();
                if closing != name {
                    return Err(self.error(&format!("</{closing}> closes <{name}>")));
                }
                self.at += 2 + close + 1;
                return Ok(Node { name, attrs, text, children, span: (start, self.at) });
            }
            if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after.find("]]>").ok_or_else(|| self.error("an unclosed CDATA section"))?;
                text.push_str(&after[..end]);
                self.at += 9 + end + 3;
            } else if rest.starts_with("<!--") {
                self.skip_past("-->", "comment")?;
            } else if rest.starts_with("<?") {
                self.skip_past("?>", "<?")?;
            } else if rest.starts_with('<') {
                children.push(self.element()?);
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                text.push_str(&unescape(&rest[..end]).map_err(|e| self.error(&e))?);
                self.at += end;
            }
        }
    }
}

/// Text with its entity and character references replaced.
fn unescape(s: &str) -> Result<String, String> {
    if !s.contains('&') {
        return Ok(s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(';').ok_or_else(|| format!("an unterminated reference `&{}`", after.chars().take(8).collect::<String>()))?;
        let name = &after[..end];
        let c = match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    name.strip_prefix('#').and_then(|d| d.parse().ok())
                };
                code.and_then(char::from_u32).ok_or_else(|| format!("an unknown reference `&{name};`"))?
            }
        };
        out.push(c);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an app's `apply()` leaves, as API 34's `XmlUtils` wrote it.
    const APP: &str = "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>
<map>
    <string name=\"api_base\">https://api.example.com/?a=1&amp;b=&quot;2&quot;</string>
    <int name=\"launches\" value=\"-3\" />
    <long name=\"since\" value=\"9007199254740993\" />
    <float name=\"ratio\" value=\"0.1\" />
    <float name=\"big\" value=\"1.0E10\" />
    <float name=\"nan\" value=\"NaN\" />
    <float name=\"inf\" value=\"-Infinity\" />
    <boolean name=\"onboarded\" value=\"true\" />
    <set name=\"tags\">
        <string>b</string>
        <string>a</string>
    </set>
    <set name=\"empty\" />
    <string name=\"lines\">one&#10;two&#9;&lt;3&gt;</string>
    <string name=\"blank\"></string>
    <string name=\"self-closed\" />
</map>
";

    fn s(v: &str) -> PrefValue {
        PrefValue::String(v.into())
    }

    #[test]
    fn every_type_an_app_writes_reads_back_typed() {
        let e = parse(APP.as_bytes()).expect("parse");
        assert_eq!(e["api_base"], s("https://api.example.com/?a=1&b=\"2\""));
        assert_eq!(e["launches"], PrefValue::Int(-3));
        assert_eq!(e["since"], PrefValue::Long(9_007_199_254_740_993));
        assert_eq!(e["ratio"], PrefValue::Float(0.1));
        assert_eq!(e["big"], PrefValue::Float(1.0e10));
        assert!(matches!(e["nan"], PrefValue::Float(f) if f.is_nan()));
        assert_eq!(e["inf"], PrefValue::Float(f32::NEG_INFINITY));
        assert_eq!(e["onboarded"], PrefValue::Bool(true));
        assert_eq!(e["tags"], PrefValue::StringSet(["a".to_owned(), "b".to_owned()].into()));
        assert_eq!(e["empty"], PrefValue::StringSet(BTreeSet::new()));
        assert_eq!(e["lines"], s("one\ntwo\t<3>"));
        assert_eq!(e["blank"], s(""));
        assert_eq!(e["self-closed"], s(""));
        assert_eq!(e.len(), 13);
    }

    #[test]
    fn a_write_reads_back_the_same_and_looks_like_androids() {
        let e = parse(APP.as_bytes()).expect("parse");
        let written = write(&e).expect("write");
        let text = String::from_utf8(written.clone()).expect("utf-8");
        assert!(text.starts_with(DECLARATION), "{text}");
        assert!(text.contains("    <int name=\"launches\" value=\"-3\" />\n"), "{text}");
        assert!(text.contains("    <float name=\"ratio\" value=\"0.1\" />\n"), "{text}");
        assert!(text.contains("    <float name=\"inf\" value=\"-Infinity\" />\n"), "{text}");
        assert!(text.contains("<string name=\"lines\">one&#10;two&#9;&lt;3&gt;</string>"), "{text}");
        assert!(text.contains("    <set name=\"tags\">\n        <string>a</string>\n        <string>b</string>\n    </set>\n"), "{text}");
        let back = parse(&written).expect("reparse");
        assert_eq!(back.len(), e.len());
        for (k, v) in &e {
            match (v, &back[k]) {
                (PrefValue::Float(a), PrefValue::Float(b)) if a.is_nan() => assert!(b.is_nan()),
                (a, b) => assert_eq!(a, b, "{k}"),
            }
        }
        assert_eq!(write(&Entries::new()).expect("empty"), format!("{DECLARATION}<map />\n").into_bytes());
    }

    #[test]
    fn floats_round_trip_through_javas_reading() {
        for f in [0.1f32, 1.0e10, 1.0e-7, -0.0, f32::MAX, f32::MIN_POSITIVE, 3.4028235e38, 16_777_217.0] {
            let text = java_float(f);
            assert_eq!(text.parse::<f32>().expect(&text).to_bits(), f.to_bits(), "{text}");
        }
    }

    #[test]
    fn what_no_type_holds_is_kept_as_stored() {
        let xml = "<map>
            <null name=\"gone\" />
            <double name=\"d\" value=\"2.5\" />
            <int-array name=\"ia\" num=\"2\"><item value=\"1\" /><item value=\"2\" /></int-array>
            <string name=\"k\">v</string>
        </map>";
        let e = parse(xml.as_bytes()).expect("parse");
        assert_eq!(e["gone"], PrefValue::Unsupported { native: "null".into(), raw: String::new() });
        assert_eq!(e["d"], PrefValue::Unsupported { native: "double".into(), raw: "2.5".into() });
        let PrefValue::Unsupported { native, raw } = &e["ia"] else { panic!("{:?}", e["ia"]) };
        assert_eq!(native, "int-array");
        assert!(raw.starts_with("<int-array name=\"ia\"") && raw.ends_with("</int-array>"), "{raw}");
        // Written back, each is the element it was.
        let back = parse(&write(&e).expect("write")).expect("reparse");
        assert_eq!(back, e);
    }

    #[test]
    fn broken_files_say_what_is_wrong() {
        let err = |x: &str| parse(x.as_bytes()).expect_err(x);
        assert!(err("<map><int name=\"n\" value=\"x\" /></map>").contains("`x` isn't a 32-bit integer"));
        assert!(err("<map><int name=\"n\" value=\"2147483648\" /></map>").contains("32-bit"));
        assert!(err("<map><string>v</string></map>").contains("has no `name`"));
        assert!(err("<map><string name=\"k\">v</map>").contains("</map> closes <string>"));
        assert!(err("<map><string name=\"k\">v").contains("isn't closed"));
        assert!(err("<list />").contains("not <map>"));
        assert!(err("<map /><map />").contains("after the closing"));
        assert!(err("<map><string name=\"k\">&bogus;</string></map>").contains("unknown reference"));
        assert!(parse(b"ABX\0\x00").expect_err("abx").contains("binary XML"));
        // Empty, a comment, a BOM and single quotes are all fine.
        assert_eq!(parse(b""), Ok(Entries::new()));
        assert_eq!(parse(b"  \n"), Ok(Entries::new()));
        let e = parse("\u{feff}<?xml version='1.0'?><!-- hi --><map><boolean name='b' value='TRUE'/></map>".as_bytes()).expect("ok");
        assert_eq!(e["b"], PrefValue::Bool(true));
    }
}
