//! The framework's natives that nothing on this host implements (#5702), as a library of functions named as ART looks
//! a native up at its first call. Which are missing takes ART most of a second to find out, by reading every class of
//! the boot jars, so a run with no app in it says it once for a framework ([`crate::app::stubs`]).
//!
//! The list comes from the image's own class names, and the C made of it is compiled outside the sandbox: a name goes
//! into it only escaped to letters, digits and `_`.

use std::collections::HashMap;
use std::fmt::Write as _;

/// One native.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub class: String,
    pub name: String,
    /// `(I)J`, as JNI writes it.
    pub signature: String,
    /// Whether a long it answers is a pointer to a function that does nothing, and not 0.
    pub pointer: bool,
}

/// The most natives a list may have; Android 16 lacks 3,866.
const MOST: usize = 1 << 16;

/// The list `Natives.missingIn` writes: a line of class, name, signature and 0 or 1 for each, with tabs between.
pub fn parse(text: &str) -> Result<Vec<Missing>, String> {
    let bad = |line: &str| format!("not a native: {line:?}");
    let list = text.lines().map(|line| {
        let parts: Vec<&str> = line.split('\t').collect();
        let [class, name, signature, pointer @ ("0" | "1")] = parts[..] else { return Err(bad(line)) };
        if class.is_empty() || name.is_empty() || !signature.starts_with('(') || answer(signature).is_none() {
            return Err(bad(line));
        }
        Ok(Missing { class: class.into(), name: name.into(), signature: signature.into(), pointer: pointer == "1" })
    });
    let list = list.take(MOST + 1).collect::<Result<Vec<_>, _>>()?;
    if list.is_empty() || list.len() > MOST {
        return Err(format!("a list of {} natives", list.len()));
    }
    Ok(list)
}

/// The first letter of what a native answers.
fn answer(signature: &str) -> Option<char> {
    signature.rsplit_once(')')?.1.chars().next()
}

/// A part of a native's symbol, as JNI's specification escapes it.
fn escaped(text: &str) -> String {
    let mut out = String::new();
    for unit in text.encode_utf16() {
        match u8::try_from(unit).map(char::from) {
            Ok('/' | '.') => out.push('_'),
            Ok('_') => out.push_str("_1"),
            Ok(';') => out.push_str("_2"),
            Ok('[') => out.push_str("_3"),
            Ok(c) if c.is_ascii_alphanumeric() => out.push(c),
            _ => write!(out, "_0{unit:04x}").expect("a string takes it"),
        }
    }
    out
}

/// The library's C. ART asks for the name alone before the one with the arguments, so only a native whose name another
/// missing one of its class shares gets those. A function's number is its place in the list; `simee_calls` counts by it.
pub fn source(list: &[Missing]) -> String {
    let mut named: HashMap<(&str, &str), usize> = HashMap::new();
    for m in list {
        *named.entry((&m.class, &m.name)).or_default() += 1;
    }
    let mut c = format!(
        "#include <stdint.h>\n\
         #define EXPORT __attribute__((visibility(\"default\")))\n\
         EXPORT unsigned simee_calls[{}];\n\
         EXPORT void *simee_nothing;\n\
         #define HIT(n) __atomic_fetch_add(&simee_calls[n], 1, __ATOMIC_RELAXED)\n\
         #define Z(n, s) EXPORT int64_t Java_##s(void) {{ HIT(n); return 0; }}\n\
         #define P(n, s) EXPORT int64_t Java_##s(void) {{ HIT(n); return (int64_t)(uintptr_t)simee_nothing; }}\n\
         #define D(n, s) EXPORT double Java_##s(void) {{ HIT(n); return 0; }}\n",
        list.len()
    );
    for (n, m) in list.iter().enumerate() {
        let mut symbol = format!("{}_{}", escaped(&m.class), escaped(&m.name));
        if named[&(m.class.as_str(), m.name.as_str())] > 1 {
            let arguments = m.signature[1..].rsplit_once(')').map_or("", |(a, _)| a);
            write!(symbol, "__{}", escaped(arguments)).expect("a string takes it");
        }
        // A float's zero is a double's: the same register.
        let kind = match answer(&m.signature) {
            Some('J') if m.pointer => 'P',
            Some('F' | 'D') => 'D',
            _ => 'Z',
        };
        writeln!(c, "{kind}({n}, {symbol})").expect("a string takes it");
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_native_is_named_as_art_looks_it_up() {
        let list = "android.a.B$C\tnative_do\t(I)V\t1\n\
                    android.a.B\topen\t(Ljava/lang/String;[J)J\t1\n\
                    android.a.B\topen\t()J\t0\n\
                    android.a.B\tscale\t()F\t1\n\
                    android.a.Ü\thandle\t()J\t1\n";
        let list = parse(list).expect("a list");
        let c = source(&list);
        let made: Vec<&str> = c.lines().skip(8).collect();
        let want = [
            "Z(0, android_a_B_00024C_native_1do)",
            "P(1, android_a_B_open__Ljava_lang_String_2_3J)",
            "Z(2, android_a_B_open__)",
            "D(3, android_a_B_scale)",
            "P(4, android_a__000dc_handle)",
        ];
        assert_eq!(made, want);
        assert!(c.contains("simee_calls[5]"));
    }

    #[test]
    fn nothing_in_a_name_is_c() {
        let list = parse("a.B)\"; system(\"x\tm*/\t()V\t0\n").expect("a list");
        let c = source(&list);
        let line = c.lines().last().expect("a line");
        assert!(line[2..line.len() - 1].chars().all(|c| c.is_ascii_alphanumeric() || "_, ".contains(c)), "{line}");
    }

    #[test]
    fn a_list_that_is_not_one_is_refused() {
        for text in
            ["", "a\tb\t()V\n", "a\tb\t()V\t2\n", "a\tb\tV\t0\n", "a\tb\t()\t0\n", "a\tb\t(V\t0\n", "\tb\t()V\t0\n", "a\tb\t()V\t0\tc\n"]
        {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert!(parse(&"a\tb\t()V\t0\n".repeat(MOST + 1)).is_err());
    }
}
