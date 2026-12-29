//! Builds every helper simee uses in a simulator into a directory, as a release ships them (#3666):
//!
//!     cargo run -p simee-api --example ios_helpers -- target/ios-helpers
//!
//! Prints each file. A helper that can't be built is named on stderr and left out: simee builds it
//! on first use. Fails when none could be.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let Some(out) = std::env::args_os().nth(1) else {
        eprintln!("usage: ios_helpers OUT_DIR");
        return ExitCode::from(2);
    };
    match simee_api::write_ios_helpers(std::path::Path::new(&out)) {
        Ok((files, failed)) => {
            files.iter().for_each(|f| println!("{}", f.display()));
            failed.iter().for_each(|why| eprintln!("not built: {why}"));
            if files.is_empty() { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the simulator helpers are built on a Mac");
}
