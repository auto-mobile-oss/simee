//! The `prototype_checks_v1` portable regex grammar a `pattern` check may use, ported from
//! AutoMobile's `prototypeCheckPattern.ts` (the Kotlin and Swift hosts share its fixtures).
//!
//! A group repeated more than once may not contain alternation or a variable quantifier, the
//! whole pattern has at most two variable quantifiers, and bounds are at most 100: no pattern can
//! backtrack polynomially or worse. Positions and lengths are UTF-16 code units, as in JavaScript.

use crate::contract::contract;

#[derive(Default, Clone, Copy)]
struct Body {
    variable: bool,
    alternation: bool,
}

const ESCAPED: &str = "^$\\.*+?()[]{}|/-";
const SHORTHAND: &str = "dwsDWS";

struct Parser {
    source: Vec<u16>,
    cursor: usize,
    error: Option<String>,
    variable_quantifiers: usize,
    variable: bool,
    max_bound: f64,
    max_variable: usize,
}

fn unit(c: char) -> u16 {
    c as u16
}

fn is(unit: Option<u16>, c: char) -> bool {
    unit == Some(c as u16)
}

fn among(unit: u16, set: &str) -> bool {
    set.chars().any(|c| c as u16 == unit)
}

impl Parser {
    fn at(&self, index: usize) -> Option<u16> {
        self.source.get(index).copied()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        let prefix: Vec<u16> = prefix.encode_utf16().collect();
        self.source.get(self.cursor..).is_some_and(|rest| rest.starts_with(&prefix))
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(message.into());
        }
    }

    fn body(&mut self, group: bool) -> Body {
        let mut body = Body::default();
        while self.cursor < self.source.len() && self.error.is_none() {
            let char = self.source[self.cursor];
            if char == unit(')') {
                if group {
                    self.cursor += 1;
                } else {
                    self.fail("Unmatched closing group");
                }
                return body;
            }
            if char == unit('|') {
                body.alternation = true;
                self.cursor += 1;
                continue;
            }
            self.body_atom(&mut body, char);
        }
        if group && self.error.is_none() {
            self.fail("Unclosed group");
        }
        body
    }

    fn body_atom(&mut self, body: &mut Body, char: u16) {
        let atom = self.atom();
        let maximum = self.quantifier();
        let repeated = maximum.is_some_and(|m| m > 1.0);
        if maximum.is_some() && (char == unit('^') || char == unit('$')) {
            self.fail("Anchor cannot be quantified");
        }
        if repeated && atom.is_some_and(|a| a.variable || a.alternation) {
            self.fail("Repeated group contains repetition or alternation");
        }
        body.variable |= self.variable || atom.is_some_and(|a| a.variable);
        body.alternation |= atom.is_some_and(|a| a.alternation);
    }

    fn atom(&mut self) -> Option<Body> {
        let char = self.at(self.cursor);
        self.cursor += 1;
        let char = char?;
        if char == unit('\\') {
            self.escape();
        } else if char == unit('[') {
            self.character_class();
        } else if char == unit('(') {
            if is(self.at(self.cursor), '?') {
                if self.starts_with("?:") {
                    self.cursor += 2;
                } else {
                    let message = self.group_error();
                    self.fail(message);
                    return None;
                }
            }
            return Some(self.body(true));
        } else if among(char, "*+?{}]") {
            self.fail("Unexpected metacharacter or quantifier");
        }
        None
    }

    fn group_error(&self) -> &'static str {
        if self.starts_with("?=") || self.starts_with("?!") {
            "Lookahead is not supported"
        } else if self.starts_with("?<=") || self.starts_with("?<!") {
            "Lookbehind is not supported"
        } else if self.starts_with("?<") {
            "Named groups are not supported"
        } else {
            "Inline flags or unsupported group syntax"
        }
    }

    /// The escaped unit, or `None` for a shorthand class (which cannot end a range) or an error.
    fn escape(&mut self) -> Option<u32> {
        let char = self.at(self.cursor);
        self.cursor += 1;
        let Some(char) = char else {
            self.fail("Trailing escape");
            return None;
        };
        if (unit('0')..=unit('9')).contains(&char) || char == unit('k') {
            self.fail("Backreferences are not supported");
        } else if char == unit('p') || char == unit('P') {
            self.fail("Unicode property classes are not supported");
        } else if char == unit('b') || char == unit('B') {
            self.fail("Word boundaries are not supported");
        } else if !among(char, SHORTHAND) && !among(char, ESCAPED) {
            self.fail(format!("Unsupported escape \\{}", String::from_utf16_lossy(&[char])));
        }
        (!among(char, SHORTHAND)).then_some(u32::from(char))
    }

    /// One class atom as a scalar value: an astral literal spans two units.
    fn class_atom(&mut self) -> Option<u32> {
        let char = self.at(self.cursor);
        self.cursor += 1;
        let char = char?;
        if char == unit('\\') {
            return self.escape();
        }
        if (0xd800..0xdc00).contains(&char)
            && let Some(low) = self.at(self.cursor).filter(|low| (0xdc00..0xe000).contains(low))
        {
            self.cursor += 1;
            return Some(0x10000 + ((u32::from(char) - 0xd800) << 10) + (u32::from(low) - 0xdc00));
        }
        Some(u32::from(char))
    }

    fn character_class(&mut self) {
        if is(self.at(self.cursor), '^') {
            self.cursor += 1;
        }
        let mut count = 0;
        while self.cursor < self.source.len() && !is(self.at(self.cursor), ']') && self.error.is_none() {
            let start = self.class_atom();
            count += 1;
            if is(self.at(self.cursor), '-') && !is(self.at(self.cursor + 1), ']') {
                self.cursor += 1;
                let end = self.class_atom();
                match (start, end) {
                    (Some(start), Some(end)) if start > end => self.fail("Character class range is reversed"),
                    (Some(_), Some(_)) => {}
                    _ => self.fail("Character class range requires literal endpoints"),
                }
            }
        }
        if is(self.at(self.cursor), ']') {
            self.cursor += 1;
        } else {
            self.fail("Unclosed character class");
        }
        if count == 0 {
            self.fail("Empty character class is not supported");
        }
    }

    fn quantifier(&mut self) -> Option<f64> {
        let char = self.at(self.cursor);
        self.variable = false;
        let mut max = None;
        if is(char, '?') || is(char, '*') || is(char, '+') {
            self.cursor += 1;
            max = Some(if is(char, '?') { 1.0 } else { f64::INFINITY });
            self.variable = true;
        } else if is(char, '{') {
            max = self.bounded_quantifier();
        }
        if self.variable {
            self.variable_quantifiers += 1;
            if self.variable_quantifiers > self.max_variable {
                let limit = self.max_variable;
                self.fail(format!("pattern has too many variable quantifiers (max {limit})"));
            }
        }
        if max.is_some() {
            let next = self.at(self.cursor);
            if is(next, '?') {
                self.fail("Lazy quantifiers are not supported");
            } else if is(next, '+') {
                self.fail("Possessive quantifiers are not supported");
            } else if is(next, '*') || is(next, '{') {
                self.fail("Repeated quantifier is not supported");
            }
        }
        max
    }

    /// `{n}`, `{n,}` or `{n,m}`; anything else is malformed.
    fn bounded_quantifier(&mut self) -> Option<f64> {
        let rest = &self.source[self.cursor..];
        let digits = |from: usize| rest[from..].iter().take_while(|u| (unit('0')..=unit('9')).contains(u)).count();
        let number = |from: usize, len: usize| String::from_utf16_lossy(&rest[from..from + len]).parse::<f64>().unwrap_or(f64::INFINITY);
        let min_len = digits(1);
        let parsed = if min_len == 0 {
            None
        } else if rest.get(1 + min_len) == Some(&unit('}')) {
            let min = number(1, min_len);
            Some((min, min, min_len + 2))
        } else if rest.get(1 + min_len) == Some(&unit(',')) {
            let max_len = digits(2 + min_len);
            if rest.get(2 + min_len + max_len) == Some(&unit('}')) {
                let max = if max_len == 0 { f64::INFINITY } else { number(2 + min_len, max_len) };
                Some((number(1, min_len), max, min_len + max_len + 3))
            } else {
                None
            }
        } else {
            None
        };
        let Some((min, max, len)) = parsed else {
            self.fail("Malformed bounded quantifier");
            return None;
        };
        if min > self.max_bound || (max.is_finite() && max > self.max_bound) {
            let bound = self.max_bound;
            self.fail(format!("Quantifier bounds must be <={bound}"));
        } else if min > max {
            self.fail("Quantifier minimum exceeds maximum");
        }
        self.variable = max > min;
        self.cursor += len;
        Some(max)
    }
}

/// Why `pattern` is outside the portable grammar, or `None` when every host can run it.
pub(crate) fn check_pattern_error(pattern: &str) -> Option<String> {
    let c = contract();
    let max_length =
        c.definition("check").and_then(|check| check.fields.get("pattern")).and_then(|field| field.rule.max).unwrap_or(f64::INFINITY);
    let source: Vec<u16> = pattern.encode_utf16().collect();
    if source.len() as f64 > max_length {
        return Some(format!("Pattern exceeds {max_length} characters"));
    }
    let mut parser = Parser {
        source,
        cursor: 0,
        error: None,
        variable_quantifiers: 0,
        variable: false,
        max_bound: c.limits.count("MAX_PROTOTYPE_CHECK_QUANTIFIER_BOUND") as f64,
        max_variable: c.limits.count("MAX_PROTOTYPE_CHECK_VARIABLE_QUANTIFIERS"),
    };
    parser.body(false);
    parser.error
}

#[cfg(test)]
mod tests {
    use super::check_pattern_error;

    #[test]
    fn portable_patterns_pass() {
        for pattern in ["", "[a-z]{1,8}(?:-[0-9]{2})?", "\\d{3}-\\d{4}", "(?:ab){2,3}", "^a$", "[\u{1F600}-\u{1F64F}]", "a|b", "\\.\\-"] {
            assert_eq!(check_pattern_error(pattern), None, "{pattern}");
        }
    }

    #[test]
    fn each_unportable_construct_names_itself() {
        for (pattern, message) in [
            ("a)", "Unmatched closing group"),
            ("(a", "Unclosed group"),
            ("(?<n>a)", "Named groups are not supported"),
            ("(?<!a)b", "Lookbehind is not supported"),
            ("(?i)a", "Inline flags or unsupported group syntax"),
            ("a\\", "Trailing escape"),
            ("(a)\\1", "Backreferences are not supported"),
            ("\\p{L}", "Unicode property classes are not supported"),
            ("\\n", "Unsupported escape \\n"),
            ("[\\d-z]", "Character class range requires literal endpoints"),
            ("[a", "Unclosed character class"),
            ("[]", "Empty character class is not supported"),
            ("*a", "Unexpected metacharacter or quantifier"),
            ("^*", "Anchor cannot be quantified"),
            ("a+?", "Lazy quantifiers are not supported"),
            ("a++", "Possessive quantifiers are not supported"),
            ("a{2}*", "Repeated quantifier is not supported"),
            ("a{,2}", "Malformed bounded quantifier"),
            ("a{101}", "Quantifier bounds must be <=100"),
            ("(a|b){2}", "Repeated group contains repetition or alternation"),
        ] {
            assert_eq!(check_pattern_error(pattern).as_deref(), Some(message), "{pattern}");
        }
    }
}
