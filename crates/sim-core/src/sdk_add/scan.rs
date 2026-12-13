//! Text scanning shared by the Gradle, Swift and YAML planners: comments and strings blanked so a
//! brace inside one never counts, delimiter matching, and text edits.

/// One insertion at a byte offset of the original text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    /// Byte offset in the original text, on a char boundary.
    pub at: usize,
    /// The text inserted there.
    pub text: String,
}

/// Applies insertions to `text`. Edits at one offset keep their order; offsets past the end clamp.
pub fn apply_edits(text: &str, edits: &[TextEdit]) -> String {
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| e.at);
    let mut out = String::with_capacity(text.len() + edits.iter().map(|e| e.text.len()).sum::<usize>());
    let mut last = 0;
    for e in sorted {
        let at = e.at.min(text.len());
        out.push_str(&text[last..at]);
        out.push_str(&e.text);
        last = at;
    }
    out.push_str(&text[last..]);
    out
}

/// `text` with every comment (`//`, `/* */`, and `#` lines when `hash` is set) and, unless
/// `keep_strings`, every string's contents replaced by spaces. Same length and same newlines, so
/// offsets into the result are offsets into `text`.
pub fn mask(text: &str, keep_strings: bool, hash: bool) -> String {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut [u8], from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if hash && c == b'#' {
            let end = text[i..].find('\n').map_or(b.len(), |n| i + n);
            blank(&mut out, i, end);
            i = end;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let end = text[i..].find('\n').map_or(b.len(), |n| i + n);
            blank(&mut out, i, end);
            i = end;
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let end = text[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
            blank(&mut out, i, end);
            i = end;
        } else if c == b'"' && text[i..].starts_with("\"\"\"") {
            let end = text[i + 3..].find("\"\"\"").map_or(b.len(), |n| i + 3 + n + 3);
            if !keep_strings {
                blank(&mut out, i + 3, end.saturating_sub(3).max(i + 3));
            }
            i = end;
        } else if c == b'"' || c == b'\'' {
            let end = skip_string(b, i).min(b.len());
            let inner_end = if end > i + 1 && b[end - 1] == c { end - 1 } else { end };
            if !keep_strings && inner_end > i + 1 {
                blank(&mut out, i + 1, inner_end);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    // Only ASCII bytes were written over whole chars' bytes, so this is valid UTF-8 unless a
    // multi-byte char was cut by a `\\` skip; fall back to lossy in that case.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// The offset past the string that starts with the quote at `i`: escapes, Kotlin's `${...}` and
/// Swift's `\(...)` (which may hold quotes of their own) don't end it, and a newline does.
fn skip_string(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() && b[j] != q && b[j] != b'\n' {
        if b[j] == b'\\' {
            if q == b'"' && b.get(j + 1) == Some(&b'(') {
                j = skip_group(b, j + 1, b'(', b')');
            } else {
                j += 2;
            }
        } else if q == b'"' && b[j] == b'$' && b.get(j + 1) == Some(&b'{') {
            j = skip_group(b, j + 1, b'{', b'}');
        } else {
            j += 1;
        }
    }
    (j + 1).min(b.len())
}

/// The offset past the group whose opener is at `i`, skipping the strings inside it.
fn skip_group(b: &[u8], i: usize, open: u8, close: u8) -> usize {
    let mut depth = 0;
    let mut j = i;
    while j < b.len() {
        match b[j] {
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            b'"' | b'\'' => {
                j = skip_string(b, j);
                continue;
            }
            _ => {}
        }
        j += 1;
    }
    b.len()
}

/// Nesting depth before each byte of a masked text, counting `(`, `[` and `{`.
pub fn depths(masked: &str) -> Vec<i32> {
    let mut d = 0;
    masked
        .bytes()
        .map(|c| {
            let before = d;
            match c {
                b'(' | b'[' | b'{' => d += 1,
                b')' | b']' | b'}' => d -= 1,
                _ => {}
            }
            before
        })
        .collect()
}

/// The offset of the delimiter closing the one at `open` in a masked text.
pub fn close_of(masked: &str, open: usize) -> Option<usize> {
    let mut d = 0;
    for (i, c) in masked.bytes().enumerate().skip(open) {
        match c {
            b'(' | b'[' | b'{' => d += 1,
            b')' | b']' | b'}' => {
                d -= 1;
                if d == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Offsets where `word` starts at nesting depth `depth` as a whole word, in a masked text.
pub fn words_at_depth(masked: &str, depths: &[i32], word: &str, depth: i32) -> Vec<usize> {
    let b = masked.as_bytes();
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    masked
        .match_indices(word)
        .map(|(i, _)| i)
        .filter(|&i| {
            depths.get(i) == Some(&depth) && (i == 0 || !is_ident(b[i - 1])) && b.get(i + word.len()).is_none_or(|c| !is_ident(*c))
        })
        .collect()
}

/// The offset of the first non-space byte after `from`, if any.
pub fn skip_space(text: &str, from: usize) -> Option<usize> {
    text[from..].find(|c: char| !c.is_whitespace()).map(|n| from + n)
}

/// The start of the line holding `at`.
pub fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

/// The leading whitespace of the line holding `at`.
pub fn indent_of(text: &str, at: usize) -> &str {
    let s = line_start(text, at);
    let rest = &text[s..];
    let n = rest.find(|c: char| c != ' ' && c != '\t').unwrap_or(rest.len());
    &rest[..n]
}

/// The line ending `text` uses, so an inserted line doesn't mix them.
pub fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The edit that appends `lines` (each without a newline) as whole lines at the start of the line
/// at offset `line_at`, or at the end of the text when `line_at` is the text's length.
pub fn insert_lines(text: &str, line_at: usize, lines: &[String]) -> TextEdit {
    let eol = eol(text);
    let mut s = String::new();
    if line_at >= text.len() && !text.is_empty() && !text.ends_with('\n') {
        s.push_str(eol);
    }
    for l in lines {
        s.push_str(l);
        s.push_str(eol);
    }
    TextEdit { at: line_at.min(text.len()), text: s }
}

/// The offset just past the end of the line holding `at` (after its newline).
pub fn next_line_start(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |n| at + n + 1)
}

/// The edit that adds `element` to the array whose `[` is at `open` and `]` at `close` (masked
/// offsets), after the last element, on its own line when the array spans lines.
pub fn push_array_element(text: &str, masked: &str, open: usize, close: usize, element: &str) -> TextEdit {
    let inner = &masked[open + 1..close];
    let Some(last_rel) = inner.rfind(|c: char| !c.is_whitespace()) else {
        return TextEdit { at: open + 1, text: element.to_string() };
    };
    let last = open + 1 + last_rel;
    let at = last + 1;
    let comma = masked.as_bytes()[last] == b',';
    if inner.contains('\n') {
        let indent = indent_of(text, last);
        let (lead, trail) = if comma { ("", ",") } else { (",", "") };
        let eol = eol(text);
        TextEdit { at, text: format!("{lead}{eol}{indent}{element}{trail}") }
    } else {
        let lead = if comma { " " } else { ", " };
        TextEdit { at, text: format!("{lead}{element}") }
    }
}
