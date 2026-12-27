//! The part of the prototype contract the model generator reads: `definitions`, as a rule tree in
//! file order. The generated files follow that order, and `serde_json` keeps it only through a
//! feature that every crate of the build would then get, so this is a small JSON reader of its own.

/// A JSON value with its members in file order. A number or a boolean keeps only what the rules need.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut reader = Reader { text, at: 0 };
        let value = reader.value()?;
        match reader.peek() {
            None => Ok(value),
            Some(_) => Err(reader.error("expected the end of the file")),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn items(&self) -> Option<&[Json]> {
        if let Json::Array(items) = self { Some(items) } else { None }
    }

    pub fn text(&self) -> Option<&str> {
        if let Json::String(text) = self { Some(text) } else { None }
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn error(&self, what: &str) -> String {
        let line = self.text.as_bytes()[..self.at].iter().filter(|b| **b == b'\n').count() + 1;
        format!("line {line}: {what}")
    }

    /// The next byte that isn't white space, left in place.
    fn peek(&mut self) -> Option<u8> {
        let rest = &self.text.as_bytes()[self.at..];
        self.at += rest.iter().take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')).count();
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.eat(byte) { Ok(()) } else { Err(self.error(&format!("expected `{}`", byte as char))) }
    }

    fn value(&mut self) -> Result<Json, String> {
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::String(self.string()?)),
            _ => self.word(),
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut members: Vec<(String, Json)> = Vec::new();
        if self.eat(b'}') {
            return Ok(Json::Object(members));
        }
        loop {
            self.peek();
            let name = self.string()?;
            if members.iter().any(|(seen, _)| *seen == name) {
                return Err(self.error(&format!("`{name}` appears twice")));
            }
            self.expect(b':')?;
            members.push((name, self.value()?));
            if !self.eat(b',') {
                self.expect(b'}')?;
                return Ok(Json::Object(members));
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        if self.eat(b']') {
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            if !self.eat(b',') {
                self.expect(b']')?;
                return Ok(Json::Array(items));
            }
        }
    }

    /// `true`, `false`, `null` or a number.
    fn word(&mut self) -> Result<Json, String> {
        let rest = &self.text[self.at..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c))).unwrap_or(rest.len());
        let value = match &rest[..end] {
            "true" => Json::Bool(true),
            "false" => Json::Bool(false),
            "null" => Json::Null,
            word if word.starts_with(|c: char| c == '-' || c.is_ascii_digit()) && word.parse::<f64>().is_ok() => Json::Number,
            _ => return Err(self.error("expected a value")),
        };
        self.at += end;
        Ok(value)
    }

    fn string(&mut self) -> Result<String, String> {
        if self.text.as_bytes().get(self.at) != Some(&b'"') {
            return Err(self.error("expected a string"));
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.at..];
            let Some(end) = rest.find(|c: char| c == '"' || c == '\\' || c < ' ') else {
                return Err(self.error("a string has no end"));
            };
            out.push_str(&rest[..end]);
            self.at += end + 1;
            match rest.as_bytes()[end] {
                b'"' => return Ok(out),
                b'\\' => out.push(self.escape()?),
                _ => {
                    self.at -= 1;
                    return Err(self.error("a control character in a string"));
                }
            }
        }
    }

    /// What follows a backslash.
    fn escape(&mut self) -> Result<char, String> {
        let byte = self.text.as_bytes().get(self.at).copied();
        let plain = match byte {
            Some(b @ (b'"' | b'\\' | b'/')) => b as char,
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                self.at += 1;
                let first = self.hex4()?;
                let mut units = vec![first];
                if (0xd800..0xdc00).contains(&first) && self.text[self.at..].starts_with("\\u") {
                    self.at += 2;
                    units.push(self.hex4()?);
                }
                return match String::from_utf16(&units).ok().and_then(|s| s.chars().next()) {
                    Some(c) => Ok(c),
                    None => Err(self.error("a \\u escape that is half a character")),
                };
            }
            _ => return Err(self.error("an unknown escape")),
        };
        self.at += 1;
        Ok(plain)
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let digits = self.text.get(self.at..self.at + 4).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()));
        let unit = digits.and_then(|d| u16::from_str_radix(d, 16).ok()).ok_or_else(|| self.error("expected four hex digits"))?;
        self.at += 4;
        Ok(unit)
    }
}

/// One contract rule: the members that decide a model's shape. The rest (limits, patterns, which
/// fields exclude each other) is the validators' business.
#[derive(Clone, Debug)]
pub struct Rule {
    pub kind: String,
    /// A `ref`'s target.
    pub name: Option<String>,
    pub integer: bool,
    pub item: Option<Box<Rule>>,
    pub fields: Vec<(String, Field)>,
    pub variants: Vec<(String, Rule)>,
    /// An `enum`'s values; `None` for one that isn't a string.
    pub values: Option<Vec<Option<String>>>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub rule: Rule,
    pub optional: bool,
}

pub type Definitions = Vec<(String, Rule)>;

/// Reads the contract's `definitions`; an error names the definition it is in.
pub fn definitions(contract: &str) -> Result<Definitions, String> {
    let contract = Json::parse(contract)?;
    members(&contract, "definitions", "the contract")?
        .ok_or("the contract has no `definitions`")?
        .iter()
        .map(|(name, rule)| Ok((name.clone(), Rule::read(rule, name)?)))
        .collect()
}

/// The object under `key`, `None` when absent.
fn members<'a>(value: &'a Json, key: &str, path: &str) -> Result<Option<&'a [(String, Json)]>, String> {
    match value.get(key) {
        None => Ok(None),
        Some(Json::Object(members)) => Ok(Some(members)),
        Some(_) => Err(format!("Definition {path}: `{key}` is not an object")),
    }
}

impl Rule {
    fn read(json: &Json, path: &str) -> Result<Rule, String> {
        let kind = json.get("kind").and_then(Json::text).ok_or_else(|| format!("Definition {path}: a rule without a kind"))?;
        let field = |(name, field): &(String, Json)| {
            let path = format!("{path}.{name}");
            let rule = field.get("rule").ok_or_else(|| format!("Definition {path}: a field without a rule"))?;
            let optional = field.get("optional") == Some(&Json::Bool(true));
            Ok((name.clone(), Field { rule: Rule::read(rule, &path)?, optional }))
        };
        let variant = |(name, rule): &(String, Json)| Ok((name.clone(), Rule::read(rule, &format!("{path}.{name}"))?));
        Ok(Rule {
            kind: kind.to_owned(),
            name: json.get("name").and_then(Json::text).map(str::to_owned),
            integer: json.get("integer") == Some(&Json::Bool(true)),
            item: json.get("item").map(|item| Rule::read(item, path).map(Box::new)).transpose()?,
            fields: members(json, "fields", path)?.unwrap_or_default().iter().map(field).collect::<Result<_, String>>()?,
            variants: members(json, "variants", path)?.unwrap_or_default().iter().map(variant).collect::<Result<_, String>>()?,
            values: match json.get("values") {
                Some(Json::Array(values)) => Some(values.iter().map(|v| v.text().map(str::to_owned)).collect()),
                _ => None,
            },
        })
    }

    /// An `enum` whose every value is a string.
    pub fn is_string_enum(&self) -> bool {
        self.kind == "enum" && self.values.as_ref().is_some_and(|values| values.iter().all(Option::is_some))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn members_keep_file_order_whatever_the_line_endings() {
        let json = Json::parse("{\r\n  \"z\": [1, -2.5e3, true, null],\r\n  \"a\": {\"b\": \"c\"}\r\n}\r\n").unwrap();
        let Json::Object(members) = &json else { panic!("{json:?}") };
        assert_eq!(members[0], ("z".to_owned(), Json::Array(vec![Json::Number, Json::Number, Json::Bool(true), Json::Null])));
        assert_eq!(members[1].0, "a");
        assert_eq!(json.get("a").and_then(|a| a.get("b")).and_then(Json::text), Some("c"));
        assert_eq!(Json::parse("[{}, []]"), Ok(Json::Array(vec![Json::Object(vec![]), Json::Array(vec![])])));
    }

    #[test]
    fn strings_decode_escapes() {
        let text = |json: &str| Json::parse(json).map(|v| v.text().map(str::to_owned).unwrap());
        assert_eq!(text(r#""a\"\\\/\n\t\u00e9 – \ud83d\ude00""#), Ok("a\"\\/\n\té – 😀".to_owned()));
        for bad in [r#""\x""#, r#""\u12""#, r#""\ud83d""#, "\"a\nb\"", "\"open"] {
            assert!(text(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_syntax_error_names_its_line() {
        assert_eq!(Json::parse("{\n\"a\": 1,\n}"), Err("line 3: expected a string".to_owned()));
        assert_eq!(Json::parse("{\"a\": 1, \"a\": 2}"), Err("line 1: `a` appears twice".to_owned()));
        assert_eq!(Json::parse("[1] 2"), Err("line 1: expected the end of the file".to_owned()));
        for bad in ["", "[1", "[1 2]", "{\"a\" 1}", "nope", "1.2.3", "inf"] {
            assert!(Json::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_malformed_rule_names_its_definition() {
        let read = |rule: &str| definitions(&format!("{{\"definitions\": {{\"point\": {rule}}}}}")).map(|_| ());
        assert_eq!(read(r#"{"fields": {}}"#), Err("Definition point: a rule without a kind".to_owned()));
        assert_eq!(read(r#"{"kind": "object", "fields": {"x": {}}}"#), Err("Definition point.x: a field without a rule".to_owned()));
        assert_eq!(read(r#"{"kind": "object", "fields": []}"#), Err("Definition point: `fields` is not an object".to_owned()));
        assert!(definitions("{}").is_err());
    }
}
