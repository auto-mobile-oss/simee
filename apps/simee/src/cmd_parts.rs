//! `Cmd`'s clap parser, one function per command instead of one for all of them.
//!
//! `#[derive(Subcommand)]` builds every variant's arguments in one function. A debug build gives each
//! step of each argument its own stack slot, so that function's frame grew with every option any command
//! got: 7.8 MB in December 2026, with 8 MiB of stack to run on. [`split_subcommands`] takes the same enum,
//! clap attributes and all, and derives a parser for each variant on its own (an enum of that one variant),
//! then joins them: a frame holds one command's arguments, and a new command adds none. What clap gets is the
//! same `Command`, built in the same order, so help, completions and errors are too.
//!
//! `cargo fmt` leaves the body of a macro call with braces alone, so `scripts/lint.sh cmd-enum` checks the
//! enum's format; a finding is fixed by hand.

use clap::error::ErrorKind;
use clap::{ArgMatches, Command, Error};

/// One command of `T`: what clap derived for the enum that holds only this variant.
pub(crate) struct Part<T> {
    pub augment: fn(Command) -> Command,
    pub augment_for_update: fn(Command) -> Command,
    /// Whether the part parses this name. An `external_subcommand` variant says yes to every one.
    pub has: fn(&str) -> bool,
    pub parse: fn(&mut ArgMatches) -> Result<T, Error>,
}

impl<T> Part<T> {
    /// Whether this is the `external_subcommand` variant: no command is named "".
    fn is_external(&self) -> bool {
        (self.has)("")
    }
}

/// The value of the command in `matches`, from the part that declared it. clap keeps an external
/// command's arguments under the id "", and `simee -- list` is one although `list` is a command here.
pub(crate) fn parse<T>(parts: &[Part<T>], matches: &mut ArgMatches) -> Result<T, Error> {
    let Some((name, sub)) = matches.subcommand() else {
        return Err(Error::raw(ErrorKind::MissingSubcommand, "a subcommand is required but one was not provided"));
    };
    let named = if sub.contains_id("") { None } else { parts.iter().find(|p| !p.is_external() && (p.has)(name)) };
    match named.or_else(|| parts.iter().find(|p| p.is_external())) {
        Some(part) => (part.parse)(matches),
        None => Err(Error::raw(ErrorKind::InvalidSubcommand, format!("the subcommand '{name}' wasn't recognized"))),
    }
}

/// Declares the enum without its clap attributes and implements `clap::Subcommand` for it, as
/// `#[derive(Subcommand)]` on it would, from one [`Part`] per variant. Variants may be a name alone, have
/// named fields, or hold one value. Attributes on the enum itself are refused. A `#[cfg]` on a variant or
/// a field works where it holds and fails to compile where it doesn't: it never drops one silently.
///
/// Two differences from the derive, neither of which `Cmd` meets: updating an existing value replaces it
/// whole (nothing calls that), and the name of a command in a `#[command(flatten)]` variant would, after
/// `--`, go to the external variant.
macro_rules! split_subcommands {
    (enum $cmd:ident { $($body:tt)* }) => {
        $crate::cmd_parts::split_subcommands! { @plain $cmd { $($body)* } }
        $crate::cmd_parts::split_subcommands! { @clap $cmd { $($body)* } }
    };

    // The enum the rest of the program matches on.
    (@plain $cmd:ident { $(
        $(#[$($attr:tt)*])*
        $variant:ident
        $({ $( $(#[$($field_attr:tt)*])* $field:ident : $ty:ty ),* $(,)? })?
        $(( $value:ty ))?
    ),* $(,)? }) => {
        // As under clap's derive, whose update function reads every field: a flag kept only for old scripts is
        // read by nothing else.
        #[allow(dead_code)]
        enum $cmd { $( $variant $({ $($field: $ty),* })? $(( $value ))? ),* }
    };

    // Its parser. The variants go to clap's derive as the tokens they are.
    (@clap $cmd:ident { $(
        $(#[$($attr:tt)*])*
        $variant:ident
        $({ $($fields:tt)* })?
        $(( $($value:tt)* ))?
    ),* $(,)? }) => {
        impl $cmd {
            const PARTS: &'static [$crate::cmd_parts::Part<$cmd>] = &[ $( {
                #[derive(::clap::Subcommand)]
                enum One {
                    $(#[$($attr)*])*
                    $variant $({ $($fields)* })? $(( $($value)* ))?
                }
                fn parse(matches: &mut ::clap::ArgMatches) -> ::std::result::Result<$cmd, ::clap::Error> {
                    let one = <One as ::clap::FromArgMatches>::from_arg_matches_mut(matches)?;
                    Ok($crate::cmd_parts::split_subcommands!(
                        @into $cmd one $variant $({ $($fields)* })? $(( $($value)* ))?
                    ))
                }
                $crate::cmd_parts::Part {
                    augment: <One as ::clap::Subcommand>::augment_subcommands,
                    augment_for_update: <One as ::clap::Subcommand>::augment_subcommands_for_update,
                    has: <One as ::clap::Subcommand>::has_subcommand,
                    parse,
                }
            } ),* ];
        }

        impl ::clap::FromArgMatches for $cmd {
            fn from_arg_matches(matches: &::clap::ArgMatches) -> ::std::result::Result<Self, ::clap::Error> {
                <Self as ::clap::FromArgMatches>::from_arg_matches_mut(&mut matches.clone())
            }
            fn from_arg_matches_mut(matches: &mut ::clap::ArgMatches) -> ::std::result::Result<Self, ::clap::Error> {
                $crate::cmd_parts::parse(Self::PARTS, matches)
            }
            fn update_from_arg_matches(&mut self, matches: &::clap::ArgMatches) -> ::std::result::Result<(), ::clap::Error> {
                *self = <Self as ::clap::FromArgMatches>::from_arg_matches(matches)?;
                Ok(())
            }
        }

        impl ::clap::Subcommand for $cmd {
            fn augment_subcommands(command: ::clap::Command) -> ::clap::Command {
                Self::PARTS.iter().fold(command, |command, part| (part.augment)(command))
            }
            fn augment_subcommands_for_update(command: ::clap::Command) -> ::clap::Command {
                Self::PARTS.iter().fold(command, |command, part| (part.augment_for_update)(command))
            }
            fn has_subcommand(name: &str) -> bool {
                Self::PARTS.iter().any(|part| (part.has)(name))
            }
        }
    };

    // A variant of `One` as the same variant of the whole enum.
    (@into $cmd:ident $one:ident $variant:ident { $( $(#[$($field_attr:tt)*])* $field:ident : $ty:ty ),* $(,)? }) => {{
        let One::$variant { $($field),* } = $one;
        $cmd::$variant { $($field),* }
    }};
    (@into $cmd:ident $one:ident $variant:ident ( $ty:ty )) => {{
        let One::$variant(value) = $one;
        $cmd::$variant(value)
    }};
    (@into $cmd:ident $one:ident $variant:ident) => {{
        let One::$variant = $one;
        $cmd::$variant
    }};
}
pub(crate) use split_subcommands;

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;
    use clap::{CommandFactory, Parser};

    use crate::{Cli, Cmd};

    /// What parsing may use here: a quarter of the 8 MiB `.cargo/config.toml` gives, and what a Rust thread
    /// gets by default. A command's own function takes about 9 KB per argument in a debug build.
    const STACK: usize = 2 << 20;
    const CHILD: &str = "SIMEE_TEST_PARSER_STACK_CHILD";
    const DONE: &str = "parsed within the stack";

    /// A thread that overflows its stack ends the whole process, so the parsing is done in a child process: this
    /// test again, with `CHILD` set.
    #[test]
    fn the_parser_needs_little_stack() {
        if std::env::var_os(CHILD).is_some() {
            let parses = || {
                let kind = |args: &[&str]| Cli::try_parse_from(args).err().map(|e| e.kind());
                assert_eq!(kind(&["simee", "list", "--json"]), None);
                assert_eq!(kind(&["simee", "tooling", "xcode", "--help"]), Some(ErrorKind::DisplayHelp));
                assert_eq!(kind(&["simee", "boot", "--no-such-flag"]), Some(ErrorKind::UnknownArgument));
                Cli::command().build();
                // Every argument of the command with the most of them, into a value.
                let boot = "simee boot d --env A=b --shaped --timeout 1 --settle --settle-timeout 2 --settle-cpu all --profile slim \
                            --audio --camera-back a --camera-front b --balloon --balloon-mib 3 --cold --wipe-data --gpu auto \
                            --memory-mb 4 --cores 5 --companions --admission wait --admission-timeout 6 --ready ui";
                let cli = Cli::try_parse_from(boot.split_whitespace()).expect("a valid boot");
                assert!(matches!(cli.command, Cmd::Boot { cores: Some(5), admission_timeout: Some(6), ready: Some(r), .. } if r == "ui"));
            };
            std::thread::Builder::new().stack_size(STACK).spawn(parses).expect("a thread").join().expect("the parses");
            println!("{DONE}");
            return;
        }
        let module = module_path!().split_once("::").expect("a module of the crate").1;
        let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args([&format!("{module}::the_parser_needs_little_stack"), "--exact", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("the test binary runs");
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(
            out.status.success() && stdout.contains(DONE),
            "building simee's command line failed in a thread with {} KB of stack ({}). If it overflowed, one function's \
             frame holds too many arguments: give a command with many options, or a nested enum of commands, `Args` \
             structs of its own (apps/simee/src/cmd_parts.rs says why).\n{stdout}\n{stderr}",
            STACK / 1024,
            out.status
        );
    }

    #[test]
    fn a_name_no_command_has_goes_to_the_external_variant() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.command);
        assert!(matches!(parse(&["simee", "no-such-command", "--x"]), Ok(Cmd::External(a)) if a == ["no-such-command", "--x"]));
        // Declared after the external variant, and still itself.
        assert!(matches!(parse(&["simee", "transcode-worker"]), Ok(Cmd::TranscodeWorker { id: None })));
        assert!(matches!(parse(&["simee", "transcode-worker", "rec-1"]), Ok(Cmd::TranscodeWorker { id: Some(id) }) if id == "rec-1"));
    }

    /// After `--` clap takes even a command's name as an external one.
    #[test]
    fn a_command_after_two_dashes_is_external() {
        let command = Cli::try_parse_from(["simee", "--", "list", "--json"]).map(|c| c.command);
        assert!(matches!(command, Ok(Cmd::External(a)) if a == ["list", "--json"]));
    }

    #[test]
    fn no_command_is_an_error() {
        let kind = Cli::try_parse_from(["simee", "--verbose"]).err().map(|e| e.kind());
        assert_eq!(kind, Some(ErrorKind::MissingSubcommand));
    }
}
