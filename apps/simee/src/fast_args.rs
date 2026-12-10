//! The hot automation commands in their plain form, parsed without clap (#3017).
//!
//! A script runs one `simee` process per step, and `Cli::parse_from` builds every subcommand's
//! arguments before it looks at one: about 2 ms of a forwarded `screenshot`'s 6.6 ms on a Linux VM
//! (docs/benchmarks.md "CLI cold start"). A command here with only its positional arguments, no
//! flag anywhere and nothing clap would refuse, gets the same [`Cli`] clap would give, without
//! the tree; anything else (a flag, `--help`, a value that doesn't parse, a missing or extra
//! argument, an argument that isn't UTF-8) returns `None` and goes to clap, so errors and help
//! are clap's. A test checks every form against clap.
use std::ffi::OsString;

use crate::{Cli, Cmd};

/// The [`Cli`] clap would parse from `args` (the program first), when they are one of the forms
/// above; `owner_env` is `SIMEE_LEASE_OWNER`, which clap reads for `--owner`.
pub(crate) fn parse(args: &[OsString], owner_env: Option<OsString>) -> Option<Cli> {
    // Set but empty or not UTF-8: left to clap.
    let owner = match owner_env {
        None => None,
        Some(o) => Some(o.into_string().ok().filter(|o| !o.is_empty())?),
    };
    let args: Vec<&str> = args.iter().skip(1).map(|a| a.to_str()).collect::<Option<_>>()?;
    // A lone `-` is a value to clap (`screenshot <device> -`); anything else starting with `-` is a
    // flag, or a negative number clap would take for one.
    if args.iter().any(|a| a.starts_with('-') && *a != "-") {
        return None;
    }
    let s = |a: &str| a.to_owned();
    // A positional `f64` goes through `FromStr`, as clap's parser for it does.
    let f = |a: &str| a.parse::<f64>().ok();
    let main = || "main".to_owned();
    let command = match args.as_slice() {
        ["screenshot", device, path] => Cmd::Screenshot {
            device: s(device),
            path: s(path),
            display: main(),
            scale: None,
            max_size: None,
            format: None,
            quality: None,
            simulate: None,
            severity: None,
            backend: None,
        },
        ["tap", device, x, y] => Cmd::Tap { device: s(device), x: f(x)?, y: f(y)?, hold: None, display: main() },
        ["swipe", device, x1, y1, x2, y2] => Cmd::Swipe {
            device: s(device),
            x1: f(x1)?,
            y1: f(y1)?,
            x2: f(x2)?,
            y2: f(y2)?,
            duration: 300,
            settle: false,
            display: main(),
            edge: None,
        },
        ["button", device, button] => Cmd::Button { device: s(device), button: s(button), hold: None },
        ["type", device, text] => Cmd::Type { device: s(device), text: s(text) },
        ["key", device, key] => {
            Cmd::Key { device: s(device), key: s(key), keycode: false, modifiers: Vec::new(), long_press: false, hold: None, backend: None }
        }
        ["open-url", device, url] => Cmd::OpenUrl { device: s(device), url: s(url) },
        ["launch", device, bundle_id] => Cmd::Launch {
            device: s(device),
            bundle_id: s(bundle_id),
            ui_trace: false,
            malloc_stack_logging: false,
            activity: None,
            wait_foreground: false,
        },
        ["terminate", device, bundle_id] => Cmd::Terminate { device: s(device), bundle_id: s(bundle_id) },
        _ => return None,
    };
    Some(Cli { in_process: false, autostart: false, verbose: false, set: None, owner, command })
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        std::iter::once("simee").chain(args.iter().copied()).map(OsString::from).collect()
    }

    /// The fields of the commands above, as text, so a fast parse and clap's compare.
    fn fields(cli: &Cli) -> String {
        let head = format!("{} {} {} {:?} {:?}", cli.in_process, cli.autostart, cli.verbose, cli.set, cli.owner);
        let body = match &cli.command {
            Cmd::Screenshot { device, path, display, scale, max_size, format, quality, simulate, severity, backend } => {
                format!(
                    "screenshot {device} {path} {display} {scale:?} {max_size:?} {format:?} {quality:?} {simulate:?} {severity:?} {backend:?}"
                )
            }
            Cmd::Tap { device, x, y, hold, display } => format!("tap {device} {x:?} {y:?} {hold:?} {display}"),
            Cmd::Swipe { device, x1, y1, x2, y2, duration, settle, display, edge } => {
                format!("swipe {device} {x1:?} {y1:?} {x2:?} {y2:?} {duration} {settle} {display} {edge:?}")
            }
            Cmd::Button { device, button, hold } => format!("button {device} {button} {hold:?}"),
            Cmd::Type { device, text } => format!("type {device} {text}"),
            Cmd::Key { device, key, keycode, modifiers, long_press, hold, backend } => {
                format!("key {device} {key} {keycode} {modifiers:?} {long_press} {hold:?} {backend:?}")
            }
            Cmd::OpenUrl { device, url } => format!("open-url {device} {url}"),
            Cmd::Launch { device, bundle_id, ui_trace, malloc_stack_logging, activity, wait_foreground } => {
                format!("launch {device} {bundle_id} {ui_trace} {malloc_stack_logging} {activity:?} {wait_foreground}")
            }
            Cmd::Terminate { device, bundle_id } => format!("terminate {device} {bundle_id}"),
            _ => "another command".to_owned(),
        };
        format!("{head} {body}")
    }

    #[test]
    fn each_plain_form_parses_as_clap_parses_it() {
        let owner = std::env::var_os("SIMEE_LEASE_OWNER");
        for args in [
            &["screenshot", "pixel", "shot.png"][..],
            &["screenshot", "pixel", "-"],
            &["screenshot", "iPhone 17", "a dir/shot.jpg"],
            &["tap", "pixel", "10", "20.5"],
            &["tap", "pixel", "1e2", "inf"],
            &["swipe", "pixel", "1", "2", "3", "4"],
            &["button", "pixel", "home"],
            &["type", "pixel", "hello world"],
            &["type", "pixel", ""],
            &["key", "pixel", "enter"],
            &["open-url", "pixel", "https://example.com/?a=-1"],
            &["launch", "pixel", "com.example.app"],
            &["terminate", "pixel", "com.example.app"],
        ] {
            let fast = parse(&os(args), owner.clone()).unwrap_or_else(|| panic!("{args:?} has a fast parse"));
            let clap = Cli::try_parse_from(os(args)).expect("clap parses it");
            assert_eq!(fields(&fast), fields(&clap), "simee {args:?}");
            assert_ne!(fields(&fast).split(' ').nth(5), Some("another"), "{args:?} is compared field by field");
        }
    }

    #[test]
    fn the_owner_comes_from_the_environment_as_clap_takes_it() {
        let cli = parse(&os(&["type", "pixel", "x"]), Some("lane-1".into())).expect("parsed");
        assert_eq!(cli.owner.as_deref(), Some("lane-1"));
        assert!(parse(&os(&["type", "pixel", "x"]), Some(OsString::new())).is_none(), "an empty value is clap's to read");
    }

    #[test]
    fn anything_else_is_left_to_clap() {
        for args in [
            &[][..],
            &["--version"],
            &["help"],
            &["screenshot"],
            &["screenshot", "pixel"],
            &["screenshot", "pixel", "a", "b"],
            &["screenshot", "pixel", "shot.png", "--scale", "0.5"],
            &["--verbose", "screenshot", "pixel", "shot.png"],
            &["screenshot", "pixel", "shot.png", "--set", ""],
            &["screenshot", "--help"],
            &["tap", "pixel", "-1", "2"],
            &["tap", "pixel", "x", "2"],
            &["tap", "pixel", "-", "2"],
            &["type", "pixel", "--", "-x"],
            &["list"],
            &["devices"],
            &["exec", "-h"],
        ] {
            assert!(parse(&os(args), None).is_none(), "simee {args:?} goes to clap");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_is_not_utf8_is_left_to_clap() {
        use std::os::unix::ffi::OsStringExt as _;
        let mut args = os(&["type", "pixel"]);
        args.push(OsString::from_vec(vec![0xff]));
        assert!(parse(&args, None).is_none());
    }
}
