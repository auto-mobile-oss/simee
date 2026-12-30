//! Counts the A64 instructions of an installed Android system image (docs/research/arm64-coverage.md).

mod compare;
mod corpus;
mod extract;
mod forms;
mod object;
mod second;
#[path = "../../tests/text/mod.rs"]
mod text;

use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["extract", image, out] => extract::run(Path::new(image), Path::new(out)),
        ["compare", words, llvm, aliased] => compare::run(Path::new(words), Path::new(llvm), Path::new(aliased)),
        ["yaxpeax", words, llvm, aliased] => second::compare(Path::new(words), Path::new(llvm), Path::new(aliased)),
        ["sweep", threads] => {
            second::sweep(threads.parse()?);
            Ok(())
        }
        ["forms", words, out] => forms::run(Path::new(words), Path::new(out)),
        ["corpus", words, llvm, aliased, out] => corpus::write(Path::new(words), Path::new(llvm), Path::new(aliased), Path::new(out)),
        ["object", words] => object::write(Path::new(words)),
        ["neighbors", image, out, count] => object::neighbors(Path::new(image), Path::new(out), count.parse()?),
        ["random", out, count, seed] => object::random(Path::new(out), count.parse()?, seed.parse()?),
        _ => Err("usage: a64_coverage extract IMAGE_DIR OUT | object OUT | compare OUT LLVM LLVM_ALIASES | random OUT COUNT SEED | neighbors OUT OUT2 COUNT | forms OUT TSV | yaxpeax OUT LLVM LLVM_ALIASES | sweep THREADS | corpus OUT2 LLVM LLVM_ALIASES TSV".into()),
    }
}
