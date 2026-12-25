//! Temporary: runs the tests with one mistake at a time in the sources, and says which fail.

use std::fs;
use std::process::Command;

const MISTAKES: [(&str, &str, &str, &str); 2] =
    [("none", "table.rs", "", ""), ("page 0 in an empty place", "known.rs", "(of == page && id.0 != 0)", "(of == page)")];

#[test]
#[ignore = "changes the sources"]
fn planted_mistakes() {
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src/");
    for (name, file, from, to) in MISTAKES {
        let path = format!("{src}{file}");
        let old = fs::read_to_string(&path).expect("a source");
        if !from.is_empty() {
            assert_eq!(old.matches(from).count(), 1, "{name}");
            fs::write(&path, old.replace(from, to)).expect("written");
        }
        let out = Command::new("timeout")
            .args(["200", "cargo", "test", "-q", "--locked", "--lib"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .env("CARGO_TARGET_DIR", std::env::temp_dir().join("planted"))
            .output()
            .expect("cargo");
        fs::write(&path, old).expect("written");
        println!("planted: {name}: {}", out.status);
        let said = [out.stdout, out.stderr].concat();
        for line in String::from_utf8_lossy(&said).lines() {
            if line.contains("test result") || line.contains("panicked at") || line.starts_with("error") {
                println!("planted:   {line}");
            }
        }
    }
}
