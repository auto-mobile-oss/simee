//! R8's (and ProGuard's) `mapping.txt`: what a minified app's classes and members were called, and
//! retracing a place in the minified code back to the source, the way R8's `retrace` does.
//!
//! The format (R8's `doc/retrace.md` and its `ClassNamingForNameMapper`):
//!
//! ```text
//! # {"id":"com.android.tools.r8.mapping","version":"2.2"}       metadata: a `#` comment holding JSON
//! androidx.compose.runtime.GapComposer -> uo:                    a class: original -> residual
//! # {"id":"sourceFile","fileName":"GapComposer.kt"}              the class's source file
//!     androidx.compose.runtime.Composer parent -> a              a field
//!     1:3:void skipToGroupEnd():2310:2312 -> P                   a method: residual lines 1-3 are
//!                                                                original lines 2310-2312
//!     4:4:void dev.App.inlinee():225 -> a                        inlined frames share one residual
//!     4:4:void caller():2 -> a                                   range, the innermost first
//!     int outline() -> b                                         no lines: any line
//! ```
//!
//! A residual range without an original one maps each line to itself; an original single line is
//! every residual line's; otherwise a line is offset from both starts. A member named with its
//! class (`dev.App.inlinee`) came from that class: R8 inlined or merged it. Metadata with an `id`
//! this module doesn't know is skipped, as retrace skips it; so are outlines (a composable's first
//! line is never in one). Pure parsing: the caller reads the file.

use std::collections::HashMap;

/// One class of the mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Class {
    /// The source name, `androidx.compose.runtime.GapComposer`.
    pub original: String,
    /// The name in the minified app, `uo`.
    pub obfuscated: String,
    /// The `sourceFile` metadata, when R8 wrote one.
    pub source_file: Option<String>,
    pub members: Vec<Member>,
}

/// A field or method line under a class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    /// The residual name, `U`.
    pub obfuscated: String,
    /// The class the member came from when it isn't the enclosing one (an inlined or merged member).
    pub original_class: Option<String>,
    /// The source name, `startRestartGroup`.
    pub name: String,
    /// A method's return type or a field's type, as Java writes it (`int`, `java.lang.String[]`).
    pub return_type: String,
    /// A method's parameter types as Java writes them; `None` for a field.
    pub params: Option<Vec<String>>,
    /// The minified code's lines this entry covers.
    pub residual: Option<(u32, u32)>,
    /// The source lines they came from.
    pub original: Option<(u32, u32)>,
    /// `com.android.tools.r8.residualsignature`: the signature in the minified app, when R8
    /// changed its arguments or return type.
    pub residual_signature: Option<String>,
    /// `com.android.tools.r8.synthesized`: a member the compiler made; retrace drops its frames.
    pub synthesized: bool,
}

impl Member {
    fn is_method(&self) -> bool {
        self.params.is_some()
    }

    /// The source line of residual line `line`, as R8's `MappedRange.getOriginalLineNumber`.
    fn original_line(&self, line: Option<u32>) -> Option<u32> {
        match (self.residual, self.original, line) {
            (_, Some((from, to)), _) if from == to => Some(from),
            (Some((rfrom, _)), Some((from, _)), Some(l)) => Some(from + l.saturating_sub(rfrom)),
            (_, _, l) => l,
        }
    }
}

/// One frame of a retraced place: a method of the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The source class, `dev.simee.composesample.MainActivityKt`.
    pub class: String,
    pub method: String,
    pub params: Vec<String>,
    pub return_type: String,
    /// The source file: the class's `sourceFile` metadata, else derived from its name as retrace
    /// does (`MainActivityKt` is `MainActivity.kt`, `Foo$Bar` is `Foo.java`).
    pub file: String,
    /// The source line, when the mapping says.
    pub line: Option<u32>,
}

impl Frame {
    /// The class as a JVM signature, `Ldev/simee/composesample/MainActivityKt;`.
    pub fn class_signature(&self) -> String {
        descriptor(&self.class)
    }

    /// The method's JVM signature, `(ILandroidx/compose/runtime/Composer;I)V`.
    pub fn signature(&self) -> String {
        method_descriptor(&self.params, &self.return_type)
    }
}

/// A parsed mapping file.
#[derive(Clone, Debug, Default)]
pub struct Mapping {
    classes: Vec<Class>,
    by_obfuscated: HashMap<String, usize>,
    by_original: HashMap<String, usize>,
}

/// What the last metadata comment attaches to.
enum Last {
    None,
    Class,
    Member,
}

impl Mapping {
    /// Parses `mapping.txt`. A line that is neither a comment, a class nor a member is an error
    /// naming its line number, as is a file with no class at all (not a mapping).
    pub fn parse(text: &str) -> Result<Mapping, String> {
        let mut m = Mapping::default();
        let mut last = Last::None;
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            let at = || format!("mapping line {}: `{}`", i + 1, line);
            if line.starts_with('#') {
                apply_metadata(&mut m, &last, line);
                continue;
            }
            if !raw.starts_with([' ', '\t']) {
                let (original, obfuscated) =
                    line.strip_suffix(':').and_then(|l| l.split_once(" -> ")).ok_or_else(|| format!("{}: not a class line", at()))?;
                let (original, obfuscated) = (original.trim().to_owned(), obfuscated.trim().to_owned());
                let index = m.classes.len();
                m.by_obfuscated.insert(obfuscated.clone(), index);
                m.by_original.insert(original.clone(), index);
                m.classes.push(Class { original, obfuscated, ..Class::default() });
                last = Last::Class;
                continue;
            }
            let class = m.classes.last_mut().ok_or_else(|| format!("{}: a member before any class", at()))?;
            class.members.push(member(line).ok_or_else(|| format!("{}: not a member line", at()))?);
            last = Last::Member;
        }
        if m.classes.is_empty() {
            return Err("not an R8 mapping file: it names no class (`original -> obfuscated:`)".into());
        }
        Ok(m)
    }

    /// The class whose source name is `original`.
    pub fn class(&self, original: &str) -> Option<&Class> {
        self.by_original.get(original).map(|&i| &self.classes[i])
    }

    /// The minified name of the class whose source name is `original`.
    pub fn obfuscated_class(&self, original: &str) -> Option<&str> {
        self.class(original).map(|c| c.obfuscated.as_str())
    }

    /// The source name of the minified class `obfuscated`.
    pub fn original_class(&self, obfuscated: &str) -> Option<&str> {
        self.by_obfuscated.get(obfuscated).map(|&i| self.classes[i].original.as_str())
    }

    /// The minified name of method `name(params)` of class `original_class` (its own, not one
    /// inlined into another method).
    pub fn obfuscated_method(&self, original_class: &str, name: &str, params: &[&str]) -> Option<&str> {
        let class = self.class(original_class)?;
        groups(&class.members).into_iter().find_map(|g| {
            let outer = g.last()?;
            let own = outer.original_class.as_deref().is_none_or(|c| c == original_class);
            let same =
                outer.name == name && outer.params.as_deref().is_some_and(|p| p.iter().map(String::as_str).eq(params.iter().copied()));
            (own && same).then_some(outer.obfuscated.as_str())
        })
    }

    /// The source file of class `original`: its `sourceFile` metadata, else derived from the name.
    pub fn source_file(&self, original: &str) -> String {
        self.class(original).and_then(|c| c.source_file.clone()).unwrap_or_else(|| infer_source_file(original))
    }

    /// Retraces line `line` (`None`: unknown) of method `method` of minified class `class` to the
    /// source frames there, the innermost first: more than one where R8 inlined. `signature` (the
    /// minified JVM signature) chooses between overloads that share a name and lines. Empty when
    /// the mapping doesn't know the method.
    pub fn retrace(&self, class: &str, method: &str, line: Option<u32>, signature: Option<&str>) -> Vec<Frame> {
        let Some(&ci) = self.by_obfuscated.get(class) else { return Vec::new() };
        let owner = &self.classes[ci];
        let all: Vec<&[Member]> = groups(&owner.members).into_iter().filter(|g| g[0].obfuscated == method && g[0].is_method()).collect();
        let in_range = |g: &&[Member]| matches!((g[0].residual, line), (Some((a, b)), Some(l)) if a <= l && l <= b);
        let mut candidates: Vec<&[Member]> = all.iter().copied().filter(in_range).collect();
        let mut line_known = true;
        if candidates.is_empty() {
            candidates = all.iter().copied().filter(|g| g[0].residual.is_none()).collect();
        }
        if candidates.is_empty() {
            // No range holds the line: the method, without a place in it.
            candidates = all;
            line_known = false;
        }
        if candidates.len() > 1
            && let Some(sig) = signature
            && let Some(g) = candidates.iter().find(|g| g.last().is_some_and(|outer| self.residual_signature(outer) == sig))
        {
            candidates = vec![*g];
        }
        let Some(group) = candidates.first() else { return Vec::new() };
        let mut frames: Vec<&Member> = group.iter().collect();
        if frames.iter().any(|f| !f.synthesized) {
            frames.retain(|f| !f.synthesized);
        }
        frames
            .into_iter()
            .map(|f| {
                let class = f.original_class.clone().unwrap_or_else(|| owner.original.clone());
                Frame {
                    file: self.source_file(&class),
                    class,
                    method: f.name.clone(),
                    params: f.params.clone().unwrap_or_default(),
                    return_type: f.return_type.clone(),
                    line: if line_known { f.original_line(line) } else { None },
                }
            })
            .collect()
    }

    /// The JVM signature `member` has in the minified app: its residual signature metadata, else
    /// its source types through the class mapping.
    fn residual_signature(&self, member: &Member) -> String {
        if let Some(sig) = &member.residual_signature {
            return sig.clone();
        }
        let rename = |t: &String| {
            let (base, dims) = split_array(t);
            let base = self.obfuscated_class(base).unwrap_or(base);
            format!("{base}{}", "[]".repeat(dims))
        };
        let params: Vec<String> = member.params.iter().flatten().map(rename).collect();
        method_descriptor(&params, &rename(&member.return_type))
    }
}

/// The members in runs of one method's frames: consecutive lines with one residual name and one
/// residual range are one place with its inlined frames, where every frame after the innermost is
/// a call site (one original line). Overloads that share a name and lines map to ranges, so they
/// stay apart. A line with no range stands alone.
fn groups(members: &[Member]) -> Vec<&[Member]> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=members.len() {
        let same = i < members.len()
            && members[i].residual.is_some()
            && members[i].residual == members[start].residual
            && members[i].obfuscated == members[start].obfuscated
            && members[i].original.is_none_or(|(from, to)| from == to);
        if !same {
            out.push(&members[start..i]);
            start = i;
        }
    }
    out
}

/// `a:b:` (or `a:`) at the start of a member line, and the rest.
fn leading_range(line: &str) -> (Option<(u32, u32)>, &str) {
    fn number(s: &str) -> Option<(u32, &str)> {
        let end = s.find(|c: char| !c.is_ascii_digit())?;
        if end == 0 || !s[end..].starts_with(':') {
            return None;
        }
        Some((s[..end].parse().ok()?, &s[end + 1..]))
    }
    let Some((a, rest)) = number(line) else { return (None, line) };
    match number(rest) {
        Some((b, rest)) => (Some((a, b)), rest),
        None => (Some((a, a)), rest),
    }
}

/// One member line, trimmed: `[a:b:]type name[(params)[:c[:d]]] -> obfuscated`.
fn member(line: &str) -> Option<Member> {
    let (left, obfuscated) = line.rsplit_once(" -> ")?;
    let (residual, left) = leading_range(left.trim());
    let (return_type, rest) = left.split_once(' ')?;
    let (qualified, params, original) = match rest.split_once('(') {
        Some((name, tail)) => {
            let (params, after) = tail.split_once(')')?;
            let params: Vec<String> = params.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect();
            let mut lines = after.strip_prefix(':').map(|s| s.split(':').map(str::parse::<u32>));
            let original = match lines.as_mut().map(|l| (l.next(), l.next())) {
                None => None,
                Some((Some(Ok(c)), None)) => Some((c, c)),
                Some((Some(Ok(c)), Some(Ok(d)))) => Some((c, d)),
                Some(_) => return None,
            };
            (name, Some(params), original)
        }
        None => (rest, None, None),
    };
    let qualified = qualified.trim();
    if qualified.is_empty() || return_type.is_empty() {
        return None;
    }
    // `<init>` and `<clinit>` hold no dot; a qualified name's class is everything before the last.
    let (original_class, name) = match qualified.rsplit_once('.') {
        Some((class, name)) => (Some(class.to_owned()), name.to_owned()),
        None => (None, qualified.to_owned()),
    };
    Some(Member {
        obfuscated: obfuscated.trim().to_owned(),
        original_class,
        name,
        return_type: return_type.to_owned(),
        params,
        residual,
        original,
        ..Member::default()
    })
}

/// Applies a metadata comment to what it follows: a class's `sourceFile`, a member's residual
/// signature or synthesized mark. Anything else (the version, outlines, frame rewrites, ids this
/// module doesn't know) is skipped.
fn apply_metadata(m: &mut Mapping, last: &Last, line: &str) {
    let Some(id) = json_string(line, "id") else { return };
    let class = m.classes.last_mut();
    match (id.as_str(), last, class) {
        ("sourceFile", Last::Class, Some(c)) => c.source_file = json_string(line, "fileName"),
        ("com.android.tools.r8.residualsignature", Last::Member, Some(c)) => {
            if let Some(member) = c.members.last_mut() {
                member.residual_signature = json_string(line, "signature");
            }
        }
        ("com.android.tools.r8.synthesized", Last::Member, Some(c)) => {
            if let Some(member) = c.members.last_mut() {
                member.synthesized = true;
            }
        }
        _ => {}
    }
}

/// The string value of `key` in a metadata comment. R8 writes JSON; its documentation's examples
/// also quote with `'` or not at all, so this reads any of those.
fn json_string(line: &str, key: &str) -> Option<String> {
    let mut rest = line;
    loop {
        let at = rest.find(key)?;
        let before = rest[..at].chars().last();
        let after = &rest[at + key.len()..];
        rest = after;
        let quoted_key = matches!(before, Some('"' | '\'')) && after.starts_with(['"', '\'']);
        let bare_key = !before.is_some_and(|c| c.is_alphanumeric() || c == '_') && after.trim_start().starts_with(':');
        if !quoted_key && !bare_key {
            continue;
        }
        let value = after.trim_start_matches(['"', '\'']).trim_start().strip_prefix(':')?.trim_start();
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let body = &value[1..];
        return body.find(quote).map(|end| body[..end].to_owned());
    }
}

/// `java.lang.String[][]` as (`java.lang.String`, 2).
fn split_array(t: &str) -> (&str, usize) {
    let mut base = t;
    let mut dims = 0;
    while let Some(b) = base.strip_suffix("[]") {
        base = b;
        dims += 1;
    }
    (base, dims)
}

/// A Java type as a JVM descriptor: `int` is `I`, `a.B[]` is `[La/B;`.
pub fn descriptor(java: &str) -> String {
    let (base, dims) = split_array(java.trim());
    let one = match base {
        "boolean" => "Z".to_owned(),
        "byte" => "B".to_owned(),
        "char" => "C".to_owned(),
        "short" => "S".to_owned(),
        "int" => "I".to_owned(),
        "long" => "J".to_owned(),
        "float" => "F".to_owned(),
        "double" => "D".to_owned(),
        "void" => "V".to_owned(),
        class => format!("L{};", class.replace('.', "/")),
    };
    format!("{}{one}", "[".repeat(dims))
}

/// A method's JVM signature from its Java types.
pub fn method_descriptor(params: &[String], return_type: &str) -> String {
    let params: String = params.iter().map(|p| descriptor(p)).collect();
    format!("({params}){}", descriptor(return_type))
}

/// The file retrace names for a class with no `sourceFile` metadata (R8's
/// `RetraceUtils.inferSourceFile`): the outermost class's simple name, `.kt` without the `Kt` of
/// a Kotlin file class, else `.java`.
pub fn infer_source_file(class: &str) -> String {
    let simple = class.rsplit('.').next().unwrap_or(class);
    let outer = simple.split('$').next().unwrap_or(simple);
    match outer.strip_suffix("Kt").filter(|s| !s.is_empty()) {
        Some(file) => format!("{file}.kt"),
        None => format!("{outer}.java"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like the sample's release build (docs/research/compose-inspector.md, "R8"): the
    /// composer renamed, the `Composer` interface and `MainActivityKt` merged into other classes,
    /// a composable inlined into another.
    const SAMPLE: &str = "\
# compiler: R8
# compiler_version: 8.13.17
# min_api: 24
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
# pg_map_id: c97dc44
androidx.compose.runtime.Composer -> uo:
# {\"id\":\"sourceFile\",\"fileName\":\"Composer.kt\"}
androidx.compose.runtime.GapComposer -> uo:
# {\"id\":\"sourceFile\",\"fileName\":\"GapComposer.kt\"}
    androidx.compose.runtime.SlotReader reader -> a
    int groupNodeCount -> b
    1:4:void startReaderGroup(boolean,java.lang.Object):1801:1804 -> U
    1:6:androidx.compose.runtime.Composer startRestartGroup(int):2290:2295 -> U
    7:7:void androidx.compose.runtime.GapComposer.updateValue(java.lang.Object):1500:1500 -> U
    7:7:androidx.compose.runtime.Composer startRestartGroup(int):2296 -> U
    1:3:void skipToGroupEnd():2310:2312 -> P
    void skipCurrentGroup() -> Q
# {\"id\":\"com.android.tools.r8.residualsignature\",\"signature\":\"()V\"}
    void <init>(androidx.compose.runtime.Applier[],int) -> <init>
androidx.compose.runtime.LinkComposer -> wp:
    1:2:androidx.compose.runtime.Composer startRestartGroup(int):10:11 -> a
    3:3:void skipToGroupEnd():20 -> b
dev.simee.composesample.MainActivity -> dev.simee.composesample.MainActivity:
# {\"id\":\"sourceFile\",\"fileName\":\"MainActivity.kt\"}
    1:1:void onCreate(android.os.Bundle):30:30 -> onCreate
t00 -> t00:
    1:1:void dev.simee.composesample.MainActivityKt.StaticLabel(androidx.compose.runtime.Composer,int):112:112 -> m
    2:9:void dev.simee.composesample.MainActivityKt.StaticLabel(androidx.compose.runtime.Composer,int):113:120 -> m
    1:1:void dev.simee.composesample.MainActivityKt.Pulse(float,androidx.compose.runtime.Composer,int):140 -> k
    1:1:void dev.simee.composesample.MainActivityKt.Screen(int,androidx.compose.runtime.Composer,int):60:60 -> l
    1:3:void dev.simee.composesample.MainActivityKt.CounterLabel(int,androidx.compose.runtime.Composer,int):90:92 -> d
    1:3:void dev.simee.composesample.MainActivityKt.Unrelated(boolean,androidx.compose.runtime.Composer,int):200:202 -> d
    4:4:void dev.simee.composesample.MainActivityKt.PulseBar(float,androidx.compose.runtime.Composer,int):150:150 -> j
    4:4:void dev.simee.composesample.MainActivityKt.$r8$lambda$x(float):1:1 -> j
# {\"id\":\"com.android.tools.r8.synthesized\"}
    4:4:void dev.simee.composesample.MainActivityKt.AnimationSlot(boolean,androidx.compose.runtime.Composer,int):170 -> j
    5:5:void dev.simee.composesample.MainActivityKt.AnimationSlot(boolean,androidx.compose.runtime.Composer,int):171:171 -> j
# {\"id\":\"com.android.tools.r8.outline\"}
dev.simee.composesample.MainActivityKt$Screen$1 -> s00:
    1:1:void invoke(androidx.compose.runtime.Composer,int):65:65 -> a
";

    fn sample() -> Mapping {
        Mapping::parse(SAMPLE).expect("parse")
    }

    #[test]
    fn classes_and_their_source_files_are_read() {
        let m = sample();
        // Two classes merged into one name: the later line wins the reverse lookup, both the forward.
        assert_eq!(m.obfuscated_class("androidx.compose.runtime.GapComposer"), Some("uo"));
        assert_eq!(m.obfuscated_class("androidx.compose.runtime.Composer"), Some("uo"));
        assert_eq!(m.original_class("uo"), Some("androidx.compose.runtime.GapComposer"));
        assert_eq!(m.class("androidx.compose.runtime.GapComposer").and_then(|c| c.source_file.as_deref()), Some("GapComposer.kt"));
        assert_eq!(m.source_file("androidx.compose.runtime.LinkComposer"), "LinkComposer.java");
        assert_eq!(m.source_file("dev.simee.composesample.MainActivityKt"), "MainActivity.kt");
        assert_eq!(m.source_file("dev.simee.composesample.MainActivity"), "MainActivity.kt");
        assert_eq!(m.obfuscated_class("nope"), None);
    }

    #[test]
    fn the_runtimes_methods_are_found_under_their_minified_names() {
        let m = sample();
        let gap = "androidx.compose.runtime.GapComposer";
        assert_eq!(m.obfuscated_method(gap, "startRestartGroup", &["int"]), Some("U"));
        assert_eq!(m.obfuscated_method(gap, "skipToGroupEnd", &[]), Some("P"));
        // Overloads are told apart by their parameters, and an inlined frame is not the method.
        assert_eq!(m.obfuscated_method(gap, "startRestartGroup", &[]), None);
        assert_eq!(m.obfuscated_method(gap, "updateValue", &["java.lang.Object"]), None);
        assert_eq!(m.obfuscated_method(gap, "<init>", &["androidx.compose.runtime.Applier[]", "int"]), Some("<init>"));
        assert_eq!(m.obfuscated_method("androidx.compose.runtime.LinkComposer", "skipToGroupEnd", &[]), Some("b"));
        let fields = &m.class(gap).expect("class").members[..2];
        assert!(fields.iter().all(|f| f.params.is_none()));
        assert_eq!((fields[0].name.as_str(), fields[0].obfuscated.as_str()), ("reader", "a"));
    }

    #[test]
    fn a_residual_line_retraces_to_the_source_line() {
        let m = sample();
        let at = |class: &str, method: &str, line: Option<u32>| -> Vec<(String, String, String, Option<u32>)> {
            m.retrace(class, method, line, None).into_iter().map(|f| (f.class, f.method, f.file, f.line)).collect()
        };
        let main = "dev.simee.composesample.MainActivityKt".to_owned();
        let one = |method: &str, line: Option<u32>| vec![(main.clone(), method.to_owned(), "MainActivity.kt".to_owned(), line)];
        // A merged class's member is named with its source class; the file is that class's.
        assert_eq!(at("t00", "m", Some(1)), one("StaticLabel", Some(112)));
        // A range is offset from both starts; a single original line holds for the whole range.
        assert_eq!(at("t00", "m", Some(5)), one("StaticLabel", Some(116)));
        assert_eq!(at("t00", "k", Some(1)), one("Pulse", Some(140)));
        assert_eq!(at("t00", "l", Some(1)), one("Screen", Some(60)));
        // Inlined frames, the innermost first; the synthesized frame between them is dropped.
        assert_eq!(at("t00", "j", Some(4)), [one("PulseBar", Some(150)), one("AnimationSlot", Some(170))].concat());
        assert_eq!(at("t00", "j", Some(5)), one("AnimationSlot", Some(171)));
        // A line outside every range: the method, without a line.
        assert_eq!(at("t00", "l", Some(9)), one("Screen", None));
        assert_eq!(at("t00", "l", None), one("Screen", None));
        // A member line with no range covers any line, and the runtime's own frames have its file.
        assert_eq!(
            at("uo", "Q", Some(3)),
            [("androidx.compose.runtime.GapComposer".to_owned(), "skipCurrentGroup".to_owned(), "GapComposer.kt".to_owned(), Some(3))]
        );
        assert_eq!(at("uo", "U", Some(7)).len(), 2);
        assert_eq!(at("s00", "a", Some(1))[0].2, "MainActivity.kt");
        assert!(at("t00", "zz", Some(1)).is_empty() && at("nope", "a", Some(1)).is_empty());
    }

    #[test]
    fn overloads_sharing_a_name_and_lines_are_told_apart_by_signature() {
        let m = sample();
        let name = |sig: Option<&str>| m.retrace("t00", "d", Some(2), sig)[0].method.clone();
        assert_eq!(name(None), "CounterLabel");
        assert_eq!(name(Some("(ILuo;I)V")), "CounterLabel");
        assert_eq!(name(Some("(ZLuo;I)V")), "Unrelated");
        // A residual signature written by R8 is the one compared.
        assert_eq!(m.residual_signature(&m.class("androidx.compose.runtime.GapComposer").expect("c").members[7]), "()V");
        let f = &m.retrace("t00", "d", Some(2), None)[0];
        assert_eq!(
            (f.class_signature(), f.signature()),
            ("Ldev/simee/composesample/MainActivityKt;".to_owned(), "(ILandroidx/compose/runtime/Composer;I)V".to_owned())
        );
    }

    #[test]
    fn member_lines_in_every_form_parse() {
        let m = member("1:1:void foo.bar.Baz.qux():42:42 -> s").expect("member");
        assert_eq!(
            (m.original_class.as_deref(), m.name.as_str(), m.residual, m.original),
            (Some("foo.bar.Baz"), "qux", Some((1, 1)), Some((42, 42)))
        );
        let m = member("int outline() -> a").expect("member");
        assert_eq!((m.residual, m.original, m.params), (None, None, Some(vec![])));
        let m = member("void run(example.Foo):2 -> a").expect("member");
        assert_eq!((m.original, m.original_line(Some(9))), (Some((2, 2)), Some(2)));
        let m = member("3:5:java.lang.String[] names(int[],long) -> b").expect("member");
        assert_eq!((m.original_line(Some(4)), m.return_type.as_str()), (Some(4), "java.lang.String[]"));
        assert_eq!(m.params.as_deref(), Some(&["int[]".to_owned(), "long".to_owned()][..]));
        assert_eq!(member("0:65535:void foo():33:33 -> a").expect("member").original_line(Some(65000)), Some(33));
        assert_eq!(member("7:void one():10:12 -> c").expect("member").residual, Some((7, 7)));
        assert!(member("not a member").is_none() && member("void f(:x -> a").is_none() && member("void f():x -> a").is_none());
        assert_eq!(descriptor("java.lang.String[][]"), "[[Ljava/lang/String;");
        assert_eq!(method_descriptor(&["boolean".into(), "a.B".into()], "void"), "(ZLa/B;)V");
        assert_eq!(infer_source_file("a.b.Outer$Inner"), "Outer.java");
        assert_eq!(infer_source_file("a.b.MainKt$lambda$1"), "Main.kt");
        assert_eq!(infer_source_file("Kt"), "Kt.java");
    }

    #[test]
    fn metadata_in_any_quoting_is_read_and_unknown_ids_are_skipped() {
        assert_eq!(json_string("# {\"id\":\"sourceFile\",\"fileName\":\"A.kt\"}", "fileName"), Some("A.kt".into()));
        assert_eq!(json_string("# {'id':'com.android.tools.r8.synthesized'}", "id"), Some("com.android.tools.r8.synthesized".into()));
        assert_eq!(json_string("# { id: 'com.android.tools.r8.residualsignature', signature:'(Z)a' }", "signature"), Some("(Z)a".into()));
        // A key that is part of another word is not the key.
        assert_eq!(json_string("# {\"fileid\":\"x\",\"id\":\"y\"}", "id"), Some("y".into()));
        assert_eq!(json_string("# compiler: R8", "id"), None);
        let m = Mapping::parse("# {\"id\":\"future.thing\",\"x\":1}\na -> b:\n# {\"id\":\"future.thing\"}\n    void f() -> g\n")
            .expect("parse");
        assert_eq!(m.original_class("b"), Some("a"));
    }

    #[test]
    fn what_is_not_a_mapping_is_refused_with_its_line() {
        assert_eq!(Mapping::parse("").expect_err("empty"), "not an R8 mapping file: it names no class (`original -> obfuscated:`)");
        assert!(Mapping::parse("# only comments\n").is_err());
        assert_eq!(Mapping::parse("hello\n").expect_err("junk"), "mapping line 1: `hello`: not a class line");
        assert_eq!(
            Mapping::parse("    void f() -> a\n").expect_err("orphan"),
            "mapping line 1: `void f() -> a`: a member before any class"
        );
        assert_eq!(Mapping::parse("a -> b:\n    nonsense\n").expect_err("member"), "mapping line 2: `nonsense`: not a member line");
    }
}
