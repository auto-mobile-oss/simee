//! Generated blocks in hand-written docs: the text between `<!-- generated:NAME -->` and
//! `<!-- /generated -->` is what a generator prints, never edited by hand (#1764). A test renders
//! each block and compares; `SIMEE_BLESS=1` rewrites it instead. Pure text: the caller reads and
//! writes the file.

const END: &str = "<!-- /generated -->";

fn start(name: &str) -> String {
    format!("<!-- generated:{name} -->")
}

/// `doc` with the block `name` holding `body`. The marker lines stay, the lines between them are
/// replaced. An error says what is missing from `doc`.
pub fn splice(doc: &str, name: &str, body: &str) -> Result<String, String> {
    let open = start(name);
    let from = doc.find(&open).ok_or_else(|| format!("no `{open}` marker"))?;
    let body_at = from + open.len();
    let to = doc[body_at..].find(END).map(|i| body_at + i).ok_or_else(|| format!("`{open}` has no `{END}` after it"))?;
    let mut body = body.trim_end_matches('\n').to_owned();
    body.insert(0, '\n');
    body.push('\n');
    Ok(format!("{}{body}{}", &doc[..body_at], &doc[to..]))
}

/// What `doc` holds in the block `name`, without its marker lines.
pub fn block<'a>(doc: &'a str, name: &str) -> Option<&'a str> {
    let open = start(name);
    let at = doc.find(&open)? + open.len();
    let to = doc[at..].find(END)? + at;
    Some(doc[at..to].trim_matches('\n'))
}

/// The same table cell in markdown: pipes escaped.
pub fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splice_replaces_only_the_lines_between_the_markers() {
        let doc = "intro\n<!-- generated:x -->\nold\nlines\n<!-- /generated -->\noutro\n";
        let out = splice(doc, "x", "new\n").expect("splice");
        assert_eq!(out, "intro\n<!-- generated:x -->\nnew\n<!-- /generated -->\noutro\n");
        assert_eq!(splice(&out, "x", "new").expect("again"), out, "splicing is idempotent");
        assert_eq!(block(&out, "x"), Some("new"));
    }

    #[test]
    fn a_second_block_is_left_alone() {
        let doc = "<!-- generated:a -->\n1\n<!-- /generated -->\n<!-- generated:b -->\n2\n<!-- /generated -->\n";
        let out = splice(doc, "b", "3").expect("splice");
        assert_eq!(block(&out, "a"), Some("1"));
        assert_eq!(block(&out, "b"), Some("3"));
    }

    #[test]
    fn missing_markers_are_named() {
        assert!(splice("none", "x", "").expect_err("no start").contains("generated:x"));
        assert!(splice("<!-- generated:x -->\n", "x", "").expect_err("no end").contains("/generated"));
    }

    #[test]
    fn cells_escape_pipes() {
        assert_eq!(cell("a|b"), "a\\|b");
    }
}
