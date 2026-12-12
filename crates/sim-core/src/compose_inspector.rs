//! What simee's Compose inspector agent reports, parsed and named.
//!
//! The agent (`crates/sim-android/native/compose_inspector.c`) runs inside an Android app and
//! counts, per restartable composable, how often its restart group started and how often it
//! skipped. It writes a text report:
//!
//! ```text
//! simee-compose-inspector 1
//! status ok                          (or: status error <why>, then `end`)
//! runtime <class signatures, comma separated>
//! env full|best_effort               (best_effort: a non-debuggable app's runtime)
//! lambdas by_class|merged            (merged: composable lambdas are one node)
//! window_ns <n>                      (since the counts were zeroed)
//! events <n>                         (starts + skips seen)
//! callback_ns <n>                    (time spent in the agent's own event callback)
//! dropped <n>                        (events not counted: the table was full)
//! lambda_unresolved <n>              (lambda starts whose lambda could not be read)
//! node <fn|lambda> <starts> <skips> <line> <class signature> <method> <method signature> <file>
//! end
//! ```
//!
//! A word the agent could not fill is `-`; a line it does not know is `0`. A report without its
//! `end` line was cut short and is refused.

use std::collections::BTreeMap;

/// One composable's counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// A composable lambda (counted by its class) rather than a composable function.
    pub lambda: bool,
    /// Times its restart group started: compositions and recompositions, skipped or not.
    pub starts: u64,
    /// Times it skipped its body.
    pub skips: u64,
    /// The line of the function's first instruction; 0 when unknown.
    pub line: u32,
    /// The declaring class, as a JVM signature (`Lcom/example/MainKt;`); empty when unknown.
    pub class: String,
    /// The method (`Counter`, `Screen$lambda$3`, `invoke`); empty for a lambda known only by class.
    pub method: String,
    /// The method's JVM signature; empty when unknown.
    pub signature: String,
    /// The class's source file attribute, as the app's build left it; empty when unknown.
    pub file: String,
}

impl Node {
    /// Times the body ran: starts that did not skip.
    pub fn updates(&self) -> u64 {
        self.starts.saturating_sub(self.skips)
    }

    /// A readable name: `Counter`, `InfiniteTransition.run`, `Screen.<lambda>`.
    pub fn name(&self) -> String {
        display_name(&self.class, &self.method, self.lambda)
    }

    /// The source file, when the build kept a real one. R8 replaces the attribute with a map id
    /// (`r8-map-id-…`, `go/retraceme_…`) and D8 marks its synthetic classes; neither is a file.
    pub fn source_file(&self) -> Option<&str> {
        let f = self.file.as_str();
        let real = [".kt", ".java", ".kts"].iter().any(|ext| f.ends_with(ext)) && !f.contains('/');
        real.then_some(f)
    }

    /// The line, when there is a real source file to read it against.
    pub fn source_line(&self) -> Option<u32> {
        (self.line > 0 && self.source_file().is_some()).then_some(self.line)
    }
}

/// One process's report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The Compose runtime classes the agent hooked (`androidx.compose.runtime.ComposerImpl`).
    pub runtime: Vec<String>,
    /// The runtime gave the agent a full JVMTI environment (a debuggable app).
    pub full_env: bool,
    /// Composable lambdas are told apart by class; otherwise they are one node.
    pub lambdas_by_class: bool,
    pub window_ns: u64,
    pub events: u64,
    pub callback_ns: u64,
    pub dropped: u64,
    pub lambda_unresolved: u64,
    pub nodes: Vec<Node>,
}

const HEADER: &str = "simee-compose-inspector 1";

/// Parses one report. `Err` carries the agent's own reason for a `status error` report, or what
/// is wrong with the text.
pub fn parse(text: &str) -> Result<Report, String> {
    let mut lines = text.lines().map(str::trim_end).filter(|l| !l.is_empty());
    if lines.next() != Some(HEADER) {
        return Err(format!("not an inspector report (expected `{HEADER}`)"));
    }
    let mut report = Report::default();
    let mut status = false;
    let mut ended = false;
    for line in lines {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "status" if rest == "ok" => status = true,
            "status" => return Err(rest.strip_prefix("error ").unwrap_or(rest).to_owned()),
            "runtime" => report.runtime = rest.split(',').filter(|s| *s != "-" && !s.is_empty()).map(class_name).collect(),
            "env" => report.full_env = rest == "full",
            "lambdas" => report.lambdas_by_class = rest == "by_class",
            "window_ns" => report.window_ns = number(key, rest)?,
            "events" => report.events = number(key, rest)?,
            "callback_ns" => report.callback_ns = number(key, rest)?,
            "dropped" => report.dropped = number(key, rest)?,
            "lambda_unresolved" => report.lambda_unresolved = number(key, rest)?,
            "node" => report.nodes.push(node(rest)?),
            "end" => {
                ended = true;
                break;
            }
            // A newer agent may say more; an older host skips what it doesn't know.
            _ => {}
        }
    }
    if !status {
        return Err("the report has no status line".into());
    }
    if !ended {
        return Err("the report was cut short (no `end` line)".into());
    }
    Ok(report)
}

fn number(key: &str, text: &str) -> Result<u64, String> {
    text.parse().map_err(|_| format!("bad `{key}` value `{text}`"))
}

fn word(text: &str) -> String {
    if text == "-" { String::new() } else { text.to_owned() }
}

fn node(rest: &str) -> Result<Node, String> {
    let bad = || format!("bad node line `{rest}`");
    let f: Vec<&str> = rest.split(' ').collect();
    let [kind, starts, skips, line, class, method, signature, file] = f[..] else { return Err(bad()) };
    let lambda = match kind {
        "fn" => false,
        "lambda" => true,
        _ => return Err(bad()),
    };
    Ok(Node {
        lambda,
        starts: starts.parse().map_err(|_| bad())?,
        skips: skips.parse().map_err(|_| bad())?,
        line: line.parse().map_err(|_| bad())?,
        class: word(class),
        method: word(method),
        signature: word(signature),
        file: word(file),
    })
}

/// `Lcom/example/Foo$Bar;` as `com.example.Foo$Bar`.
pub fn class_name(signature: &str) -> String {
    signature.strip_prefix('L').and_then(|s| s.strip_suffix(';')).unwrap_or(signature).replace('/', ".")
}

/// Sums the reports of an app's processes into one: a composable that ran in two processes is one
/// node. The window is the longest; a flag is set only when every report sets it.
pub fn merge(reports: &[Report]) -> Report {
    let mut out = Report { full_env: !reports.is_empty(), lambdas_by_class: !reports.is_empty(), ..Report::default() };
    let mut nodes: BTreeMap<(bool, String, String, String), Node> = BTreeMap::new();
    for r in reports {
        for class in &r.runtime {
            if !out.runtime.contains(class) {
                out.runtime.push(class.clone());
            }
        }
        out.full_env &= r.full_env;
        out.lambdas_by_class &= r.lambdas_by_class;
        out.window_ns = out.window_ns.max(r.window_ns);
        out.events += r.events;
        out.callback_ns += r.callback_ns;
        out.dropped += r.dropped;
        out.lambda_unresolved += r.lambda_unresolved;
        for n in &r.nodes {
            let key = (n.lambda, n.class.clone(), n.method.clone(), n.signature.clone());
            match nodes.get_mut(&key) {
                Some(have) => {
                    have.starts += n.starts;
                    have.skips += n.skips;
                }
                None => drop(nodes.insert(key, n.clone())),
            }
        }
    }
    out.nodes = nodes.into_values().collect();
    out
}

/// The composer classes the agent can hook, in the order a mapping file is searched: the one
/// Compose 1.13+ composes with, the one before it, and 1.13's alternative.
const COMPOSERS: &[&str] =
    &["androidx.compose.runtime.GapComposer", "androidx.compose.runtime.ComposerImpl", "androidx.compose.runtime.LinkComposer"];

/// The Compose runtime's names in an app R8 minified: what the agent's `start` takes after its file
/// (`start,<file>,<class>,<start>,<skip>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeNames {
    /// The composer's class signature in the app, `Luo;`.
    pub class: String,
    /// `startRestartGroup(int)`'s name in the app, `U`.
    pub start: String,
    /// `skipToGroupEnd()`'s name in the app, `P`.
    pub skip: String,
}

impl RuntimeNames {
    /// The fields the agent's `start` command takes after its file, `,Luo;,U,P`. The agent splits
    /// on commas and keeps 200 and 64 bytes, so a name that can't pass that way is refused.
    pub fn agent_fields(&self) -> Result<String, String> {
        for (what, name, cap) in [("class", &self.class, 200), ("start", &self.start, 64), ("skip", &self.skip, 64)] {
            if name.is_empty() || name.len() >= cap || name.contains(|c: char| c == ',' || c == '\'' || c.is_whitespace() || c.is_control())
            {
                return Err(format!("the mapping's composer {what} name `{name}` can't be passed to the agent"));
            }
        }
        Ok(format!(",{},{},{}", self.class, self.start, self.skip))
    }
}

/// Where the agent finds the Compose runtime in an app built with `mapping`: the first composer
/// class the mapping has with both restart-group methods, under their minified names.
pub fn runtime_names(mapping: &crate::r8::Mapping) -> Result<RuntimeNames, String> {
    for class in COMPOSERS {
        let Some(obfuscated) = mapping.obfuscated_class(class) else { continue };
        let start = mapping.obfuscated_method(class, "startRestartGroup", &["int"]);
        let skip = mapping.obfuscated_method(class, "skipToGroupEnd", &[]);
        if let (Some(start), Some(skip)) = (start, skip) {
            return Ok(RuntimeNames { class: crate::r8::descriptor(obfuscated), start: start.to_owned(), skip: skip.to_owned() });
        }
    }
    Err(format!(
        "the mapping file has no Compose composer with startRestartGroup and skipToGroupEnd (looked for {}): is it this build's mapping, and is the app a Compose app?",
        COMPOSERS.iter().map(|c| c.rsplit('.').next().unwrap_or(c)).collect::<Vec<_>>().join(", ")
    ))
}

/// `report` with its names given back through the app's mapping: each node's class, method,
/// signature, file and line retraced from the minified ones (its line through the residual line
/// ranges, as R8's `retrace` does), and the runtime's classes by their source names. Nodes that
/// retrace to one composable are one node; a node the mapping doesn't know keeps its names.
pub fn retrace(report: &Report, mapping: &crate::r8::Mapping) -> Report {
    let mut out = report.clone();
    out.runtime = report.runtime.iter().map(|c| mapping.original_class(c).map_or_else(|| c.clone(), str::to_owned)).collect();
    for node in &mut out.nodes {
        let class = class_name(&node.class);
        if node.method.is_empty() {
            // A lambda known only by its class.
            if let Some(original) = mapping.original_class(&class) {
                node.file = mapping.source_file(original);
                node.class = crate::r8::descriptor(original);
            }
            continue;
        }
        let signature = (!node.signature.is_empty()).then_some(node.signature.as_str());
        // The innermost frame at the method's first line is the composable whose code is there.
        let Some(frame) = mapping.retrace(&class, &node.method, (node.line > 0).then_some(node.line), signature).into_iter().next() else {
            continue;
        };
        node.class = frame.class_signature();
        node.signature = frame.signature();
        node.method = frame.method;
        node.file = frame.file;
        node.line = frame.line.unwrap_or(0);
    }
    // `merge` of one report keeps its flags and totals and combines only the nodes.
    merge(std::slice::from_ref(&out))
}

/// The name a person reads for a composable, from its class signature and method.
///
/// - A top-level function (a `…Kt` file class): the function, `Counter`.
/// - A member: `InfiniteTransition.run`.
/// - A lambda: the function it is written in, `Screen.<lambda>`; a lambda the compiler hoisted
///   out of any function (`ComposableSingletons$MainActivityKt`) is named for its file class,
///   `MainActivityKt.<lambda>`.
///
/// Kotlin's mangling is undone: the hash an inline-class parameter adds (`BasicText-RWo7tUw`),
/// the module an `internal` function carries (`run$animation_core_release`) and synthetic
/// accessors (`access$Foo`).
pub fn display_name(class: &str, method: &str, lambda: bool) -> String {
    let class = class_name(class);
    let simple = class.rsplit('.').next().unwrap_or(&class);
    if !lambda {
        let function = function_name(method);
        return if simple.ends_with("Kt") || simple.is_empty() { function } else { format!("{}.{function}", outer_class(simple)) };
    }
    // A lambda compiled to a static method beside its function: `Screen$lambda$3`.
    if let Some((enclosing, _)) = method.split_once("$lambda$") {
        let enclosing = function_name(enclosing);
        if !enclosing.is_empty() && !enclosing.starts_with("lambda") {
            return format!("{enclosing}.<lambda>");
        }
    }
    // A lambda class: `MainKt$Screen$1$2`, `ComposableSingletons$MainKt$lambda-1$1`,
    // `Impl$$ExternalSyntheticLambda0`. The last segment that names something is where it is written.
    let named = simple.split('$').filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit())).rfind(|s| {
        !s.starts_with("lambda") && !s.starts_with("ExternalSyntheticLambda") && *s != "ComposableSingletons" && !s.starts_with("Lambda")
    });
    match named {
        Some(owner) => format!("{}.<lambda>", function_name(owner)),
        None => "<lambda>".into(),
    }
}

/// `Outer$Inner` as `Outer.Inner`, without the numbered segments of anonymous classes.
fn outer_class(simple: &str) -> String {
    simple.split('$').filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit())).collect::<Vec<_>>().join(".")
}

/// A Kotlin function's source name from its JVM name.
fn function_name(method: &str) -> String {
    let name = method.strip_prefix("access$").unwrap_or(method);
    // `internal` functions carry their module after a `$`: `run$animation_core_release`.
    let name = name.split('$').next().unwrap_or(name);
    // A function with an inline-class parameter carries a 7-character hash after `-`; inside a
    // lambda's method name the `-` became `_`.
    let hashed = |sep: char| name.rsplit_once(sep).filter(|(head, hash)| !head.is_empty() && hash.len() == 7);
    match hashed('-').or_else(|| hashed('_').filter(|(_, hash)| hash.chars().any(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))) {
        Some((head, _)) => head.to_owned(),
        None => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEBUG_1_13: &str = include_str!("../testdata/compose-inspector-sample-debug-1.13.txt");
    const DEBUG_1_8: &str = include_str!("../testdata/compose-inspector-sample-debug-1.8.txt");
    const RELEASE_R8: &str = include_str!("../testdata/compose-inspector-sample-release-r8.txt");
    const PHOTOPICKER: &str = include_str!("../testdata/compose-inspector-photopicker-api36.txt");

    fn by_name<'a>(r: &'a Report, name: &str) -> &'a Node {
        r.nodes.iter().find(|n| n.name() == name).unwrap_or_else(|| panic!("no node named {name}"))
    }

    /// The sample app's scripted interaction: 10 counter taps and 2 animation toggles recompose
    /// `Screen` 12 times; what each child does is written beside it in the sample's source.
    #[test]
    fn the_sample_apps_report_has_the_counts_its_source_predicts() {
        let r = parse(DEBUG_1_13).expect("parse");
        assert_eq!(r.runtime, ["androidx.compose.runtime.GapComposer", "androidx.compose.runtime.LinkComposer"]);
        assert!(r.full_env && r.lambdas_by_class);
        assert_eq!((r.dropped, r.lambda_unresolved), (0, 0));
        let counts = |name: &str| {
            let n = by_name(&r, name);
            (n.starts, n.skips, n.updates())
        };
        assert_eq!(counts("Screen"), (12, 0, 12));
        // The two toggles leave the count as it was: CounterLabel skips those.
        assert_eq!(counts("CounterLabel"), (12, 2, 10));
        assert_eq!(counts("StaticLabel"), (12, 12, 0));
        assert_eq!(counts("StableLabel"), (12, 12, 0));
        assert_eq!(counts("UnstableLabel"), (12, 0, 12));
        assert_eq!(counts("TapButton"), (24, 24, 0));
        assert_eq!(counts("AnimationSlot"), (12, 10, 2));
        // One recomposition per frame of the animation, and PulseBar with it.
        let pulse = by_name(&r, "Pulse");
        assert!(pulse.updates() > 100, "{pulse:?}");
        assert_eq!(by_name(&r, "PulseBar").updates(), pulse.updates());
        assert_eq!((pulse.source_file(), pulse.source_line()), (Some("MainActivity.kt"), Some(140)));
        assert_eq!(r.events, r.nodes.iter().map(|n| n.starts + n.skips).sum::<u64>());
    }

    #[test]
    fn lambdas_are_named_for_the_function_they_are_written_in() {
        let r = parse(DEBUG_1_13).expect("parse");
        let lambdas: Vec<String> = r.nodes.iter().filter(|n| n.lambda).map(Node::name).collect();
        for want in ["Item.<lambda>", "SkippableItem.<lambda>", "createContentLambda.<lambda>", "MainActivityKt.<lambda>"] {
            assert!(lambdas.iter().any(|n| n == want), "{want} not in {lambdas:?}");
        }
        // The row lambda of the sample's LazyColumn, with its place in the source.
        let rows = by_name(&r, "MainActivityKt.<lambda>");
        assert_eq!((rows.source_file(), rows.source_line()), (Some("MainActivity.kt"), Some(160)));
        // Compose 1.8 compiles the same lambdas to classes, not static methods.
        let old = parse(DEBUG_1_8).expect("parse");
        assert_eq!(old.runtime, ["androidx.compose.runtime.ComposerImpl"]);
        let old: Vec<String> = old.nodes.iter().filter(|n| n.lambda).map(Node::name).collect();
        for want in ["Item.<lambda>", "SkippableItem.<lambda>", "createContentLambda.<lambda>", "subcompose.<lambda>"] {
            assert!(old.iter().any(|n| n == want), "{want} not in {old:?}");
        }
    }

    #[test]
    fn names_undo_kotlins_mangling() {
        let name = |class: &str, method: &str, lambda: bool| display_name(class, method, lambda);
        assert_eq!(name("Ldev/simee/composesample/MainActivityKt;", "Counter", false), "Counter");
        assert_eq!(name("Landroidx/compose/foundation/text/BasicTextKt;", "BasicText-RWo7tUw", false), "BasicText");
        assert_eq!(
            name("Landroidx/compose/animation/core/InfiniteTransition;", "run$animation_core_release", false),
            "InfiniteTransition.run"
        );
        assert_eq!(
            name("Landroidx/compose/material3/BottomSheetScaffoldKt;", "access$StandardBottomSheet-w7I5h1o", false),
            "StandardBottomSheet"
        );
        assert_eq!(name("Lcom/example/Outer$Inner;", "Content", false), "Outer.Inner.Content");
        assert_eq!(name("Ldev/simee/composesample/MainActivityKt;", "Screen$lambda$3", true), "Screen.<lambda>");
        assert_eq!(
            name("Landroidx/compose/foundation/lazy/layout/LazyLayoutItemContentFactoryKt;", "SkippableItem_JVlU9Rs$lambda$0", true),
            "SkippableItem.<lambda>"
        );
        // A snake_case function is not a hash.
        assert_eq!(name("Lcom/example/MainKt;", "my_content$lambda$0", true), "my_content.<lambda>");
        assert_eq!(name("Lcom/example/MainKt$Screen$1$2;", "invoke", true), "Screen.<lambda>");
        assert_eq!(
            name("Landroidx/compose/material3/ComposableSingletons$BottomSheetScaffoldKt$lambda-1$1;", "invoke", true),
            "BottomSheetScaffoldKt.<lambda>"
        );
        assert_eq!(
            name("Landroidx/compose/foundation/lazy/LazyListItemProviderImpl$$ExternalSyntheticLambda0;", "", true),
            "LazyListItemProviderImpl.<lambda>"
        );
        assert_eq!(
            name("Ldev/simee/composesample/ComposableSingletons$MainActivityKt;", "$r8$lambda$p7HMX2l1L5SADz-yFJ7OvF3LHRI", true),
            "MainActivityKt.<lambda>"
        );
        assert_eq!(name("", "", true), "<lambda>");
    }

    /// R8 leaves no names: the nodes are still counted, and say they have no source file.
    #[test]
    fn an_r8_build_reports_counts_under_obfuscated_names_without_files() {
        let r = parse(RELEASE_R8).expect("parse");
        assert_eq!(r.runtime, ["uo"]);
        assert!(!r.full_env && !r.lambdas_by_class);
        let twelve: Vec<&Node> = r.nodes.iter().filter(|n| n.starts == 12).collect();
        assert_eq!(twelve.len(), 7, "the seven children of Screen and Screen itself, less TapButton");
        assert!(r.nodes.iter().all(|n| n.source_file().is_none() && n.source_line().is_none()));
        assert!(r.nodes.iter().any(|n| n.file.starts_with("r8-map-id-")));
    }

    const RELEASE_MAPPING: &str = include_str!("../testdata/compose-sample-release-mapping.txt");

    #[test]
    fn the_runtimes_minified_names_come_from_the_mapping() {
        let mapping = crate::r8::Mapping::parse(RELEASE_MAPPING).expect("mapping");
        let names = runtime_names(&mapping).expect("names");
        assert_eq!(names, RuntimeNames { class: "Luo;".into(), start: "U".into(), skip: "P".into() });
        assert_eq!(names.agent_fields(), Ok(",Luo;,U,P".into()));
        // Without GapComposer, the next composer the mapping has.
        let link = crate::r8::Mapping::parse(&RELEASE_MAPPING.replace("runtime.GapComposer", "runtime.Other")).expect("mapping");
        assert_eq!(runtime_names(&link).expect("names"), RuntimeNames { class: "Lwp;".into(), start: "a".into(), skip: "b".into() });
        let none = crate::r8::Mapping::parse("a.B -> c:\n    void startRestartGroup(int) -> d\n").expect("mapping");
        assert_eq!(
            runtime_names(&none),
            Err("the mapping file has no Compose composer with startRestartGroup and skipToGroupEnd (looked for GapComposer, ComposerImpl, LinkComposer): is it this build's mapping, and is the app a Compose app?".into())
        );
        let bad = RuntimeNames { class: "La,b;".into(), start: "U".into(), skip: "P".into() };
        assert_eq!(bad.agent_fields(), Err("the mapping's composer class name `La,b;` can't be passed to the agent".into()));
        assert!(RuntimeNames { skip: String::new(), ..names.clone() }.agent_fields().is_err());
        assert!(RuntimeNames { start: "x".repeat(64), ..names }.agent_fields().is_err());
    }

    /// The release build's real report read through the mapping: the sample's composables by
    /// name, with their file and line, and the counts the debug build had.
    #[test]
    fn an_r8_build_retraced_through_its_mapping_has_names_files_and_lines() {
        let mapping = crate::r8::Mapping::parse(RELEASE_MAPPING).expect("mapping");
        let minified = parse(RELEASE_R8).expect("parse");
        let r = retrace(&minified, &mapping);
        assert_eq!(r.runtime, ["androidx.compose.runtime.GapComposer"]);
        assert_eq!(r.nodes.len(), minified.nodes.len());
        assert_eq!((r.events, r.window_ns, r.full_env, r.lambdas_by_class), (minified.events, minified.window_ns, false, false));
        let at = |name: &str| {
            let n = by_name(&r, name);
            (n.starts, n.skips, n.source_file(), n.source_line())
        };
        assert_eq!(at("Screen"), (12, 0, Some("MainActivity.kt"), Some(68)));
        assert_eq!(at("CounterLabel"), (12, 2, Some("MainActivity.kt"), Some(108)));
        assert_eq!(at("StaticLabel"), (12, 12, Some("MainActivity.kt"), Some(118)));
        assert_eq!(at("StableLabel"), (12, 12, Some("MainActivity.kt"), Some(123)));
        assert_eq!(at("UnstableLabel"), (12, 0, Some("MainActivity.kt"), Some(128)));
        assert_eq!(at("TapButton"), (24, 24, Some("MainActivity.kt"), Some(93)));
        assert_eq!(at("AnimationSlot"), (12, 10, Some("MainActivity.kt"), Some(133)));
        assert_eq!(at("Pulse"), (236, 0, Some("MainActivity.kt"), Some(140)));
        assert_eq!(at("PulseBar"), (236, 0, Some("MainActivity.kt"), Some(153)));
        let screen = by_name(&r, "Screen");
        assert_eq!(
            (screen.class.as_str(), screen.signature.as_str()),
            ("Ldev/simee/composesample/MainActivityKt;", "(Landroidx/compose/runtime/Composer;I)V")
        );
        // What the mapping doesn't know keeps the app's names and stays without a file.
        let unknown = r.nodes.iter().find(|n| n.class == "Lt00;" && n.method == "b").expect("t00.b");
        assert_eq!((unknown.starts, unknown.skips, unknown.source_file()), (45, 2, None));
        assert!(r.nodes.iter().any(|n| n.class == "Lfc;"));
        // Two minified methods that are one composable are one node.
        let twice = "simee-compose-inspector 1\nstatus ok\nruntime Luo;\nenv full\nlambdas merged\nnode fn 2 1 1 Lt00; k (FLuo;I)V -\nnode fn 3 0 2 Lt00; j (Luo;I)V -\nnode lambda 4 0 0 Lso0; - - -\nend\n";
        let r = retrace(&parse(twice).expect("parse"), &mapping);
        let bar = by_name(&r, "PulseBar");
        assert_eq!((bar.starts, bar.skips, bar.line), (5, 1, 153));
        // A lambda known only by its class gets the class's source name and file.
        let lambda = r.nodes.iter().find(|n| n.lambda).expect("lambda");
        assert_eq!((lambda.class.as_str(), lambda.source_file()), ("Ldev/simee/composesample/Unstable;", Some("MainActivity.kt")));
    }

    #[test]
    fn a_system_app_built_by_r8_without_obfuscation_keeps_names_and_loses_files() {
        let r = parse(PHOTOPICKER).expect("parse");
        assert_eq!(r.runtime, ["androidx.compose.runtime.ComposerImpl"]);
        assert!(!r.full_env && r.lambdas_by_class);
        let sheet = by_name(&r, "PhotopickerAppWithBottomSheet.<lambda>");
        assert_eq!((sheet.starts, sheet.skips), (3, 3));
        assert!(sheet.file.starts_with("go/retraceme_"));
        assert_eq!(sheet.source_file(), None);
        assert_eq!(by_name(&r, "Surface.<lambda>").updates(), 3);
    }

    #[test]
    fn an_error_report_gives_the_agents_reason() {
        let text = "simee-compose-inspector 1\nstatus error no Compose runtime found: no loaded androidx.compose.runtime class has startRestartGroup\nend\n";
        assert_eq!(parse(text), Err("no Compose runtime found: no loaded androidx.compose.runtime class has startRestartGroup".into()));
        assert_eq!(
            parse("simee-compose-inspector 1\nstatus error could not set a breakpoint (jvmti error 99)\nend\n"),
            Err("could not set a breakpoint (jvmti error 99)".into())
        );
    }

    #[test]
    fn broken_reports_are_refused() {
        assert!(parse("").expect_err("an error").contains("not an inspector report"));
        assert!(parse("hello\n").expect_err("an error").contains("not an inspector report"));
        assert_eq!(parse("simee-compose-inspector 1\nend\n"), Err("the report has no status line".into()));
        let cut = "simee-compose-inspector 1\nstatus ok\nnode fn 1 0 3 La; b ()V A.kt\n";
        assert_eq!(parse(cut), Err("the report was cut short (no `end` line)".into()));
        let bad = "simee-compose-inspector 1\nstatus ok\nnode fn x 0 3 La; b ()V A.kt\nend\n";
        assert!(parse(bad).expect_err("an error").starts_with("bad node line"));
        let short = "simee-compose-inspector 1\nstatus ok\nnode fn 1 0 3 La; b\nend\n";
        assert!(parse(short).expect_err("an error").starts_with("bad node line"));
        assert_eq!(parse("simee-compose-inspector 1\nstatus ok\nevents many\nend\n"), Err("bad `events` value `many`".into()));
        // Unknown lines are skipped, and a start report (no counters) parses.
        let start = "simee-compose-inspector 1\nstatus ok\nruntime Landroidx/compose/runtime/ComposerImpl;\nenv full\nlambdas merged\nfuture 1\nend\n";
        let r = parse(start).expect("start report");
        assert!(r.full_env && !r.lambdas_by_class && r.nodes.is_empty());
    }

    #[test]
    fn processes_merge_into_one_report() {
        let a = "simee-compose-inspector 1\nstatus ok\nruntime La;\nenv full\nlambdas by_class\nwindow_ns 5\nevents 3\ncallback_ns 7\ndropped 0\nlambda_unresolved 1\nnode fn 2 1 3 Lx/MainKt; Counter (I)V Main.kt\nend\n";
        let b = "simee-compose-inspector 1\nstatus ok\nruntime La;,Lb;\nenv best_effort\nlambdas by_class\nwindow_ns 9\nevents 4\ncallback_ns 1\ndropped 2\nlambda_unresolved 0\nnode fn 3 0 3 Lx/MainKt; Counter (I)V Main.kt\nnode lambda 1 0 0 Lx/MainKt$a$1; - - -\nend\n";
        let merged = merge(&[parse(a).expect("a"), parse(b).expect("b")]);
        assert_eq!(merged.runtime, ["a", "b"]);
        assert!(!merged.full_env && merged.lambdas_by_class);
        assert_eq!((merged.window_ns, merged.events, merged.callback_ns, merged.dropped, merged.lambda_unresolved), (9, 7, 8, 2, 1));
        assert_eq!(merged.nodes.len(), 2);
        let counter = by_name(&merged, "Counter");
        assert_eq!((counter.starts, counter.skips, counter.updates()), (5, 1, 4));
        assert_eq!(merge(&[]), Report::default());
    }
}
