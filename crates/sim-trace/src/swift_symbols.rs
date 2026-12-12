//! Where a SwiftUI view's `body` is declared, from an app's debug symbols (#734): what
//! `ui_updates` reads to fill a node's `file` and `line`. The trace names a view's type and
//! nothing more, so the type's `body` getter is looked up by name in the app's symbol table
//! (`nm` of the dSYM, the names demangled by `swift-demangle`) and its address turned into a file
//! and line by `atos`, which reads the dSYM's line table: the `var body` line.
//!
//! Everything here is parsing and matching over the tools' text; `sim-api`'s `ui_symbols.rs` runs
//! them. Only the getters of types with a `View` conformance descriptor in the same symbols count,
//! so a model's stored `var body: String` is never taken for a view's. A debug build's dSYM has
//! every body getter, generic and private types included (a generic's getter is mangled without
//! the arguments, a private type's as `(Row in _3F2B…)`). A stripped build without a dSYM has none,
//! a type declared in a function or a body in a constrained extension or another module's
//! extension is skipped, and a name two of the app's types share (two files' private `Row`s
//! included) is no match: each of those leaves `file` and `line` null.

/// A `body` getter of one of an image's types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyGetter {
    /// The module that declares the type (`UpdatesSample`).
    pub module: String,
    /// The type's path within it, outer types first (`CounterLabel`, `Outer.Inner`).
    pub path: String,
    /// The getter's address in the image, unslid (as `nm` prints it).
    pub address: u64,
}

/// A source location `atos` gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLine {
    /// The file's name as the line table has it (`UpdatesSample.swift`).
    pub file: String,
    pub line: u32,
}

/// The symbols of `nm` output that may be a Swift `body` getter or a SwiftUI `View` conformance
/// descriptor, with their addresses and their mangled names without the leading underscore
/// (`$s13UpdatesSample12CounterLabelV4bodyQrvg`, `$s13UpdatesSample12CounterLabelV7SwiftUI4ViewAAMc`).
/// A getter is a text symbol whose mangled name ends in `vg` and has the identifier `4body` in it;
/// a conformance descriptor's ends in `Mc` after `7SwiftUI4View`. The rest is for `swift-demangle`
/// to confirm, since identifiers share words (`0B5Label`) a plain parse misreads.
pub fn nm_body_candidates(nm: &str) -> Vec<(u64, String)> {
    nm.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (address, kind, name) = (parts.next()?, parts.next()?, parts.next()?);
            if parts.next().is_some() {
                return None;
            }
            let name = name.strip_prefix('_').unwrap_or(name);
            if !name.starts_with("$s") {
                return None;
            }
            let getter = matches!(kind, "t" | "T") && name.ends_with("vg") && name.contains("4body");
            let conformance = matches!(kind, "s" | "S" | "d" | "D") && name.ends_with("Mc") && name.contains("7SwiftUI4View");
            if !(getter || conformance) {
                return None;
            }
            Some((u64::from_str_radix(address, 16).ok()?, name.to_owned()))
        })
        .collect()
}

/// `name` without its generic arguments, at any depth (`Outer.Inner` for `Outer<Int>.Inner`,
/// `Row` for `Row<(Int) -> Text>`).
fn strip_generics(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0usize;
    let mut previous = ' ';
    for c in name.chars() {
        match c {
            '<' => depth += 1,
            // `->` inside the arguments is a function type's arrow, not a closing bracket.
            '>' if previous != '-' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
        previous = c;
    }
    out
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// A type name of a demangled path: an identifier, or a private type's `(Row in _3F2B…)` as `Row`.
fn segment_name(segment: &str) -> Option<&str> {
    if identifier(segment) {
        return Some(segment);
    }
    let (name, discriminator) = segment.strip_prefix('(')?.strip_suffix(')')?.split_once(" in _")?;
    (identifier(name) && discriminator.chars().all(|c| c.is_ascii_alphanumeric()) && !discriminator.is_empty()).then_some(name)
}

/// The module and type path of a demangled type (`M.Outer.(Row in _3F2B…)`): `("M", "Outer.Row")`.
fn module_and_path(ty: &str) -> Option<(String, String)> {
    let mut parts = ty.split('.');
    let module = parts.next()?;
    let path = parts.map(segment_name).collect::<Option<Vec<&str>>>()?;
    (identifier(module) && !path.is_empty()).then(|| (module.to_owned(), path.join(".")))
}

/// The type of a demangled `body` getter, as `swift-demangle` writes it (`M.(Row in _3F2B…)`).
fn getter_type(line: &str) -> Option<&str> {
    Some(line.trim().split_once(".body.getter : ")?.0)
}

/// The type a demangled SwiftUI `View` conformance descriptor is for, without generic arguments
/// (`M.Outer.Inner` for `protocol conformance descriptor for M.Outer<A>.Inner : SwiftUI.View in M`).
fn view_conformance(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("protocol conformance descriptor for ")?;
    Some(strip_generics(rest).split_once(" : SwiftUI.View in ")?.0.to_owned())
}

/// The module and type path of a demangled `body` getter (`UpdatesSample.Outer.Inner.body.getter :
/// Swift.Int`, a private type's `M.(Row in _3F2B…).body.getter : some` as `Row`); `None` for
/// anything else, a getter in a constrained extension (`(extension in M):M.Row<A where …>.body.getter`)
/// or of a type local to a function (`body.getter : … in Local #1 in M.f()`).
pub fn demangled_body_getter(line: &str) -> Option<(String, String)> {
    module_and_path(getter_type(line)?)
}

/// The getters among `candidates` (from [`nm_body_candidates`]) of types that conform to SwiftUI's
/// `View` in the same symbols, given `swift-demangle --compact`'s output for their names, one line
/// each in the same order. Output of another length is not trusted: no getters.
pub fn body_getters(candidates: &[(u64, String)], demangled: &str) -> Vec<BodyGetter> {
    let lines: Vec<&str> = demangled.lines().collect();
    if lines.len() != candidates.len() {
        return Vec::new();
    }
    // Keyed by the type as demangled, a private type's discriminator included, so two files'
    // private `Row`s stay two types.
    let views: std::collections::HashSet<String> = lines.iter().filter_map(|l| view_conformance(l)).collect();
    candidates
        .iter()
        .zip(lines)
        .filter_map(|((address, _), line)| {
            let ty = getter_type(line)?;
            if !views.contains(ty) {
                return None;
            }
            let (module, path) = module_and_path(ty)?;
            Some(BodyGetter { module, path, address: *address })
        })
        .collect()
}

/// A trace's type name as a path to match (`Outer.Inner` for `Outer<Int>.Inner`, `Row` for
/// `(Row in _3F2B…)`); `None` when a part of it is no type name.
fn trace_path(name: &str) -> Option<String> {
    let name = strip_generics(name);
    let path = name.trim().split('.').map(segment_name).collect::<Option<Vec<&str>>>()?;
    Some(path.join("."))
}

/// The getter of the view the trace calls `name` (`CounterLabel`, `Row<Text>`, `Inner`,
/// `Outer.Inner` or `Outer<Int>.Inner`): of a type of that path, or whose innermost names it is, in
/// `module` when it is known. Among several, the one of exactly that path, then the one in
/// `preferred` (the app's main module); still several is no match, since a wrong line is worse
/// than none.
pub fn find<'a>(getters: &'a [BodyGetter], name: &str, module: Option<&str>, preferred: Option<&str>) -> Option<&'a BodyGetter> {
    let name = trace_path(name)?;
    let suffix = format!(".{name}");
    let found: Vec<&BodyGetter> =
        getters.iter().filter(|g| module.is_none_or(|m| g.module == m)).filter(|g| g.path == name || g.path.ends_with(&suffix)).collect();
    let narrow = |all: &[&'a BodyGetter], keep: &dyn Fn(&BodyGetter) -> bool| -> Vec<&'a BodyGetter> {
        let kept: Vec<&BodyGetter> = all.iter().copied().filter(|g| keep(g)).collect();
        if kept.is_empty() { all.to_vec() } else { kept }
    };
    let found = narrow(&found, &|g| g.path == name);
    let found = match preferred {
        Some(p) if found.len() > 1 => narrow(&found, &|g| g.module == p),
        _ => found,
    };
    match found.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// One line of `atos` output: `CounterLabel.body.getter (in UpdatesSample) (UpdatesSample.swift:71)`.
/// `None` when it has no source location: an address it couldn't symbolize (`0x100000b58 (in app) + 0`,
/// or the address alone), a compiler-generated function (`<compiler-generated>:0`) or line 0.
pub fn atos_line(line: &str) -> Option<SourceLine> {
    let line = line.trim();
    if !line.contains(" (in ") {
        return None;
    }
    let inner = line.strip_suffix(')')?;
    let (_, location) = inner.rsplit_once(" (")?;
    // `file:line`, or `file:line:column` from an atos that prints columns.
    let mut fields = location.rsplitn(3, ':');
    let (last, middle) = (fields.next()?, fields.next()?);
    let (file, number) = match fields.next() {
        Some(file) if middle.parse::<u32>().is_ok() && last.parse::<u32>().is_ok() => (file, middle),
        Some(file) => (&location[..file.len() + 1 + middle.len()], last),
        None => (middle, last),
    };
    let number: u32 = number.parse().ok()?;
    if number == 0 || file.is_empty() || file.starts_with('<') {
        return None;
    }
    Some(SourceLine { file: file.to_owned(), line: number })
}

/// `atos` output for `count` addresses, one line each in order (no `-i`, so no inlined frames).
/// Output of another length is not trusted: every address unresolved.
pub fn atos_lines(output: &str, count: usize) -> Vec<Option<SourceLine>> {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() != count {
        return vec![None; count];
    }
    lines.into_iter().map(atos_line).collect()
}

/// The `(UUID, arch)` pairs of `dwarfdump --uuid` output: `UUID: B09A65EA-… (arm64) path`.
pub fn uuids(dwarfdump: &str) -> Vec<(String, String)> {
    dwarfdump
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("UUID: ")?;
            let (uuid, rest) = rest.split_once(' ')?;
            let arch = rest.strip_prefix('(')?.split_once(')')?.0;
            let valid = uuid.len() == 36 && uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            valid.then(|| (uuid.to_ascii_uppercase(), arch.to_owned()))
        })
        .collect()
}

/// The UUID of the `arch` slice (`arm64`, or `x86_64` on an Intel host), else the only one there is.
pub fn uuid_for<'a>(uuids: &'a [(String, String)], arch: &str) -> Option<(&'a str, &'a str)> {
    let pick = uuids.iter().find(|(_, a)| a == arch).or(if uuids.len() == 1 { uuids.first() } else { None });
    pick.map(|(u, a)| (u.as_str(), a.as_str()))
}

/// The Spotlight query for the dSYM of an image with that UUID: Xcode's importer indexes every
/// dSYM's UUIDs under this attribute.
pub fn dsym_query(uuid: &str) -> String {
    format!("com_apple_xcode_dsym_uuids == {}", uuid.to_ascii_uppercase())
}

/// The module an app's executable most likely is: its file's name (`UpdatesSample` for
/// `…/UpdatesSample.app/UpdatesSample`), the main module of a Swift app.
pub fn image_module(exec_path: &str) -> Option<&str> {
    let name = exec_path.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `nm -U` of a dSYM built with `swiftc -Onone -g -module-name UpdatesSample` (Xcode 27.2):
    /// four views, a class whose `body` is a plain property and a constrained extension's getter.
    const NM: &str = "\
0000000100000b58 t _$s13UpdatesSample0B5LabelV4bodyQrvg
0000000100001b08 s _$s13UpdatesSample0B5LabelV4bodyQrvpMXX
0000000100001ee0 s _$s13UpdatesSample0B5LabelV7SwiftUI4ViewAAMc
0000000100000c6c t _$s13UpdatesSample1EO4bodyQrvg
0000000100001f98 s _$s13UpdatesSample1EO7SwiftUI4ViewAAMc
0000000100000cd8 t _$s13UpdatesSample1KC4bodySSvg
0000000100000bc4 t _$s13UpdatesSample3RowV4bodyQrvg
0000000100001fe8 s _$s13UpdatesSample3RowVyxG7SwiftUI4ViewAAMc
0000000100000b74 t _$s13UpdatesSample5OuterV5InnerV4body7SwiftUI4TextVvg
0000000100002038 s _$s13UpdatesSample5OuterV5InnerV7SwiftUI4ViewAAMc
0000000100000d00 t _$s13UpdatesSample3RowVAASSRszlE4bodySivg
0000000100000e00 T _main
";

    /// `swift-demangle --compact` of the ten candidates above, in order.
    const DEMANGLED: &str = "\
UpdatesSample.SampleLabel.body.getter : some
protocol conformance descriptor for UpdatesSample.SampleLabel : SwiftUI.View in UpdatesSample
UpdatesSample.E.body.getter : some
protocol conformance descriptor for UpdatesSample.E : SwiftUI.View in UpdatesSample
UpdatesSample.K.body.getter : Swift.String
UpdatesSample.Row.body.getter : some
protocol conformance descriptor for UpdatesSample.Row<A> : SwiftUI.View in UpdatesSample
UpdatesSample.Outer.Inner.body.getter : SwiftUI.Text
protocol conformance descriptor for UpdatesSample.Outer.Inner : SwiftUI.View in UpdatesSample
(extension in UpdatesSample):UpdatesSample.Row<A where A == Swift.String>.body.getter : Swift.Int
";

    fn getters() -> Vec<BodyGetter> {
        body_getters(&nm_body_candidates(NM), DEMANGLED)
    }

    #[test]
    fn nm_keeps_symbols_that_may_be_body_getters_or_view_conformances() {
        let c = nm_body_candidates(NM);
        assert_eq!(c.len(), 10);
        assert_eq!(c[0], (0x1_0000_0b58, "$s13UpdatesSample0B5LabelV4bodyQrvg".to_owned()));
        assert_eq!(c[1].1, "$s13UpdatesSample0B5LabelV7SwiftUI4ViewAAMc");
        assert!(c.iter().all(|(_, n)| !n.ends_with("MXX") && n != "main"));
    }

    #[test]
    fn demangled_getters_of_views_give_module_and_path() {
        let g = getters();
        assert_eq!(g.len(), 4, "the class's plain property and the constrained extension's getter are skipped: {g:?}");
        assert_eq!(g[0], BodyGetter { module: "UpdatesSample".into(), path: "SampleLabel".into(), address: 0x1_0000_0b58 });
        assert!(!g.iter().any(|g| g.path == "K"));
        assert_eq!(g[3].path, "Outer.Inner");
        assert_eq!(demangled_body_getter("body.getter : Swift.Int in Local #1 in UpdatesSample.f() -> ()"), None);
        assert_eq!(demangled_body_getter("UpdatesSample.Row.body.modify : some"), None);
    }

    #[test]
    fn demangle_output_of_another_length_is_not_trusted() {
        assert!(body_getters(&nm_body_candidates(NM), "UpdatesSample.SampleLabel.body.getter : some\n").is_empty());
    }

    /// A model's stored `var body: String` beside a view of the same name in another scope: only the
    /// view's getter is a view's (`swiftc` 27.2 symbols).
    #[test]
    fn a_models_body_property_is_not_a_view() {
        let candidates = vec![
            (1, "$s1M7MessageV4bodySSvg".to_owned()),
            (2, "$s1M4ChatO7MessageV4bodyQrvg".to_owned()),
            (3, "$s1M4ChatO7MessageV7SwiftUI4ViewAAMc".to_owned()),
        ];
        let demangled = "M.Message.body.getter : Swift.String\n\
                         M.Chat.Message.body.getter : some\n\
                         protocol conformance descriptor for M.Chat.Message : SwiftUI.View in M\n";
        let g = body_getters(&candidates, demangled);
        assert_eq!(g, vec![BodyGetter { module: "M".into(), path: "Chat.Message".into(), address: 2 }]);
        assert_eq!(find(&g, "Message", Some("M"), Some("M")).map(|g| g.address), Some(2));
        // With no view of that name at all, the model's getter is no match.
        let model_only = body_getters(&candidates[..1], "M.Message.body.getter : Swift.String\n");
        assert_eq!(find(&model_only, "Message", None, None), None);
    }

    /// `private` and `fileprivate` views, at file scope and nested (`swiftc` 27.2 symbols).
    #[test]
    fn private_views_are_found_by_their_name() {
        let candidates = vec![
            (1, "$s1M3Row33_715B42A8924CA84CE85A1A143AA17FFCLLV4bodyQrvg".to_owned()),
            (2, "$s1M3Row33_715B42A8924CA84CE85A1A143AA17FFCLLV7SwiftUI4ViewAAMc".to_owned()),
            (3, "$s1M2NSO4Cell33_715B42A8924CA84CE85A1A143AA17FFCLLV4body7SwiftUI4TextVvg".to_owned()),
            (4, "$s1M2NSO4Cell33_715B42A8924CA84CE85A1A143AA17FFCLLV7SwiftUI4ViewAAMc".to_owned()),
        ];
        let demangled = "M.(Row in _715B42A8924CA84CE85A1A143AA17FFC).body.getter : some\n\
                         protocol conformance descriptor for M.(Row in _715B42A8924CA84CE85A1A143AA17FFC) : SwiftUI.View in M\n\
                         M.NS.(Cell in _715B42A8924CA84CE85A1A143AA17FFC).body.getter : SwiftUI.Text\n\
                         protocol conformance descriptor for M.NS.(Cell in _715B42A8924CA84CE85A1A143AA17FFC) : SwiftUI.View in M\n";
        let g = body_getters(&candidates, demangled);
        assert_eq!(g.iter().map(|g| (g.path.as_str(), g.address)).collect::<Vec<_>>(), vec![("Row", 1), ("NS.Cell", 3)]);
        assert_eq!(find(&g, "Row", Some("M"), None).map(|g| g.address), Some(1));
        assert_eq!(find(&g, "Cell", None, None).map(|g| g.address), Some(3));
        assert_eq!(find(&g, "NS.Cell", None, None).map(|g| g.address), Some(3));
        assert_eq!(find(&g, "(Row in _715B42A8924CA84CE85A1A143AA17FFC)", None, None).map(|g| g.address), Some(1));
        assert_eq!(segment_name("(Row in _)"), None);
        assert_eq!(segment_name("(extension in M):M"), None);
    }

    /// Two files' private `Row`s are two types of one name: no match, never the first one's line.
    #[test]
    fn two_private_views_of_one_name_are_no_match() {
        let candidates = vec![
            (1, "$s1M3Row33_AAAALLV4bodyQrvg".to_owned()),
            (2, "$s1M3Row33_AAAALLV7SwiftUI4ViewAAMc".to_owned()),
            (3, "$s1M3Row33_BBBBLLV4bodyQrvg".to_owned()),
            (4, "$s1M3Row33_BBBBLLV7SwiftUI4ViewAAMc".to_owned()),
        ];
        let demangled = "M.(Row in _AAAA).body.getter : some\n\
                         protocol conformance descriptor for M.(Row in _AAAA) : SwiftUI.View in M\n\
                         M.(Row in _BBBB).body.getter : some\n\
                         protocol conformance descriptor for M.(Row in _BBBB) : SwiftUI.View in M\n";
        let g = body_getters(&candidates, demangled);
        assert_eq!(g.len(), 2);
        assert_eq!(find(&g, "Row", Some("M"), Some("M")), None);
    }

    #[test]
    fn a_trace_name_finds_its_getter() {
        let g = getters();
        assert_eq!(find(&g, "SampleLabel", Some("UpdatesSample"), None).map(|g| g.address), Some(0x1_0000_0b58));
        // Generic arguments are left out of the getter's name.
        assert_eq!(find(&g, "Row<Text>", None, None).map(|g| g.address), Some(0x1_0000_0bc4));
        assert_eq!(find(&g, "Row<(Int) -> Text>", None, None).map(|g| g.address), Some(0x1_0000_0bc4));
        // A nested type by its innermost name or its whole path.
        assert_eq!(find(&g, "Inner", None, None).map(|g| g.address), Some(0x1_0000_0b74));
        assert_eq!(find(&g, "Outer.Inner", None, None).map(|g| g.address), Some(0x1_0000_0b74));
        // Another module, or a framework's view, is no match.
        assert_eq!(find(&g, "SampleLabel", Some("Other"), None), None);
        assert_eq!(find(&g, "Text", None, None), None);
        assert_eq!(find(&g, "", None, None), None);
    }

    /// A generic outer type's arguments are dropped and the nested name kept: `Outer<Int>.Inner` is
    /// `Outer.Inner`, never `Outer` (`swiftc` 27.2 symbols, the descriptor naming `Outer<A>.Inner`).
    #[test]
    fn a_generic_outer_types_inner_view_keeps_its_nested_name() {
        let candidates = vec![
            (1, "$s1M5OuterV5InnerV4bodyQrvg".to_owned()),
            (2, "$s1M5OuterV5InnerVyx_G7SwiftUI4ViewAAMc".to_owned()),
            (3, "$s1M5OuterV4bodyQrvg".to_owned()),
            (4, "$s1M5OuterVyxG7SwiftUI4ViewAAMc".to_owned()),
        ];
        let demangled = "M.Outer.Inner.body.getter : some\n\
                         protocol conformance descriptor for M.Outer<A>.Inner : SwiftUI.View in M\n\
                         M.Outer.body.getter : some\n\
                         protocol conformance descriptor for M.Outer<A> : SwiftUI.View in M\n";
        let g = body_getters(&candidates, demangled);
        assert_eq!(g.len(), 2);
        assert_eq!(find(&g, "Outer<Int>.Inner", Some("M"), None).map(|g| g.address), Some(1));
        assert_eq!(find(&g, "Outer<Array<Int>>.Inner<Text>", None, None).map(|g| g.address), Some(1));
        assert_eq!(find(&g, "Outer<Int>", None, None).map(|g| g.address), Some(3));
        assert_eq!(strip_generics("Outer<Int>.Inner"), "Outer.Inner");
    }

    #[test]
    fn several_types_of_one_name_are_no_match_unless_one_is_preferred() {
        let g = vec![
            BodyGetter { module: "App".into(), path: "A.Label".into(), address: 1 },
            BodyGetter { module: "Kit".into(), path: "B.Label".into(), address: 2 },
            BodyGetter { module: "Kit".into(), path: "C.Label".into(), address: 3 },
        ];
        assert_eq!(find(&g, "Label", None, None), None);
        assert_eq!(find(&g, "Label", None, Some("App")).map(|g| g.address), Some(1));
        assert_eq!(find(&g, "Label", Some("Kit"), Some("App")), None);
        assert_eq!(find(&g, "B.Label", None, None).map(|g| g.address), Some(2));
    }

    /// `xcrun atos -arch arm64 -o <dSYM DWARF> -l 0x100000000 <addr>` on the research note's sample
    /// (UpdatesSample, iOS 27.2 simulator build, 2026-12-04), and on the build above.
    #[test]
    fn atos_lines_give_file_and_line() {
        assert_eq!(
            atos_line("CounterLabel.body.getter (in UpdatesSample) (UpdatesSample.swift:71)"),
            Some(SourceLine { file: "UpdatesSample.swift".into(), line: 71 })
        );
        assert_eq!(atos_line("Outer.Inner.body.getter (in app) (M.swift:2:31)"), Some(SourceLine { file: "M.swift".into(), line: 2 }));
        assert_eq!(atos_line("0x0000000100000b58 (in stripped) + 0"), None);
        assert_eq!(atos_line("0xdead"), None);
        assert_eq!(
            atos_line(
                "protocol witness for static View._makeViewList(view:inputs:) in conformance CounterLabel (in UpdatesSample) (<compiler-generated>:0)"
            ),
            None
        );
        assert_eq!(atos_line("f (in app) (M.swift:0)"), None);
    }

    #[test]
    fn atos_output_is_one_line_an_address() {
        let out = "SampleLabel.body.getter (in app) (M.swift:1)\n0xdead\n";
        assert_eq!(atos_lines(out, 2), vec![Some(SourceLine { file: "M.swift".into(), line: 1 }), None]);
        assert_eq!(atos_lines(out, 3), vec![None, None, None]);
    }

    #[test]
    fn dwarfdump_uuids_pick_the_host_slice() {
        let out = "UUID: 0685AEAB-4B6A-3395-B427-A973B2589040 (x86_64) /usr/bin/true\n\
                   UUID: 24d03c79-b3d3-3330-aa9e-1ed8f4adcef5 (arm64) /usr/bin/true\n";
        let u = uuids(out);
        assert_eq!(u.len(), 2);
        assert_eq!(uuid_for(&u, "arm64"), Some(("24D03C79-B3D3-3330-AA9E-1ED8F4ADCEF5", "arm64")));
        assert_eq!(uuid_for(&u, "arm64e"), None, "two slices and neither is the host's");
        assert_eq!(uuid_for(&u[..1], "arm64").map(|p| p.1), Some("x86_64"));
        assert!(uuids("dwarfdump option error.\n").is_empty());
    }

    #[test]
    fn query_and_module_names() {
        assert_eq!(
            dsym_query("b09a65ea-3880-46f9-a1f7-0ec7f5a7e70a"),
            "com_apple_xcode_dsym_uuids == B09A65EA-3880-46F9-A1F7-0EC7F5A7E70A"
        );
        assert_eq!(image_module("/x/UpdatesSample.app/UpdatesSample"), Some("UpdatesSample"));
        assert_eq!(image_module("/x/"), None);
    }
}
