//! `cargo xtask prototype-models [--check]`: the Kotlin and Swift prototype models that `ondevice/`
//! commits, written from the prototype contract. The contract's validators own what a value may be;
//! these are only the shapes the on-device code decodes into. The lists of what each renderer
//! advertises are written with them (`capabilities.rs`).
//!
//! A port of AutoMobile's `scripts/prototype/generate-prototype-spec-models.ts` (#4056).

mod capabilities;
mod contract;
mod node_action;
mod render;
mod selection;
#[cfg(test)]
mod tests;
mod unions;

use std::collections::BTreeSet;
use std::path::Path;

use crate::Failure;
use contract::Definitions;
use render::Context;
use selection::{Language, MODELS, Selection, TYPE_REFS, TypedEntries};

pub const USAGE: &str = "       cargo xtask prototype-models [--check]\n  \
     prototype-models rewrite the Kotlin and Swift prototype models and capability lists under ondevice/ from the contract; --check only says which is stale";

/// The contract's real path: `ondevice/schemas/` has a link to it, which a Windows checkout may hold as a text file.
const CONTRACT: &str = "crates/sim-prototype/contract/prototype-spec-contract.json";
const KOTLIN_OUTPUT: &str =
    "ondevice/android/protocol/src/main/kotlin/dev/jasonpearson/automobile/protocol/PrototypeSpecModels.generated.kt";
const SWIFT_OUTPUT: &str = "ondevice/ios/prototype-agent/Sources/AutoMobilePrototypeAgentCore/PrototypeSpecModels.generated.swift";
const COMMAND: &str = "cargo xtask prototype-models";

/// Parses what follows `prototype-models`: nothing, or `--check`. Returns whether to only check.
pub fn parse(args: &[String]) -> Result<bool, Failure> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => Ok(false),
        ["--check"] => Ok(true),
        _ => Err(Failure::Usage(crate::usage())),
    }
}

/// The text of both generated files.
#[derive(Debug, PartialEq, Eq)]
struct Sources {
    kotlin: String,
    swift: String,
}

impl Sources {
    fn files(&self) -> [(&'static str, &str); 2] {
        [(KOTLIN_OUTPUT, &self.kotlin), (SWIFT_OUTPUT, &self.swift)]
    }

    /// The files that `read` doesn't have or that say something else, line endings aside.
    fn stale(&self, read: impl Fn(&str) -> Option<String>) -> Vec<(&'static str, &str)> {
        stale(self.files(), read)
    }
}

/// The `files` that `read` doesn't have or that say something else, line endings aside.
fn stale<'a>(
    files: impl IntoIterator<Item = (&'static str, &'a str)>,
    read: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, &'a str)> {
    let current = |path: &str, text: &str| read(path).is_some_and(|t| t.replace('\r', "") == text);
    files.into_iter().filter(|(path, text)| !current(path, text)).collect()
}

/// Renders the selected definitions, in selection order, into both languages.
fn render(definitions: &Definitions, selection: Selection<'_>, refs: TypedEntries) -> Result<Sources, String> {
    let header = [format!("// Generated from {CONTRACT}; do not edit."), format!("// Regenerate: {COMMAND}")];
    let (kotlin_imports, kotlin) = render_language(Language::Kotlin, definitions, selection, refs)?;
    let (_, swift) = render_language(Language::Swift, definitions, selection, refs)?;
    let mut preamble = vec!["package dev.jasonpearson.automobile.protocol".to_owned(), String::new()];
    preamble.extend(kotlin_imports.iter().map(|name| format!("import {name}")));
    let join = |parts: [&[String]; 3]| parts.concat().join("\n") + "\n";
    Ok(Sources { kotlin: join([&header, &preamble, &kotlin]), swift: join([&header, &[], &swift]) })
}

fn render_language(
    language: Language,
    definitions: &Definitions,
    selection: Selection<'_>,
    refs: TypedEntries,
) -> Result<(BTreeSet<String>, Vec<String>), String> {
    let kotlin_imports = BTreeSet::from(["kotlinx.serialization.Serializable".to_owned()]);
    let mut context = Context { language, definitions, selection, refs, kotlin_imports, output: Vec::new() };
    for (name, options) in selection.iter().filter(|(_, options)| options.languages.contains(&language)) {
        let Some((_, rule)) = definitions.iter().find(|(key, _)| key == name) else {
            return Err(format!("Definition {name}: not found"));
        };
        match rule.kind.as_str() {
            "object" => context.render_object(name, rule, options, &[name])?,
            "tagged" => {
                context.kotlin_imports.insert("kotlinx.serialization.SerialName".to_owned());
                context.render_union(name, rule, options)?;
            }
            kind => return Err(format!("Definition {name}: unsupported kind {kind}; expected object or tagged")),
        }
    }
    Ok((context.kotlin_imports, context.output))
}

/// What the generated files should say for this contract.
fn sources(contract: &str) -> Result<Sources, String> {
    let definitions = contract::definitions(contract).map_err(|e| format!("{CONTRACT}: {e}"))?;
    render(&definitions, MODELS, TYPE_REFS)
}

/// One line for each stale file, with the command that rewrites it.
fn report(stale: &[(&str, &str)]) -> String {
    stale.iter().map(|(path, _)| format!("{path} is stale; regenerate: {COMMAND}")).collect::<Vec<_>>().join("\n")
}

/// Rewrites the stale files, or with `check` fails with one line for each.
fn update(root: &Path, check: bool) -> Result<String, String> {
    let read = |path: &str| std::fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"));
    let sources = sources(&read(CONTRACT)?)?;
    let lists = capabilities::render(&read(capabilities::SOURCE)?)?;
    let files = sources.files().into_iter().chain(lists.iter().map(|(path, text)| (*path, text.as_str())));
    let stale = stale(files, |path| read(path).ok());
    if stale.is_empty() {
        return Ok("the prototype models are current".to_owned());
    }
    if check {
        return Err(report(&stale));
    }
    for (path, text) in &stale {
        std::fs::write(root.join(path), text).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(stale.iter().map(|(path, _)| format!("rewrote {path}")).collect::<Vec<_>>().join("\n"))
}

pub fn run(root: &Path, args: &[String]) -> Result<(), Failure> {
    match update(root, parse(args)?) {
        Ok(message) => {
            println!("{message}");
            Ok(())
        }
        Err(message) => {
            eprintln!("{message}");
            Err(Failure::Check)
        }
    }
}
