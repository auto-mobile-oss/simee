//! What bionic and glibc agree on, for the loader on x86-64 Linux (#5573; docs/research/elfload-abi.md).
//!
//! `abi/names.tsv` gives each name of `bionic::find` a class, and the tests here check the class against the
//! numbers in `abi/*.tsv`: a function is "same" only when every structure and constant that goes through it has
//! the same size, alignment, offsets and values on both sides. The numbers come from `abi/probe.sh`: glibc by
//! running `probe.c` here, bionic by compiling it against the NDK's headers (an NDK program runs only on Android).
//! This file reads files and loads nothing of the loader, so it runs on any host; the one test that compiles
//! `probe.c` runs where glibc is the C library.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

type Rows = BTreeMap<(String, String), (i64, i64)>;

fn crate_file(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn text(path: &str) -> String {
    fs::read_to_string(crate_file(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn rows(path: &str) -> Rows {
    let mut rows = Rows::new();
    for line in text(path).lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [kind, name, a, b] = f[..] else { panic!("{path}: a row is not four columns: {line:?}") };
        let number = |s: &str| s.parse::<i64>().unwrap_or_else(|_| panic!("{path}: {s:?} is not a number"));
        assert!(rows.insert((kind.into(), name.into()), (number(a), number(b))).is_none(), "{path}: {name} twice");
    }
    rows
}

/// One side's numbers for `glibc.tsv`, `bionic-x86_64.tsv` and `bionic-aarch64.tsv`.
struct Abi {
    glibc: Rows,
    bionic: Rows,
    arm64: Rows,
}

fn abi() -> Abi {
    Abi { glibc: rows("abi/glibc.tsv"), bionic: rows("abi/bionic-x86_64.tsv"), arm64: rows("abi/bionic-aarch64.tsv") }
}

/// The rows of one type: its size row and its `type.field` rows. Empty for a name that isn't a type.
fn of_type<'a>(rows: &'a Rows, id: &str) -> Vec<(&'a str, (i64, i64))> {
    let fields = format!("{id}.");
    rows.iter().filter(|((k, n), _)| k != "const" && (n == id || n.starts_with(&fields))).map(|((_, n), v)| (n.as_str(), *v)).collect()
}

/// The rows of one group of constants.
fn of_group<'a>(rows: &'a Rows, group: &str) -> Vec<(&'a str, (i64, i64))> {
    let names = format!("{group}.");
    rows.iter().filter(|((k, n), _)| k == "const" && n.starts_with(&names)).map(|((_, n), v)| (n.as_str(), *v)).collect()
}

impl Abi {
    /// Whether one `through` entry of `names.tsv` holds: `#group` (every value equal), `type:opaque` (the library only
    /// passes it to functions, so glibc's object must fit where bionic's is), or `type` (size, alignment and every
    /// field's offset and size equal, because the library reads the fields).
    fn agrees(&self, token: &str) -> bool {
        if let Some(group) = token.strip_prefix('#') {
            let (g, b) = (of_group(&self.glibc, group), of_group(&self.bionic, group));
            assert!(!g.is_empty(), "{token}: no such group in constants.def");
            return g == b;
        }
        if let Some(id) = token.strip_suffix(":opaque") {
            let (g, b) = (self.glibc.get(&("size".into(), id.into())), self.bionic.get(&("size".into(), id.into())));
            let (Some(&(gs, ga)), Some(&(bs, ba))) = (g, b) else { panic!("{token}: no such type in layouts.def") };
            return gs <= bs && ga <= ba;
        }
        let (g, b) = (of_type(&self.glibc, token), of_type(&self.bionic, token));
        assert!(!g.is_empty(), "{token}: no such type in layouts.def");
        g == b
    }
}

struct Entry {
    name: String,
    class: String,
    glibc: String,
    through: Vec<String>,
    basis: String,
}

fn entries() -> Vec<Entry> {
    text("abi/names.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 6, "a row of names.tsv has six columns: {l:?}");
            let through = if f[3] == "-" { vec![] } else { f[3].split(' ').map(String::from).collect() };
            Entry { name: f[0].into(), class: f[1].into(), glibc: f[2].into(), through, basis: f[4].into() }
        })
        .collect()
}

/// The names of `bionic::find`'s table, as the source writes them, and of the functions written for Linux
/// (`os/linux/bionic/mod.rs`) and of the NDK's libraries (`ndk.rs`), whose `__tls_get_addr` is the one name that Android's arm64 libraries don't import.
fn source_names() -> BTreeSet<String> {
    let mut found = names_in(&text("src/bionic/mod.rs"), "Some(names! {", "\n    })");
    found.extend(names_in(&text("src/os/linux/bionic/mod.rs"), "Some(names! {", "\n    })"));
    // The NDK's own libraries, which both hosts answer alike.
    found.extend(names_in(&text("src/ndk.rs"), "Some(names! {", "\n    })"));
    found
}

fn names_in(source: &str, start: &str, end: &str) -> BTreeSet<String> {
    let table = source.split(start).nth(1).and_then(|t| t.split(end).next()).expect("a `names!` table");
    let mut found = BTreeSet::new();
    for line in table.lines() {
        let line = line.split("//").next().unwrap_or_default();
        let mut rest = line;
        while let Some(at) = rest.find("b\"") {
            let after = &rest[at + 2..];
            let Some(end) = after.find('"') else { break };
            let (name, tail) = (&after[..end], &after[end + 1..]);
            if tail.trim_start().starts_with("=>") {
                found.insert(name.to_string());
            }
            rest = tail;
        }
    }
    found
}

#[test]
fn every_name_of_the_table_has_a_class_and_nothing_else_does() {
    let (source, tagged): (BTreeSet<String>, BTreeSet<String>) =
        (source_names(), entries().into_iter().map(|e| e.name).filter(|n| !n.ends_with('*') && !n.ends_with(":*")).collect());
    let untagged: Vec<_> = source.difference(&tagged).collect();
    let gone: Vec<_> = tagged.difference(&source).collect();
    assert!(untagged.is_empty(), "names with no class in abi/names.tsv: {untagged:?}");
    assert!(gone.is_empty(), "rows of abi/names.tsv whose name is no longer in bionic::find: {gone:?}");
    assert!(source.len() > 700, "the parse of find's table found only {} names", source.len());
}

#[test]
fn the_families_find_answers_by_prefix_are_listed() {
    let source = text("src/bionic/mod.rs");
    let listed = entries();
    for (prefix, row) in [("b\"AMEDIAFORMAT_KEY_\"", "AMEDIAFORMAT_KEY_*"), ("b\"SL_IID_\"", "SL_IID_*"), ("zlib::find", "zlib:*")] {
        assert!(source.contains(prefix), "find no longer answers {prefix}: drop the row {row}");
        assert!(listed.iter().any(|e| e.name == row), "find answers {prefix}: add a row {row} to abi/names.tsv");
    }
}

#[test]
fn rows_are_well_formed_and_classes_follow_the_measurements() {
    let abi = abi();
    for e in entries() {
        let name = &e.name;
        assert!(["same", "struct", "shim", "ours", "missing"].contains(&e.class.as_str()), "{name}: class {:?}", e.class);
        assert!(["yes", "no"].contains(&e.glibc.as_str()), "{name}: glibc column {:?}", e.glibc);
        assert!(["measured", "read"].contains(&e.basis.as_str()), "{name}: basis {:?}", e.basis);
        let failing: Vec<&String> = e.through.iter().filter(|t| !abi.agrees(t)).collect();
        let layouts: Vec<&&String> = failing.iter().filter(|t| !t.starts_with('#')).collect();
        match e.class.as_str() {
            "same" => {
                assert_eq!(e.glibc, "yes", "{name}: `same` is a function glibc has");
                assert!(failing.is_empty(), "{name}: `same`, but {failing:?} differ between bionic and glibc: make it `struct` or `shim`");
            }
            "struct" => assert!(
                !layouts.is_empty(),
                "{name}: `struct` needs a structure that differs, and {:?} agree: make it `same` or `shim`",
                e.through
            ),
            "missing" => assert_eq!(e.glibc, "no", "{name}: glibc has it, so it is not `missing`"),
            _ => {}
        }
        // `measured` means a structure or constant of `through` was compared; a `ours` or `missing` row compares none.
        let compared = !e.through.is_empty() && matches!(e.class.as_str(), "same" | "struct" | "shim");
        assert_eq!(e.basis == "measured", compared, "{name}: basis {} with through {:?} and class {}", e.basis, e.through, e.class);
    }
}

#[test]
fn the_three_files_of_numbers_list_the_same_rows() {
    let abi = abi();
    let keys = |r: &Rows| r.keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&abi.glibc), keys(&abi.bionic), "glibc.tsv and bionic-x86_64.tsv list other rows: run abi/probe.sh");
    assert_eq!(keys(&abi.glibc), keys(&abi.arm64), "glibc.tsv and bionic-aarch64.tsv list other rows: run abi/probe.sh");
}

/// The committed numbers for glibc are what this host's glibc says: they are the evidence a `same` stands on.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn glibc_rows_are_what_this_hosts_glibc_prints() {
    use std::process::Command;
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("abi-probe");
    let build = Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".into()))
        .args(["-std=gnu11", "-DPRINT", "-w", "-I"])
        .arg(crate_file("abi"))
        .arg("-o")
        .arg(&out)
        .arg(crate_file("abi/probe.c"))
        .output()
        .expect("a C compiler (cc)");
    assert!(build.status.success(), "probe.c does not build: {}", String::from_utf8_lossy(&build.stderr));
    let ran = Command::new(&out).output().expect("the probe runs");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        text("abi/glibc.tsv"),
        "this host's glibc prints other numbers than abi/glibc.tsv: run abi/probe.sh"
    );
}

macro_rules! type_test {
    ($test:ident, $id:literal, glibc $gs:literal, bionic $bs:literal, $opinion:ident) => {
        #[test]
        fn $test() {
            let abi = abi();
            let size = |r: &Rows| r[&("size".to_string(), $id.to_string())].0;
            assert_eq!((size(&abi.glibc), size(&abi.bionic)), ($gs, $bs), "{}: size on glibc and on bionic x86-64", $id);
            let token = if stringify!($opinion) == "opaque" { format!("{}:opaque", $id) } else { $id.to_string() };
            let agree = abi.agrees(&token);
            assert_eq!(agree, stringify!($opinion) != "differs", "{token}: do glibc's and bionic's agree? ({})", stringify!($opinion));
        }
    };
}

// What a structure goes through decides the class of its functions. Each of these was asked for by name; the first
// column is the size on glibc, the second on bionic x86-64, and the last says what `agrees` answers for the type.
type_test!(sigset_t_is_8_bytes_on_bionic_and_128_on_glibc, "sigset_t", glibc 128, bionic 8, differs);
type_test!(sigaction_has_another_order_and_size, "sigaction", glibc 152, bionic 32, differs);
type_test!(addrinfo_swaps_ai_addr_and_ai_canonname, "addrinfo", glibc 48, bionic 48, differs);
type_test!(pthread_attr_t_is_opaque_and_fits, "pthread_attr_t", glibc 56, bionic 56, opaque);
type_test!(sem_t_is_32_bytes_on_glibc_and_16_on_bionic, "sem_t", glibc 32, bionic 16, differs);
type_test!(jmp_buf_is_200_bytes_on_glibc_and_88_on_bionic, "jmp_buf", glibc 200, bionic 88, differs);
type_test!(regex_t_differs, "regex_t", glibc 64, bionic 32, differs);
type_test!(glob_t_differs, "glob_t", glibc 72, bionic 88, differs);
type_test!(fpos_t_is_16_bytes_on_glibc_and_8_on_bionic, "fpos_t", glibc 16, bionic 8, differs);
type_test!(termios_is_60_bytes_on_glibc_and_36_on_bionic, "termios", glibc 60, bionic 36, differs);
type_test!(ucontext_t_differs, "ucontext_t", glibc 968, bionic 816, differs);
// The same on x86-64, measured: the table keeps them `same`.
type_test!(lconv_is_the_same, "lconv", glibc 96, bionic 96, same);
type_test!(passwd_is_the_same, "passwd", glibc 48, bionic 48, same);
type_test!(utsname_is_the_same, "utsname", glibc 390, bionic 390, same);
type_test!(statvfs_is_the_same, "statvfs", glibc 112, bionic 112, same);
type_test!(stat_is_the_same_on_x86_64, "stat", glibc 144, bionic 144, same);
type_test!(epoll_event_is_packed_on_both, "epoll_event", glibc 12, bionic 12, same);

/// Same size, but glibc's alignment is 4 and bionic's 1: an object may sit where glibc's functions would read it misaligned.
#[test]
fn mbstate_t_has_the_size_and_not_the_alignment() {
    let abi = abi();
    let at = |r: &Rows| r[&("size".to_string(), "mbstate_t".to_string())];
    assert_eq!((at(&abi.glibc), at(&abi.bionic)), ((8, 4), (8, 1)));
    assert!(!abi.agrees("mbstate_t:opaque"));
}

/// The two mutexes' object is as large and not as aligned: bionic's is 4-aligned, glibc's 8.
#[test]
fn pthread_mutex_t_is_not_aligned_as_glibc_wants() {
    let abi = abi();
    let at = |r: &Rows| r[&("size".to_string(), "pthread_mutex_t".to_string())];
    assert_eq!((at(&abi.glibc), at(&abi.bionic)), ((40, 8), (40, 4)));
    assert!(!abi.agrees("pthread_mutex_t:opaque"));
}

#[test]
fn addrinfo_fields_are_swapped() {
    let abi = abi();
    let at = |r: &Rows, f: &str| r[&("off".to_string(), format!("addrinfo.{f}"))].0;
    assert_eq!((at(&abi.glibc, "ai_addr"), at(&abi.glibc, "ai_canonname")), (24, 32));
    assert_eq!((at(&abi.bionic, "ai_addr"), at(&abi.bionic, "ai_canonname")), (32, 24));
}

/// The loader's arm64 code writes these as arm64's bionic has them; x86-64's bionic differs, so shared code may not.
#[test]
fn bionic_differs_between_its_two_cpus_where_the_arm64_loader_hard_codes_one() {
    let abi = abi();
    let at = |r: &Rows, k: &str, n: &str| r[&(k.to_string(), n.to_string())];
    assert_eq!((at(&abi.bionic, "size", "stat").0, at(&abi.arm64, "size", "stat").0), (144, 128));
    assert_eq!((at(&abi.bionic, "off", "stat.st_mode").0, at(&abi.arm64, "off", "stat.st_mode").0), (24, 16));
    assert_eq!((at(&abi.bionic, "size", "jmp_buf").0, at(&abi.arm64, "size", "jmp_buf").0), (88, 256));
    assert_eq!((at(&abi.bionic, "size", "epoll_event").0, at(&abi.arm64, "size", "epoll_event").0), (12, 16));
    assert_eq!((at(&abi.bionic, "const", "open.O_DIRECTORY").0, at(&abi.arm64, "const", "open.O_DIRECTORY").0), (65536, 16384));
    assert_eq!((at(&abi.bionic, "const", "open.O_DIRECT").0, at(&abi.arm64, "const", "open.O_DIRECT").0), (16384, 65536));
}

/// glibc's `O_LARGEFILE` is 0 and bionic's is 0x8000; the x86-64 kernel accepts the flag on a 64-bit open and ignores it,
/// so a library's `open` can pass it on. It has its own group so `open` keeps a class by the other flags.
#[test]
fn o_largefile_is_the_one_open_flag_that_differs() {
    let abi = abi();
    assert!(abi.agrees("#open"));
    assert!(!abi.agrees("#openlf"));
}
