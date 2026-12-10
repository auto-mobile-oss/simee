//! What the desktop's Logs pane decides about a log line (#1468): its level (logcat's V D I W E F
//! and the unified log's Default, Info, Debug, Error and Fault), how much of its start is the
//! time and level gutter that stays in view while a long line scrolls sideways, and which byte
//! ranges a find box and the user's highlight rules mark. Pure: the pane draws; this reads text.
//! A line that isn't in either format has no level and no gutter, never an error.

use std::ops::Range;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// A line's severity, in logcat's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Verbose,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Level {
    /// Every level, quietest first.
    pub const ALL: [Level; 6] = [Level::Verbose, Level::Debug, Level::Info, Level::Warn, Level::Error, Level::Fatal];

    /// Logcat's letter for it.
    pub fn letter(self) -> char {
        match self {
            Level::Verbose => 'V',
            Level::Debug => 'D',
            Level::Info => 'I',
            Level::Warn => 'W',
            Level::Error => 'E',
            Level::Fatal => 'F',
        }
    }

    /// A recorded log line's `lvl`: logcat's letter (`E`) or the unified log's word (`Error`).
    pub fn of(lvl: &str) -> Option<Level> {
        let mut chars = lvl.chars();
        match (chars.next(), chars.next()) {
            // Logcat's `A` (assert) is as bad as fatal.
            (Some('A'), None) => Some(Level::Fatal),
            (Some(c), None) => Level::from_letter(c),
            _ => Level::from_word(lvl),
        }
    }

    fn from_letter(c: char) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.letter() == c)
    }

    /// The unified log's word for a message type (`Default`, `Info`, `Debug`, `Error`, `Fault`),
    /// or `<Notice>`-style bracketed names without the brackets.
    fn from_word(w: &str) -> Option<Level> {
        match w.to_ascii_lowercase().as_str() {
            "default" | "notice" | "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            "error" => Some(Level::Error),
            "fault" => Some(Level::Fatal),
            _ => None,
        }
    }
}

/// What reading one line found. The pane draws the time and level apart, in a gutter that stays
/// in view while a long line scrolls sideways, and the rest of the line (its body) beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The time token (`10:00:00.123`); empty for a line with none.
    pub time: Range<usize>,
    /// The level's token (`W`, `Error`, `<Notice>`) in the line, to leave out of the body.
    pub tag: Option<Range<usize>>,
    pub level: Option<Level>,
    /// The gutter's width in characters: the time, a space and the level's letter; 0 with no time.
    pub gutter_cols: usize,
    /// The body's width in characters.
    pub cols: usize,
}

impl Line {
    /// Writes the gutter's text into `out` (cleared first): the time and the level's letter.
    pub fn gutter(&self, line: &str, out: &mut String) {
        out.clear();
        if self.time.is_empty() {
            return;
        }
        out.push_str(&line[self.time.clone()]);
        out.push(' ');
        out.push(self.level.map_or(' ', Level::letter));
    }

    /// Writes the body into `out` (cleared first): the line without its time and level tokens
    /// (and the space after each).
    pub fn body(&self, line: &str, out: &mut String) {
        out.clear();
        let cut = |r: &Range<usize>| r.start..(r.end + usize::from(line[r.end..].starts_with(' '))).min(line.len());
        let mut at = 0;
        for r in [Some(&self.time), self.tag.as_ref()].into_iter().flatten().filter(|r| !r.is_empty()) {
            let r = cut(r);
            if r.start >= at {
                out.push_str(&line[at..r.start]);
                at = r.end;
            }
        }
        out.push_str(&line[at..]);
    }
}

fn is_numeric(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `t` looks like a date (`11-29`, `2026-11-28`) or a time (`10:41:02.123`, with an
/// optional `+0000`).
fn is_stamp(t: &str) -> bool {
    t.as_bytes().first().is_some_and(u8::is_ascii_digit) && t.bytes().all(|b| b.is_ascii_digit() || b"-:.+/Z".contains(&b))
}

/// Reads `line`'s level and time: logcat's `MM-DD HH:MM:SS.mmm PID TID L tag: message`
/// (threadtime), the unified log's `date time 0xTHREAD Level …`, and the plain
/// `date time proc[pid:tid] <Notice> …`.
pub fn parse(line: &str) -> Line {
    let mut tokens: [(usize, usize); 5] = [(0, 0); 5];
    let mut n = 0;
    let mut at = 0;
    while n < tokens.len() {
        let rest = &line[at..];
        let start = at + rest.len() - rest.trim_start().len();
        if start >= line.len() {
            break;
        }
        let len = line[start..].find(char::is_whitespace).unwrap_or(line.len() - start);
        tokens[n] = (start, start + len);
        n += 1;
        at = start + len;
    }
    let tok = |i: usize| (i < n).then(|| &line[tokens[i].0..tokens[i].1]);
    let plain = Line { time: 0..0, tag: None, level: None, gutter_cols: 0, cols: line.chars().count() };
    if !(tok(0).is_some_and(is_stamp) && tok(1).is_some_and(is_stamp)) {
        return plain;
    }
    let time = tokens[1].0..tokens[1].1;
    let found = |tag: Option<usize>, level: Option<Level>| {
        let tag = tag.map(|i| tokens[i].0..tokens[i].1);
        let mut l = Line { time: time.clone(), tag, level, gutter_cols: line[time.clone()].chars().count() + 2, cols: 0 };
        let mut body = String::new();
        l.body(line, &mut body);
        l.cols = body.chars().count();
        l
    };
    // Logcat: date, time, pid, tid, letter.
    if let (Some(pid), Some(tid), Some(l)) = (tok(2), tok(3), tok(4))
        && is_numeric(pid)
        && is_numeric(tid)
        && l.len() == 1
        && let Some(level) = l.chars().next().and_then(Level::from_letter)
    {
        return found(Some(4), Some(level));
    }
    // The unified log: date, time, thread (0x…), type.
    if let (Some(thread), Some(kind)) = (tok(2), tok(3))
        && thread.starts_with("0x")
        && let Some(level) = Level::from_word(kind)
    {
        return found(Some(3), Some(level));
    }
    // `date time proc[pid:tid] <Notice>`.
    if let Some(kind) = tok(3)
        && let Some(word) = kind.strip_prefix('<').and_then(|k| k.strip_suffix('>'))
        && let Some(level) = Level::from_word(word)
    {
        return found(Some(3), Some(level));
    }
    // Only a time: it still stays in view.
    found(None, None)
}

/// Where a line came from and what it said, for the pane's row menu (#2021): the tag (logcat) or
/// process (the unified log) and the text after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fields {
    /// The tag or process, without its colon or `[pid:tid]`; `None` for a line that has none.
    pub source: Option<String>,
    /// The line after its time, level and source: all of a line with none.
    pub message: String,
}

/// Reads a line's [`Fields`], in the three formats [`parse`] reads.
pub fn fields(line: &str) -> Fields {
    let mut tokens: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    while tokens.len() < 8 {
        let rest = &line[at..];
        let start = at + rest.len() - rest.trim_start().len();
        if start >= line.len() {
            break;
        }
        let len = line[start..].find(char::is_whitespace).unwrap_or(line.len() - start);
        tokens.push(start..start + len);
        at = start + len;
    }
    let tok = |i: usize| tokens.get(i).map(|r| &line[r.clone()]);
    let after = |i: usize| line[tokens[i].end..].trim().to_owned();
    let plain = || Fields { source: None, message: line.trim().to_owned() };
    let info = parse(line);
    if info.tag.is_none() {
        return plain();
    }
    // `proc[pid:tid] <Notice>`: the process is the token before its brackets.
    if tok(3).is_some_and(|k| k.starts_with('<')) {
        let source = tok(2).and_then(|p| p.split('[').next()).filter(|p| !p.is_empty()).map(str::to_owned);
        return Fields { source, message: after(3) };
    }
    // Unified: date, time, thread, type, activity, pid, ttl, `process:`.
    if tok(2).is_some_and(|t| t.starts_with("0x")) {
        return match tok(7).and_then(|p| p.strip_suffix(':')).filter(|p| !p.is_empty()) {
            Some(p) => Fields { source: Some(p.to_owned()), message: after(7) },
            None => Fields { source: None, message: after(3) },
        };
    }
    // Logcat: date, time, pid, tid, level, `tag:`.
    match tok(5).and_then(|t| t.strip_suffix(':')).filter(|t| !t.is_empty()) {
        Some(t) => Fields { source: Some(t.to_owned()), message: after(5) },
        None => Fields { source: None, message: after(4) },
    }
}

/// `text` as a regex that matches it literally, for a find box that is in regex mode.
pub fn literal(text: &str) -> String {
    regex::escape(text)
}

/// A log read once: each line's [`Line`], and the widest of each, for the pane's width.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub lines: Vec<Line>,
    pub max_cols: usize,
    pub max_gutter_cols: usize,
}

impl Index {
    pub fn build(lines: &[String]) -> Index {
        let lines: Vec<Line> = lines.iter().map(|l| parse(l)).collect();
        let max_cols = lines.iter().map(|l| l.cols).max().unwrap_or(0);
        let max_gutter_cols = lines.iter().map(|l| l.gutter_cols).max().unwrap_or(0);
        Index { lines, max_cols, max_gutter_cols }
    }
}

/// A color a highlight rule paints behind its matches; the pane maps each to its palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tint {
    Yellow,
    Green,
    Blue,
    Pink,
    Orange,
    Red,
}

impl Tint {
    pub const ALL: [Tint; 6] = [Tint::Yellow, Tint::Green, Tint::Blue, Tint::Pink, Tint::Orange, Tint::Red];

    /// The one after it, wrapping: each rule added takes the next.
    pub fn next(self) -> Tint {
        let i = Tint::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Tint::ALL[(i + 1) % Tint::ALL.len()]
    }
}

/// A saved highlight rule: a pattern and the color behind its matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub pattern: String,
    pub regex: bool,
    pub case: bool,
    pub tint: Tint,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { pattern: String::new(), regex: false, case: false, tint: Tint::Green }
    }
}

/// What a range is marked for: the find box, or the rule at that index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Find,
    Rule(usize),
}

/// One marked byte range of a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub range: Range<usize>,
    pub mark: Mark,
}

/// The most ranges one line is marked in: a pattern that matches every character stays bounded.
pub const MAX_HITS: usize = 64;

/// A compiled pattern is refused above this many bytes of program: a hostile regex can't stall the pane.
const SIZE_LIMIT: usize = 1 << 20;

fn compile(pattern: &str, regex: bool, case: bool) -> Result<Regex, String> {
    let source = if regex { pattern.to_owned() } else { regex::escape(pattern) };
    RegexBuilder::new(&source).case_insensitive(!case).size_limit(SIZE_LIMIT).dfa_size_limit(SIZE_LIMIT).build().map_err(|e| match e {
        regex::Error::Syntax(s) => s.lines().last().unwrap_or("not a pattern").trim_start_matches("error: ").to_owned(),
        regex::Error::CompiledTooBig(_) => "that pattern is too large".to_owned(),
        _ => "not a pattern".to_owned(),
    })
}

/// The find box and the saved rules, compiled once for a pane's lines.
#[derive(Clone, Debug, Default)]
pub struct Highlighter {
    find: Option<Regex>,
    rules: Vec<(usize, Regex)>,
}

impl Highlighter {
    /// Compiles `find` (empty finds nothing) and each rule with a pattern. A find that isn't a
    /// pattern is an `Err` with why, and marks nothing; a bad rule is skipped.
    pub fn new(find: &str, case: bool, regex: bool, rules: &[Rule]) -> (Highlighter, Option<String>) {
        let (find, error) = if find.is_empty() {
            (None, None)
        } else {
            match compile(find, regex, case) {
                Ok(r) => (Some(r), None),
                Err(e) => (None, Some(e)),
            }
        };
        let rules = rules
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.pattern.is_empty())
            .filter_map(|(i, r)| compile(&r.pattern, r.regex, r.case).ok().map(|re| (i, re)))
            .collect();
        (Highlighter { find, rules }, error)
    }

    /// Whether nothing is marked, so a line needn't be read.
    pub fn is_empty(&self) -> bool {
        self.find.is_none() && self.rules.is_empty()
    }

    /// Whether the find box matches `line`.
    pub fn finds(&self, line: &str) -> bool {
        self.find.as_ref().is_some_and(|f| f.is_match(line))
    }

    /// The ranges of `line` to mark, sorted and not overlapping, into `out` (cleared first).
    /// The find box wins an overlap over the rules, and an earlier rule over a later one.
    pub fn hits(&self, line: &str, out: &mut Vec<Hit>) {
        out.clear();
        let sources = self.find.iter().map(|f| (Mark::Find, f)).chain(self.rules.iter().map(|(i, r)| (Mark::Rule(*i), r)));
        for (mark, re) in sources {
            for m in re.find_iter(line) {
                if out.len() >= MAX_HITS {
                    break;
                }
                let range = m.start()..m.end();
                if range.is_empty() || out.iter().any(|h| h.range.start < range.end && range.start < h.range.end) {
                    continue;
                }
                out.push(Hit { range, mark });
            }
        }
        out.sort_by_key(|h| h.range.start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGCAT: &str = "11-29 10:00:00.123  1234  5678 W ActivityManager: slow operation: 150ms";
    const UNIFIED: &str = "2026-11-28 10:41:02.123456+0000 0x1f3 Error 0x0 812 0 Shop: (Net) request failed";
    const PLAIN: &str = "2026-11-28 10:41:02.037 Shop[812:4000] <Notice> request 1 finished";

    #[test]
    fn a_recorded_lvl_reads_as_a_level() {
        assert_eq!(Level::of("E"), Some(Level::Error));
        assert_eq!(Level::of("A"), Some(Level::Fatal));
        assert_eq!(Level::of("W"), Some(Level::Warn));
        assert_eq!(Level::of("Fault"), Some(Level::Fatal));
        assert_eq!(Level::of("error"), Some(Level::Error));
        assert_eq!(Level::of("Default"), Some(Level::Info));
        assert_eq!(Level::of(""), None);
        assert_eq!(Level::of("x"), None);
    }

    fn parts(line: &str) -> (String, String, Option<Level>) {
        let l = parse(line);
        let (mut g, mut b) = (String::new(), String::new());
        l.gutter(line, &mut g);
        l.body(line, &mut b);
        (g, b, l.level)
    }

    #[test]
    fn logcat_lines_split_into_a_time_and_level_gutter_and_a_body() {
        let (g, b, level) = parts(LOGCAT);
        assert_eq!((g.as_str(), level), ("10:00:00.123 W", Some(Level::Warn)));
        assert_eq!(b, "11-29  1234  5678 ActivityManager: slow operation: 150ms");
        let l = parse(LOGCAT);
        assert_eq!((l.gutter_cols, l.cols), (g.chars().count(), b.chars().count()));
    }

    #[test]
    fn every_logcat_letter_is_a_level() {
        for lv in Level::ALL {
            let line = format!("01-02 03:04:05.006 1 2 {} T: m", lv.letter());
            assert_eq!(parse(&line).level, Some(lv), "{line}");
            assert_eq!(parts(&line).0, format!("03:04:05.006 {}", lv.letter()));
        }
        assert_eq!(parse("01-02 03:04:05.006 1 2 X T: m").level, None, "X isn't a level");
    }

    #[test]
    fn unified_log_lines_map_their_type() {
        let (g, b, level) = parts(UNIFIED);
        assert_eq!((g.as_str(), level), ("10:41:02.123456+0000 E", Some(Level::Error)));
        assert_eq!(b, "2026-11-28 0x1f3 0x0 812 0 Shop: (Net) request failed");
        assert_eq!(parse("2026-11-28 10:41:02.1+0000 0x1 Fault 0x0 1 0 a: b").level, Some(Level::Fatal));
        assert_eq!(parse("2026-11-28 10:41:02.1+0000 0x1 Default 0x0 1 0 a: b").level, Some(Level::Info));
        assert_eq!(parse("2026-11-28 10:41:02.1+0000 0x1 Debug 0x0 1 0 a: b").level, Some(Level::Debug));
    }

    #[test]
    fn a_bracketed_notice_is_info_and_leaves_the_body() {
        let (g, b, level) = parts(PLAIN);
        assert_eq!((g.as_str(), level), ("10:41:02.037 I", Some(Level::Info)));
        assert_eq!(b, "2026-11-28 Shop[812:4000] request 1 finished");
    }

    #[test]
    fn a_line_with_a_time_only_keeps_the_time_and_one_with_nothing_has_no_gutter() {
        let (g, b, level) = parts("2026-11-28 10:41:02.037 something else entirely");
        assert_eq!((g.as_str(), b.as_str(), level), ("10:41:02.037  ", "2026-11-28 something else entirely", None));
        let (g, b, level) = parts("--------- beginning of main");
        assert_eq!((g.as_str(), b.as_str(), level), ("", "--------- beginning of main", None));
        assert_eq!(parse("--------- beginning of main").gutter_cols, 0);
        assert_eq!(parts(""), (String::new(), String::new(), None));
        assert_eq!(parse("   ").time, 0..0);
    }

    #[test]
    fn a_level_at_the_end_of_the_line_leaves_a_body_without_it() {
        assert_eq!(parts("01-02 03:04:05.006 1 2 E").1, "01-02 1 2 ");
        assert_eq!(parts("01-02 03:04:05.006").1, "01-02 ");
    }

    #[test]
    fn widths_count_characters_not_bytes() {
        let line = "01-02 03:04:05.006 1 2 I é: ünï";
        let l = parse(line);
        assert_eq!(l.cols, "01-02 1 2 é: ünï".chars().count());
        assert!(l.cols < "01-02 1 2 é: ünï".len());
    }

    #[test]
    fn the_index_keeps_the_widest_line_and_gutter() {
        let i = Index::build(&[LOGCAT.to_owned(), "short".to_owned(), UNIFIED.to_owned()]);
        assert_eq!(i.lines.len(), 3);
        assert_eq!(i.max_cols, i.lines.iter().map(|l| l.cols).max().expect("lines"));
        assert_eq!(i.max_gutter_cols, parse(UNIFIED).gutter_cols);
        assert_eq!(Index::build(&[]), Index::default());
    }

    fn marks(h: &Highlighter, line: &str) -> Vec<(String, Mark)> {
        let mut out = Vec::new();
        h.hits(line, &mut out);
        out.into_iter().map(|h| (line[h.range].to_owned(), h.mark)).collect()
    }

    #[test]
    fn a_find_is_plain_text_and_ignores_case_unless_asked() {
        let (h, err) = Highlighter::new("a.b", false, false, &[]);
        assert!(err.is_none());
        assert_eq!(marks(&h, "A.B axb a.b"), [("A.B".into(), Mark::Find), ("a.b".into(), Mark::Find)], "the dot is a dot");
        let (h, _) = Highlighter::new("a.b", true, false, &[]);
        assert_eq!(marks(&h, "A.B a.b"), [("a.b".into(), Mark::Find)]);
    }

    #[test]
    fn a_find_can_be_a_regex() {
        let (h, _) = Highlighter::new(r"\d+ms", false, true, &[]);
        assert_eq!(marks(&h, "took 150ms then 7MS"), [("150ms".into(), Mark::Find), ("7MS".into(), Mark::Find)]);
        let (h, _) = Highlighter::new(r"\d+ms", true, true, &[]);
        assert_eq!(marks(&h, "150ms 7MS").len(), 1);
    }

    #[test]
    fn a_find_that_is_not_a_pattern_says_why_and_marks_nothing() {
        let (h, err) = Highlighter::new("(oops", false, true, &[]);
        assert!(err.is_some_and(|e| !e.is_empty()));
        assert!(h.is_empty() && !h.finds("(oops"));
        // The same text as plain text is fine.
        let (h, err) = Highlighter::new("(oops", false, false, &[]);
        assert!(err.is_none() && h.finds("an (oops here"));
    }

    #[test]
    fn a_pattern_too_large_is_refused() {
        let (h, err) = Highlighter::new(r"(\w{500}){500}", false, true, &[]);
        assert!(err.is_some() && h.is_empty());
    }

    #[test]
    fn rules_mark_under_their_own_index_and_the_find_wins_an_overlap() {
        let rules = [
            Rule { pattern: "timeout".into(), ..Rule::default() },
            Rule { pattern: "[".into(), regex: true, ..Rule::default() },
            Rule { pattern: "net".into(), tint: Tint::Blue, ..Rule::default() },
        ];
        let (h, _) = Highlighter::new("network", false, false, &rules);
        let m = marks(&h, "network timeout");
        assert_eq!(
            m,
            [("network".into(), Mark::Find), ("timeout".into(), Mark::Rule(0))],
            "the bad rule is skipped, `net` loses to the find"
        );
    }

    #[test]
    fn ranges_are_sorted_bounded_and_never_empty() {
        let (h, _) = Highlighter::new("a*", false, true, &[]);
        assert_eq!(marks(&h, "bbb"), [], "an empty match marks nothing");
        let (h, _) = Highlighter::new("a", false, false, &[]);
        let mut out = Vec::new();
        h.hits(&"a".repeat(1000), &mut out);
        assert_eq!(out.len(), MAX_HITS);
        assert!(out.windows(2).all(|w| w[0].range.end <= w[1].range.start));
    }

    #[test]
    fn rules_round_trip_through_json_and_old_files_default() {
        let r = Rule { pattern: "x".into(), regex: true, case: true, tint: Tint::Pink };
        let json = serde_json::to_string(&r).expect("writes");
        assert!(json.contains("\"pink\""));
        assert_eq!(serde_json::from_str::<Rule>(&json).expect("reads"), r);
        assert_eq!(serde_json::from_str::<Rule>(r#"{"pattern":"y"}"#).expect("reads").tint, Tint::Green);
        assert_eq!(Tint::Red.next(), Tint::Yellow);
    }

    #[test]
    fn fields_read_the_tag_or_process_and_the_message() {
        let f = fields(LOGCAT);
        assert_eq!((f.source.as_deref(), f.message.as_str()), (Some("ActivityManager"), "slow operation: 150ms"));
        let f = fields(UNIFIED);
        assert_eq!((f.source.as_deref(), f.message.as_str()), (Some("Shop"), "(Net) request failed"));
        let f = fields(PLAIN);
        assert_eq!((f.source.as_deref(), f.message.as_str()), (Some("Shop"), "request 1 finished"));
    }

    #[test]
    fn a_line_with_no_source_is_all_message() {
        let f = fields("  just some text ");
        assert_eq!((f.source, f.message.as_str()), (None, "just some text"));
        // A time but no level: nothing to call a tag.
        let f = fields("11-29 10:00:00.123 hello there");
        assert_eq!(f.source, None);
        // A logcat line whose tag has no colon has none either; the message still skips the level.
        let f = fields("11-29 10:00:00.123  1234  5678 W notag");
        assert_eq!((f.source, f.message.as_str()), (None, "notag"));
        assert_eq!(fields("").message, "");
    }

    #[test]
    fn a_literal_matches_itself_as_a_regex() {
        let pat = literal("a.b(c)");
        assert_eq!(pat, r"a\.b\(c\)");
        assert!(Regex::new(&pat).expect("a pattern").is_match("xa.b(c)"));
    }
}
