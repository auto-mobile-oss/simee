//! Core Data stores read by their own names (#2518). A store's tables and columns are the model's
//! names in capitals behind a `Z` (`ZBOOKENTRY.ZPUBLISHEDAT`), dates count from 2001 and every
//! entity of one inheritance tree shares a table. The model that says so is in the store itself:
//! `Z_MODELCACHE` holds it as Core Data compiled it, a raw deflate stream of a keyed archive of an
//! `NSManagedObjectModel`. So the app's `.momd` isn't needed, and a SwiftData store, which Core Data
//! writes, reads the same way.
//!
//! [`Model::read`] reads that, [`Store::new`] lays it over the tables the database really has, and
//! [`Store::sql`] puts each entity a statement names in front of it as a common table expression with
//! the attributes' names, so `SELECT title FROM BookEntry` runs on SQLite as it is.
//!
//! Two entities of one tree that each declare an attribute of the same name get numbered columns
//! (`ZNOTE`, `ZNOTE1`), and nothing in the store says whose is whose: such an attribute is left out
//! and named in [`Entity::ambiguous`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use sim_core::plist::binary::{self, Plist};

/// The most a model may inflate to: Photos', one of the largest, is under 2 MiB.
const MAX_MODEL: u64 = 64 << 20;

/// Seconds from 1970 to 2001-01-01, where Core Data's dates count from.
const REFERENCE_DATE: i64 = 978_307_200;

/// The table and the column that hold a store's model.
pub const MODEL_TABLE: &str = "Z_MODELCACHE";
/// The table that numbers the entities.
pub const ENTITY_TABLE: &str = "Z_PRIMARYKEY";

/// What a property is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An attribute, by its `NSAttributeType`.
    Attribute(i64),
    /// A relationship to one object of an entity: a column holding its `Z_PK`.
    ToOne(String),
    /// A relationship to many, or a fetched property: no column of this table.
    None,
}

impl Kind {
    /// The attribute's type as simee names it; `None` for a relationship.
    pub fn type_name(&self) -> Option<&'static str> {
        let Kind::Attribute(code) = self else { return None };
        Some(match code {
            100 => "int16",
            200 => "int32",
            300 => "int64",
            400 => "decimal",
            500 => "double",
            600 => "float",
            700 => "string",
            800 => "boolean",
            900 => "date",
            1000 => "binary",
            1100 => "uuid",
            1200 => "uri",
            1800 => "transformable",
            2000 => "object_id",
            2100 => "composite",
            _ => "undefined",
        })
    }

    /// The SQL that reads `column` as this type: a date as ISO 8601 text, a UUID as Swift prints it.
    fn sql(&self, column: &str) -> String {
        match self.type_name() {
            Some("date") => format!("strftime('%Y-%m-%dT%H:%M:%fZ', {column} + {REFERENCE_DATE}, 'unixepoch')"),
            Some("uuid") => {
                let part = |from: usize, len: usize| format!("substr(hex({column}), {from}, {len})");
                let text = [part(1, 8), part(9, 4), part(13, 4), part(17, 4), part(21, 12)].join(" || '-' || ");
                format!("CASE WHEN typeof({column}) = 'blob' AND length({column}) = 16 THEN {text} ELSE {column} END")
            }
            _ => column.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Described {
    name: String,
    parent: Option<String>,
    /// Its own and its ancestors' properties, by name.
    properties: BTreeMap<String, Kind>,
}

/// A store's model: its entities and their properties.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    entities: Vec<Described>,
}

/// A keyed archive's objects, followed by reference: a model is a graph with cycles (a property names
/// its entity), so it can't be unfolded into a tree.
struct Archive<'a>(&'a [Plist]);

impl<'a> Archive<'a> {
    fn at(&self, value: &'a Plist) -> Option<&'a Plist> {
        let value = match value.as_uid() {
            Some(uid) => self.0.get(usize::try_from(uid).ok()?)?,
            None => value,
        };
        (value.as_str() != Some("$null")).then_some(value)
    }

    fn get(&self, object: &'a Plist, key: &str) -> Option<&'a Plist> {
        self.at(object.get(key)?)
    }

    fn text(&self, object: &'a Plist, key: &str) -> Option<&'a str> {
        self.get(object, key)?.as_str()
    }

    fn class(&self, object: &'a Plist) -> &'a str {
        self.get(object, "$class").and_then(|c| c.get("$classname")).and_then(Plist::as_str).unwrap_or_default()
    }

    fn list(&self, object: &'a Plist) -> &'a [Plist] {
        self.get(object, "NS.objects").and_then(Plist::as_array).unwrap_or_default()
    }

    /// A dictionary's text keys and their values, as `NSDictionary` archives them or as Core Data's own
    /// known-keys dictionary does (the keys in a mapping other dictionaries share).
    fn dictionary(&self, object: &'a Plist) -> Vec<(&'a str, &'a Plist)> {
        let (keys, values) = match self.get(object, "searchMapping") {
            Some(mapping) => (
                self.get(mapping, "keys").map(|k| self.list(k)).unwrap_or_default(),
                self.get(object, "values").map(|v| self.list(v)).unwrap_or_default(),
            ),
            None => (self.get(object, "NS.keys").and_then(Plist::as_array).unwrap_or_default(), self.list(object)),
        };
        keys.iter().zip(values).filter_map(|(k, v)| Some((self.at(k)?.as_str()?, self.at(v)?))).collect()
    }

    fn kind(&self, property: &'a Plist) -> Kind {
        // An inherited property is a stand-in for the ancestor's.
        let property = self.get(property, "NSUnderlyingProperty").unwrap_or(property);
        if let Some(Plist::Int(code)) = property.get("NSAttributeType") {
            return Kind::Attribute(*code);
        }
        if self.class(property) == "NSRelationshipDescription"
            && property.get("NSMaxCount") == Some(&Plist::Int(1))
            && let Some(entity) = self.text(property, "_NSDestinationEntityName")
        {
            return Kind::ToOne(entity.to_owned());
        }
        Kind::None
    }
}

impl Model {
    /// The model in `Z_MODELCACHE.Z_CONTENT`.
    pub fn read(content: &[u8]) -> Result<Model, String> {
        let mut bytes = Vec::new();
        flate2::read::DeflateDecoder::new(content)
            .take(MAX_MODEL + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("the store's model doesn't inflate: {e}"))?;
        if bytes.len() as u64 > MAX_MODEL {
            return Err("the store's model is too large to read".into());
        }
        let archive = binary::read(&bytes).map_err(|e| format!("the store's model isn't a property list: {e}"))?;
        Model::from_archive(&archive).ok_or_else(|| "the store's model isn't an archived NSManagedObjectModel".to_owned())
    }

    fn from_archive(plist: &Plist) -> Option<Model> {
        let archive = Archive(plist.get("$objects")?.as_array()?);
        let root = archive.get(plist.get("$top")?, "root")?;
        let entities = archive.dictionary(archive.get(root, "NSEntities")?);
        let entities = entities.into_iter().map(|(name, entity)| Described {
            name: name.to_owned(),
            parent: archive.get(entity, "NSSuperentity").and_then(|p| archive.text(p, "NSEntityName")).map(str::to_owned),
            properties: archive
                .get(entity, "NSProperties")
                .map(|p| archive.dictionary(p))
                .unwrap_or_default()
                .into_iter()
                .map(|(name, property)| (name.to_owned(), archive.kind(property)))
                .collect(),
        });
        Some(Model { entities: entities.collect() })
    }

    fn named(&self, name: &str) -> Option<&Described> {
        self.entities.iter().find(|e| e.name == name)
    }

    /// `entity` and its ancestors, the root last.
    fn line<'a>(&'a self, entity: &'a Described) -> Vec<&'a Described> {
        let mut line = vec![entity];
        while let Some(parent) = line.last().and_then(|e| e.parent.as_deref()).and_then(|p| self.named(p))
            && line.len() <= self.entities.len()
        {
            line.push(parent);
        }
        line
    }
}

/// One of an entity's attributes or to-one relationships, and the column that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub column: String,
    pub kind: Kind,
}

/// An entity, laid over the database's tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub name: String,
    pub table: String,
    /// The `Z_ENT` of its rows: its own and its descendants'.
    pub ids: Vec<i64>,
    /// Whether other entities have rows in the same table.
    shared: bool,
    pub columns: Vec<Column>,
    /// Attributes whose column can't be told from another entity's.
    pub ambiguous: Vec<String>,
}

/// A store's entities, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Store {
    pub entities: Vec<Entity>,
}

impl Store {
    /// `model` over a database that numbers its entities `ids` ([`ENTITY_TABLE`]) and has `tables`, each
    /// with its columns. An entity whose table isn't there is left out.
    pub fn new(model: &Model, ids: &[(i64, String)], tables: &[(String, Vec<String>)]) -> Store {
        // Which entities of a tree declare a property the store would name alike: (root, NAME) to
        // (declaring entity, property).
        let mut declared: BTreeMap<(&str, String), BTreeSet<(&str, &str)>> = BTreeMap::new();
        for entity in &model.entities {
            let line = model.line(entity);
            let Some(root) = line.last() else { continue };
            for (name, kind) in &entity.properties {
                if *kind == Kind::None {
                    continue;
                }
                let owner = line.iter().rfind(|e| e.properties.contains_key(name)).map_or(entity.name.as_str(), |e| e.name.as_str());
                declared.entry((root.name.as_str(), name.to_uppercase())).or_default().insert((owner, name));
            }
        }
        let mut entities = Vec::new();
        for entity in &model.entities {
            let line = model.line(entity);
            let Some(root) = line.last() else { continue };
            let table = format!("Z{}", root.name.to_uppercase());
            let Some((_, columns)) = tables.iter().find(|(name, _)| *name == table) else { continue };
            let mut out =
                Entity { name: entity.name.clone(), table, ids: Vec::new(), shared: false, columns: Vec::new(), ambiguous: Vec::new() };
            for (id, name) in ids {
                let Some(other) = model.named(name).map(|e| model.line(e)) else { continue };
                if other.iter().any(|e| e.name == entity.name) {
                    out.ids.push(*id);
                } else if other.last().is_some_and(|e| e.name == root.name) {
                    out.shared = true;
                }
            }
            for (name, kind) in &entity.properties {
                let upper = name.to_uppercase();
                let column = format!("Z{upper}");
                if *kind == Kind::None || !columns.contains(&column) {
                    continue;
                }
                if declared.get(&(root.name.as_str(), upper)).is_some_and(|owners| owners.len() > 1) {
                    out.ambiguous.push(name.clone());
                } else {
                    out.columns.push(Column { name: name.clone(), column, kind: kind.clone() });
                }
            }
            entities.push(out);
        }
        entities.sort_by(|a, b| a.name.cmp(&b.name));
        Store { entities }
    }

    /// `sql` with every entity it names in front as a common table expression, and those entities.
    /// Only its first statement sees them.
    pub fn sql(&self, sql: &str) -> (String, Vec<&Entity>) {
        let lower = sql.to_lowercase();
        let named: Vec<&Entity> = self.entities.iter().filter(|e| names(&lower, &e.name.to_lowercase())).collect();
        if named.is_empty() {
            return (sql.to_owned(), named);
        }
        let tables = named.iter().map(|e| e.table_expression()).collect::<Vec<_>>().join(", ");
        // A statement with its own WITH goes on from ours.
        let out = match own_with(sql) {
            Some((true, rest)) => format!("WITH RECURSIVE {tables}, {rest}"),
            Some((false, rest)) => format!("WITH {tables}, {rest}"),
            None => format!("WITH {tables} {sql}"),
        };
        (out, named)
    }
}

impl Entity {
    /// `"BookEntry" AS (SELECT Z_PK, "ZTITLE" AS "title", … FROM main."ZBOOKENTRY")`.
    fn table_expression(&self) -> String {
        let mut columns = vec!["Z_PK".to_owned()];
        columns.extend(self.columns.iter().map(|c| format!("{} AS {}", c.kind.sql(&quoted(&c.column)), quoted(&c.name))));
        let mut out = format!("{} AS (SELECT {} FROM main.{}", quoted(&self.name), columns.join(", "), quoted(&self.table));
        if self.shared {
            let ids: Vec<String> = self.ids.iter().map(i64::to_string).collect();
            out.push_str(&format!(" WHERE Z_ENT IN ({})", ids.join(", ")));
        }
        out.push(')');
        out
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Whether `text` has `name` as a word of its own.
fn names(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name)
        .any(|(at, found)| !text[..at].chars().next_back().is_some_and(word) && !text[at + found.len()..].chars().next().is_some_and(word))
}

/// When the statement starts with `WITH`: whether it is recursive, and what follows.
fn own_with(sql: &str) -> Option<(bool, &str)> {
    let rest = keyword(after_comments(sql), "with")?;
    let rest = after_comments(rest);
    Some(match keyword(rest, "recursive") {
        Some(rest) => (true, rest),
        None => (false, rest),
    })
}

/// What follows `word` at the start of `sql`.
fn keyword<'a>(sql: &'a str, word: &str) -> Option<&'a str> {
    let head = sql.get(..word.len())?;
    let rest = &sql[word.len()..];
    (head.eq_ignore_ascii_case(word) && !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')).then_some(rest)
}

/// `sql` past its leading blanks and comments.
fn after_comments(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        let past = if rest.starts_with("--") {
            rest.find('\n').map(|end| end + 1)
        } else if rest.starts_with("/*") {
            rest.find("*/").map(|end| end + 2)
        } else {
            return rest;
        };
        let Some(past) = past else { return rest };
        rest = rest[past..].trim_start();
    }
}

/// `Z_MODELCACHE.Z_CONTENT` as iOS 27.2 wrote it for a model of two entities, `Author {fullName, books}`
/// and `BookEntry {title, publishedAt, isRead, writtenBy}`.
#[cfg(any(test, feature = "testing"))]
pub const LIBRARY_MODEL: &[u8] = include_bytes!("../testdata/core_data/library.modelcache");

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn tables(of: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        of.iter().map(|(t, c)| ((*t).to_owned(), c.iter().map(|c| (*c).to_owned()).collect())).collect()
    }

    fn library() -> Store {
        Store::new(
            &Model::read(LIBRARY_MODEL).unwrap(),
            &[(1, "Author".into()), (2, "BookEntry".into())],
            &tables(&[
                ("ZAUTHOR", &["Z_PK", "Z_ENT", "Z_OPT", "ZFULLNAME"]),
                ("ZBOOKENTRY", &["Z_PK", "Z_ENT", "Z_OPT", "ZISREAD", "ZWRITTENBY", "ZPUBLISHEDAT", "ZTITLE"]),
            ]),
        )
    }

    fn described(name: &str, parent: Option<&str>, properties: &[(&str, Kind)]) -> Described {
        Described {
            name: name.into(),
            parent: parent.map(str::to_owned),
            properties: properties.iter().map(|(n, k)| ((*n).to_owned(), k.clone())).collect(),
        }
    }

    #[test]
    fn a_stores_own_model_names_its_columns() {
        let store = library();
        let names: Vec<_> = store.entities.iter().map(|e| (e.name.as_str(), e.table.as_str())).collect();
        assert_eq!(names, [("Author", "ZAUTHOR"), ("BookEntry", "ZBOOKENTRY")]);
        let book = &store.entities[1];
        let columns: Vec<_> = book.columns.iter().map(|c| (c.name.as_str(), c.column.as_str(), c.kind.type_name())).collect();
        assert_eq!(
            columns,
            [
                ("isRead", "ZISREAD", Some("boolean")),
                ("publishedAt", "ZPUBLISHEDAT", Some("date")),
                ("title", "ZTITLE", Some("string")),
                ("writtenBy", "ZWRITTENBY", None),
            ]
        );
        assert_eq!(book.columns[3].kind, Kind::ToOne("Author".into()));
        assert_eq!(store.entities[0].columns.len(), 1, "a to-many relationship has no column here");
    }

    #[test]
    fn a_statement_gets_the_entities_it_names() {
        let store = library();
        let (sql, named) = store.sql("SELECT fullName FROM author");
        assert_eq!(sql, r#"WITH "Author" AS (SELECT Z_PK, "ZFULLNAME" AS "fullName" FROM main."ZAUTHOR") SELECT fullName FROM author"#);
        assert_eq!(named.len(), 1);
        let (sql, named) = store.sql("SELECT ZTITLE FROM ZBOOKENTRY");
        assert_eq!((sql.as_str(), named.len()), ("SELECT ZTITLE FROM ZBOOKENTRY", 0), "the raw names still work");
        let (sql, _) = store.sql("/* a */ with -- b\n x AS (SELECT 1) SELECT * FROM x, BookEntry");
        assert!(sql.starts_with("WITH \"BookEntry\" AS (") && sql.ends_with("), x AS (SELECT 1) SELECT * FROM x, BookEntry"), "{sql}");
        let (sql, _) = store.sql("WITH RECURSIVE n(i) AS (SELECT 1) SELECT * FROM Author");
        assert!(sql.starts_with("WITH RECURSIVE \"Author\" AS ("), "{sql}");
        assert_eq!(own_with("without x"), None);
        assert_eq!(own_with("-- only a comment"), None);
    }

    #[test]
    fn dates_and_uuids_read_as_text() {
        assert_eq!(Kind::Attribute(900).sql("d"), "strftime('%Y-%m-%dT%H:%M:%fZ', d + 978307200, 'unixepoch')");
        assert!(Kind::Attribute(1100).sql("u").starts_with("CASE WHEN typeof(u) = 'blob' AND length(u) = 16 THEN substr(hex(u), 1, 8)"));
        assert_eq!(Kind::Attribute(700).sql("s"), "s");
    }

    #[test]
    fn a_tree_shares_a_table_and_same_named_attributes_are_left_out() {
        let text = || Kind::Attribute(700);
        let model = Model {
            entities: vec![
                described("Media", None, &[("title", text())]),
                described("Song", Some("Media"), &[("title", text()), ("note", text()), ("bars", Kind::Attribute(100))]),
                described("Film", Some("Media"), &[("title", text()), ("note", text())]),
                described("Gone", None, &[("x", text())]),
            ],
        };
        let store = Store::new(
            &model,
            &[(1, "Media".into()), (2, "Song".into()), (3, "Film".into()), (4, "Gone".into())],
            &tables(&[("ZMEDIA", &["Z_PK", "Z_ENT", "ZTITLE", "ZNOTE", "ZNOTE1", "ZBARS"])]),
        );
        assert_eq!(store.entities.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Film", "Media", "Song"], "Gone has no table");
        let song = &store.entities[2];
        assert_eq!((song.table.as_str(), song.ids.as_slice()), ("ZMEDIA", [2].as_slice()));
        assert_eq!(song.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["bars", "title"]);
        assert_eq!(song.ambiguous, ["note"]);
        assert!(song.table_expression().ends_with("FROM main.\"ZMEDIA\" WHERE Z_ENT IN (2))"), "{}", song.table_expression());
        assert_eq!(store.entities[1].ids, [1, 2, 3], "a parent's rows are its children's too");
        assert!(!store.entities[1].table_expression().contains("WHERE"));
    }

    #[test]
    fn what_isnt_a_model_is_refused() {
        assert!(Model::read(b"\xff\xff\xff").unwrap_err().contains("inflate"));
        let deflated = |bytes: &[u8]| {
            let mut out = Vec::new();
            flate2::read::DeflateEncoder::new(bytes, flate2::Compression::fast()).read_to_end(&mut out).unwrap();
            out
        };
        assert!(Model::read(&deflated(b"hello")).unwrap_err().contains("property list"));
        let other = binary::write(&Plist::Dict(vec![("$objects".into(), Plist::Array(Vec::new()))])).unwrap();
        assert!(Model::read(&deflated(&other)).unwrap_err().contains("NSManagedObjectModel"));
    }

    #[test]
    fn a_model_whose_entities_inherit_in_a_circle_ends() {
        let model = Model { entities: vec![described("A", Some("B"), &[]), described("B", Some("A"), &[])] };
        assert!(Store::new(&model, &[(1, "A".into())], &tables(&[("ZA", &["Z_PK"])])).entities.len() <= 2);
    }
}
