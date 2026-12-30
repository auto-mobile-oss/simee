//! The tables of an Instruments recording a query reads: `time-profile` (a sample's call stack),
//! `potential-hangs` (the main thread's stalls) and `swiftui-updates` (one view body evaluation a
//! row), as `xctrace export` writes them. [`crate::xctrace::tables`] keeps a cell's own text only;
//! a call stack is nested `<frame>` elements, so these read the tree themselves, resolving the
//! `ref`s the export uses to avoid writing the same element twice.

use std::collections::HashMap;
use std::sync::Arc;

use roxmltree::{Document, Node};

use crate::xctrace::Table;

pub const TIME_PROFILE: &str = "time-profile";
pub const POTENTIAL_HANGS: &str = "potential-hangs";

/// One `time-profile` row: a sample of a thread's stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Nanoseconds from the recording's start.
    pub ts: u64,
    /// The time the sample stands for, in nanoseconds (the export's weight; 1 ms if it has none).
    pub weight: u64,
    pub tid: u32,
    /// Function names, root first.
    pub stack: Vec<Arc<str>>,
}

/// One `potential-hangs` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hang {
    pub start: u64,
    pub duration: u64,
    /// `Hang` or `Microhang`, as Instruments classifies it.
    pub kind: String,
}

/// One row a flat table gives: when, how long, and what ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub start: u64,
    pub duration: u64,
    pub name: Arc<str>,
}

fn export(xml: &str) -> Result<Document<'_>, String> {
    let doc = Document::parse(xml).map_err(|e| format!("not an xctrace export: {e}"))?;
    if doc.root_element().tag_name().name() != "trace-query-result" {
        return Err(format!("not an xctrace export: the root element is <{}>", doc.root_element().tag_name().name()));
    }
    Ok(doc)
}

type Ids<'a, 'input> = HashMap<&'a str, Node<'a, 'input>>;

fn ids<'a, 'input>(doc: &'a Document<'input>) -> Ids<'a, 'input> {
    doc.descendants().filter_map(|n| n.attribute("id").map(|id| (id, n))).collect()
}

/// The element `node` stands for: itself, or the one its `ref` names.
fn resolve<'a, 'input>(ids: &Ids<'a, 'input>, node: Node<'a, 'input>) -> Node<'a, 'input> {
    node.attribute("ref").and_then(|r| ids.get(r).copied()).unwrap_or(node)
}

fn text(node: Node<'_, '_>) -> String {
    node.children().filter(Node::is_text).filter_map(|t| t.text()).collect::<String>().trim().to_owned()
}

fn child<'a, 'input>(ids: &Ids<'a, 'input>, row: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    row.children().find(|n| n.has_tag_name(tag)).map(|n| resolve(ids, n))
}

fn number(node: Option<Node<'_, '_>>) -> Option<u64> {
    node.and_then(|n| text(n).parse().ok())
}

/// The `time-profile` rows of an export, in file order. A row with no stack or no time is left out.
pub fn time_profile(xml: &str) -> Result<Vec<Sample>, String> {
    let doc = export(xml)?;
    let ids = ids(&doc);
    let mut out = Vec::new();
    for row in doc.descendants().filter(|n| n.has_tag_name("row")) {
        let (Some(ts), Some(stack)) = (number(child(&ids, row, "sample-time")), child(&ids, row, "backtrace")) else { continue };
        // Instruments lists the innermost frame first.
        let mut frames: Vec<Arc<str>> = stack
            .children()
            .filter(|n| n.has_tag_name("frame"))
            .map(|f| resolve(&ids, f))
            .map(|f| Arc::from(f.attribute("name").or_else(|| f.attribute("addr")).unwrap_or("?")))
            .collect();
        if frames.is_empty() {
            continue;
        }
        frames.reverse();
        let weight = number(child(&ids, row, "weight")).unwrap_or(1_000_000);
        let tid = child(&ids, row, "thread").and_then(|t| number(child(&ids, t, "tid"))).unwrap_or(0) as u32;
        out.push(Sample { ts, weight, tid, stack: frames });
    }
    Ok(out)
}

/// The `potential-hangs` rows of an export. A cell's element is named by its engineering type
/// (`start-time`, `duration`, `string`), so the hang's kind is found by its column's mnemonic
/// (`hang-type`), the others by mnemonic or, failing that, by element name.
pub fn potential_hangs(xml: &str) -> Result<Vec<Hang>, String> {
    let doc = export(xml)?;
    let ids = ids(&doc);
    let mut out = Vec::new();
    for table in doc.descendants().filter(|n| n.has_tag_name("node")) {
        let Some(schema) = table.children().find(|n| n.has_tag_name("schema")) else { continue };
        if schema.attribute("name") != Some(POTENTIAL_HANGS) {
            continue;
        }
        let mnemonics: Vec<String> = schema
            .children()
            .filter(|n| n.has_tag_name("col"))
            .map(|c| c.children().find(|n| n.has_tag_name("mnemonic")).map(text).unwrap_or_default())
            .collect();
        let at = |name: &str| mnemonics.iter().position(|m| m == name);
        for row in table.children().filter(|n| n.has_tag_name("row")) {
            let cells: Vec<Node<'_, '_>> = row.children().filter(Node::is_element).map(|c| resolve(&ids, c)).collect();
            let by_column = |name: &str, tag: &str| {
                at(name).and_then(|i| cells.get(i).copied()).or_else(|| cells.iter().copied().find(|c| c.has_tag_name(tag)))
            };
            let (Some(start), Some(duration)) = (number(by_column("start", "start-time")), number(by_column("duration", "duration")))
            else {
                continue;
            };
            let kind = at("hang-type")
                .and_then(|i| cells.get(i))
                .map(|n| n.attribute("fmt").map_or_else(|| text(*n), str::to_owned))
                .unwrap_or_default();
            out.push(Hang { start, duration, kind });
        }
    }
    Ok(out)
}

/// The view body evaluations of a `swiftui-updates` table: its `start`, `duration` and `view-name`
/// (or, for a view made before the recording, its `description`).
pub fn swiftui_updates(table: &Table) -> Vec<Update> {
    let col = |name: &str| table.columns.iter().position(|c| c == name);
    let (Some(start), Some(duration)) = (col("start"), col("duration")) else { return Vec::new() };
    let (view, description) = (col("view-name"), col("description"));
    fn cell(row: &[crate::xctrace::Cell], i: Option<usize>) -> Option<&crate::xctrace::Cell> {
        i.and_then(|i| row.get(i)).filter(|c| !c.is_missing())
    }
    table
        .rows
        .iter()
        .filter_map(|row| {
            let n = |i: usize| row.get(i).and_then(|c| c.text.trim().parse::<u64>().ok());
            let name = [cell(row, view), cell(row, description)]
                .into_iter()
                .flatten()
                .map(|c| if c.fmt.is_empty() { c.text.as_str() } else { c.fmt.as_str() })
                .find(|t| !t.is_empty() && !t.starts_with('['))?;
            Some(Update { start: n(start)?, duration: n(duration)?, name: Arc::from(name) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const PROFILE: &str = include_str!("../testdata/xctrace-time-profile-synthetic.xml");

    #[test]
    fn a_time_profile_row_is_a_root_first_stack_with_its_weight_and_thread() {
        let rows = time_profile(PROFILE).expect("table");
        assert_eq!(rows.len(), 4, "the row with no backtrace is left out");
        let first = &rows[0];
        assert_eq!((first.ts, first.weight, first.tid), (1_000_000, 1_000_000, 1));
        let names: Vec<&str> = first.stack.iter().map(|s| &**s).collect();
        assert_eq!(names, ["start", "UIApplicationMain", "-[Parser parse]"]);
    }

    #[test]
    fn a_ref_to_an_earlier_backtrace_or_frame_reads_as_the_element_it_names() {
        let rows = time_profile(PROFILE).expect("table");
        // The second row's backtrace is a `ref` to the first row's; the third shares two frames.
        assert_eq!(rows[1].stack, rows[0].stack);
        assert_eq!(rows[1].weight, 2_000_000);
        let names: Vec<&str> = rows[2].stack.iter().map(|s| &**s).collect();
        assert_eq!(names, ["start", "UIApplicationMain", "-[Renderer draw]"]);
    }

    #[test]
    fn potential_hangs_keep_their_start_duration_and_kind() {
        let hangs = potential_hangs(PROFILE).expect("table");
        assert_eq!(hangs, [Hang { start: 1_000_000, duration: 400_000_000, kind: "Hang".into() }]);
    }

    #[test]
    fn something_that_is_not_an_export_is_an_error() {
        assert!(time_profile("<a/>").expect_err("root").contains("root element"));
        assert!(potential_hangs("not xml").expect_err("xml").contains("not an xctrace export"));
    }

    #[test]
    fn swiftui_updates_read_from_the_captured_table() {
        let xml = include_str!("../testdata/xctrace-swiftui-updates-xcode27.2.xml");
        let table = crate::xctrace::table(xml, "swiftui-updates").expect("table");
        let updates = swiftui_updates(&table);
        assert!(!updates.is_empty());
        assert!(updates.iter().all(|u| !u.name.is_empty()));
    }
}
