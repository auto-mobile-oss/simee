//! The innermost functions of a `time-profile` export, read as a stream (#668). An all-processes
//! recording's export is about 110 MB of XML, too much for the tree [`crate::xctrace_profile`]
//! builds, so this reads one tag at a time and keeps only the names the export points back to
//! (`ref`), up to a fixed number.

use std::collections::HashMap;
use std::io::BufRead;

/// The longest tag read; a frame's holds one symbol name.
const MAX_TAG: usize = 1 << 20;
/// The most ids remembered (a frame, a call stack), and the most distinct names: a trace past
/// either is refused, not counted wrong.
const MAX_IDS: usize = 4_000_000;
const MAX_NAMES: usize = 1_000_000;

/// Samples by the innermost frame with a name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leaves {
    /// Every sample that has a call stack.
    pub samples: u64,
    /// The functions with the most samples, most first.
    pub functions: Vec<(String, u64)>,
}

/// One tag's text without its angle brackets; `None` at the end of the file. Character data is
/// skipped: names are attributes. A `>` inside a quoted attribute doesn't end a tag.
fn tag(input: &mut impl BufRead, out: &mut Vec<u8>) -> Result<bool, String> {
    let read = |e: std::io::Error| format!("reading the xctrace export: {e}");
    out.clear();
    if input.skip_until(b'<').map_err(read)? == 0 {
        return Ok(false);
    }
    let mut quote = None;
    loop {
        let buffer = input.fill_buf().map_err(read)?;
        if buffer.is_empty() {
            // Character data to the end, or a tag cut short: the caller misses the closing tag.
            return Ok(false);
        }
        let mut end = None;
        for (i, &b) in buffer.iter().enumerate() {
            match (quote, b) {
                (None, b'>') => {
                    end = Some(i);
                    break;
                }
                (None, b'"' | b'\'') => quote = Some(b),
                (Some(q), b) if q == b => quote = None,
                _ => {}
            }
        }
        let taken = end.unwrap_or(buffer.len());
        if out.len() + taken > MAX_TAG {
            return Err("not an xctrace export: a tag over 1 MiB".into());
        }
        out.extend_from_slice(&buffer[..taken]);
        input.consume(end.map_or(taken, |e| e + 1));
        if end.is_some() {
            return Ok(true);
        }
    }
}

/// The value of attribute `name` in a tag's text, as written.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag.split_once(|c: char| c.is_ascii_whitespace())?.1;
    loop {
        let (key, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, next) = after[1..].split_once(quote)?;
        if key.trim() == name {
            return Some(value);
        }
        rest = next;
    }
}

fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    ["&lt;<", "&gt;>", "&quot;\"", "&apos;'", "&amp;&"].iter().fold(text.to_owned(), |t, pair| {
        let (from, to) = pair.split_at(pair.len() - 1);
        t.replace(from, to)
    })
}

/// Whether a frame's name says what ran: not a bare address, nor the placeholder for code the
/// linker merged.
fn named(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("0x") && name != "<deduplicated_symbol>"
}

/// The innermost named function of each sample of a `time-profile` export, the `top` with the most
/// samples. An export cut short is an error.
pub fn time_profile_leaves(mut input: impl BufRead, top: usize) -> Result<Leaves, String> {
    // Names by number (`None`: nothing usable), then what each id stands for.
    let mut numbers: HashMap<String, usize> = HashMap::new();
    let mut counts: Vec<u64> = Vec::new();
    let mut unnamed = 0u64;
    let mut frames: HashMap<u64, Option<usize>> = HashMap::new();
    let mut stacks: HashMap<u64, Option<usize>> = HashMap::new();
    let mut samples = 0u64;
    // The row being read: whether it has a stack, that stack's innermost name, and the stacks open
    // (`tagged-backtrace` holds a `backtrace`), by id.
    let (mut has_stack, mut leaf): (bool, Option<usize>) = (false, None);
    let mut open: Vec<Option<u64>> = Vec::new();
    let (mut began, mut ended) = (false, false);
    let mut raw = Vec::new();
    while tag(&mut input, &mut raw)? {
        let text = String::from_utf8_lossy(&raw);
        let text = text.trim();
        let name = text.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or_default().trim_end_matches('/');
        let closed = text.ends_with('/');
        let id = || attribute(text, "id").and_then(|v| v.parse::<u64>().ok());
        let reference = || attribute(text, "ref").and_then(|v| v.parse::<u64>().ok());
        match name {
            "trace-query-result" => began = true,
            _ if !began && !text.starts_with(['?', '!']) => return Err(format!("not an xctrace export: the root element is <{name}>")),
            "/trace-query-result" => ended = true,
            "row" => (has_stack, leaf) = (false, None),
            "/row" if has_stack => {
                samples += 1;
                match leaf {
                    Some(n) => counts[n] += 1,
                    None => unnamed += 1,
                }
            }
            "backtrace" | "tagged-backtrace" => {
                if let Some(r) = reference() {
                    has_stack = true;
                    leaf = leaf.or_else(|| stacks.get(&r).copied().flatten());
                }
                if !closed {
                    open.push(id());
                }
            }
            "/backtrace" | "/tagged-backtrace" => {
                if let Some(Some(id)) = open.pop() {
                    stacks.insert(id, leaf);
                }
            }
            "frame" => {
                let found = match (reference(), attribute(text, "name")) {
                    (Some(r), _) => frames.get(&r).copied().flatten(),
                    (None, Some(name)) => {
                        let name = unescape(name);
                        named(&name).then(|| {
                            let next = counts.len();
                            let n = *numbers.entry(name).or_insert(next);
                            if n == next {
                                counts.push(0);
                            }
                            n
                        })
                    }
                    _ => None,
                };
                if let Some(id) = id() {
                    frames.insert(id, found);
                }
                if !open.is_empty() {
                    has_stack = true;
                    leaf = leaf.or(found);
                }
            }
            _ => {}
        }
        if frames.len() + stacks.len() > MAX_IDS || numbers.len() > MAX_NAMES {
            return Err("the Time Profiler export has more distinct frames than a summary reads: trace one app, or for less time".into());
        }
    }
    if !ended {
        return Err(if began { "the xctrace export is cut short" } else { "not an xctrace export: it is empty" }.into());
    }
    let mut functions: Vec<(String, u64)> = numbers.into_iter().map(|(name, n)| (name, counts[n])).filter(|(_, n)| *n > 0).collect();
    if unnamed > 0 {
        functions.push(("(no symbol)".to_owned(), unnamed));
    }
    functions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    functions.truncate(top);
    Ok(Leaves { samples, functions })
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Read};

    use super::*;

    const PROFILE: &str = include_str!("../testdata/xctrace-time-profile-synthetic.xml");

    fn wrap(rows: &str) -> String {
        format!("<?xml version=\"1.0\"?>\n<trace-query-result><node><schema name=\"time-profile\"/>{rows}</node></trace-query-result>\n")
    }

    /// The same answer as the tree reader's, whatever the read size cuts through.
    #[test]
    fn leaves_agree_with_the_tree_reader_at_any_buffer_size() {
        let mut want: HashMap<String, u64> = HashMap::new();
        for s in crate::xctrace_profile::time_profile(PROFILE).expect("tree") {
            *want.entry(s.stack.last().expect("leaf").to_string()).or_default() += 1;
        }
        for size in [1, 7, 64, 1 << 16] {
            let got = time_profile_leaves(BufReader::with_capacity(size, PROFILE.as_bytes()), 10).expect("stream");
            assert_eq!(got.samples, 4, "the row with no stack is left out");
            assert_eq!(got.functions.iter().cloned().collect::<HashMap<_, _>>(), want, "buffer {size}");
            assert_eq!(got.functions[0], ("-[Parser parse]".to_owned(), 2));
        }
    }

    /// Xcode 27 wraps a stack in `tagged-backtrace`; a name may hold a raw `>` or an entity, and a
    /// merged or unsymbolicated frame gives way to its caller.
    #[test]
    fn names_are_the_innermost_usable_ones() {
        let xml = wrap(concat!(
            "<row><tagged-backtrace id=\"1\"><backtrace id=\"2\"><frame id=\"3\" name=\"&lt;deduplicated_symbol&gt;\"/>",
            "<frame id=\"4\" name=\"0x1f\"/><frame id=\"5\" name='Array&lt;Int> -> \"x\"'><binary id=\"6\" name=\"App\"/></frame>",
            "</backtrace></tagged-backtrace></row>",
            "<row><tagged-backtrace ref=\"1\"/></row>",
            "<row><tagged-backtrace id=\"7\"><backtrace ref=\"2\"/></tagged-backtrace></row>",
            "<row><tagged-backtrace ref=\"7\"/></row>",
            "<row><backtrace id=\"8\"><frame ref=\"4\"/></backtrace></row>",
        ));
        let got = time_profile_leaves(xml.as_bytes(), 10).expect("stream");
        assert_eq!(got.samples, 5);
        assert_eq!(got.functions, [("Array<Int> -> \"x\"".to_owned(), 4), ("(no symbol)".to_owned(), 1)]);
    }

    /// 200,000 rows are made as they are read, so nothing here holds the file.
    #[test]
    fn a_large_export_is_read_without_being_held() {
        struct Rows(u32, Vec<u8>);
        impl Read for Rows {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.1.is_empty() && self.0 < 200_000 {
                    self.1 = match self.0 {
                        0 => b"<trace-query-result><row><backtrace id=\"1\"><frame id=\"2\" name=\"work\"/></backtrace></row>".to_vec(),
                        199_999 => b"</trace-query-result>".to_vec(),
                        _ => b"<row><weight fmt=\"1 ms\">1</weight><backtrace ref=\"1\"/></row>\n".to_vec(),
                    };
                    self.0 += 1;
                }
                let n = out.len().min(self.1.len());
                out[..n].copy_from_slice(&self.1[..n]);
                self.1.drain(..n);
                Ok(n)
            }
        }
        let got = time_profile_leaves(BufReader::new(Rows(0, Vec::new())), 1).expect("stream");
        assert_eq!(got, Leaves { samples: 199_999, functions: vec![("work".to_owned(), 199_999)] });
    }

    #[test]
    fn a_cut_or_foreign_file_is_an_error() {
        let e = |xml: &str| time_profile_leaves(xml.as_bytes(), 1).expect_err("refused");
        assert!(e(&PROFILE[..PROFILE.len() / 2]).contains("cut short"));
        assert!(e("<html></html>").contains("root element is <html>"));
        assert!(e("").contains("empty"));
        assert!(e("no tags at all").contains("empty"));
    }
}
