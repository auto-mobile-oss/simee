//! The hot automation commands in their plain form, parsed without clap (#3017).
//!
//! A script runs one `simee` process per step, and `Cli::parse_from` builds every subcommand's
//! arguments before it looks at one: about 2 ms of a forwarded `screenshot`'s 6.6 ms on a Linux VM
//! (docs/benchmarks.md "CLI cold start"). A command here with only its positional arguments, no
//! flag anywhere and nothing clap would refuse, gets the same [`Cli`] clap would give, without
//! the tree, and so does a `screenshot` with `--scale`, `--max-size`, `--format` or `--quality`, as
//! an agent takes one (#5152); anything else (another flag, `--help`, a value that doesn't parse, a missing or extra
//! argument, an argument that isn't UTF-8) returns `None` and goes to clap, so errors and help
//! are clap's. A test checks every form against clap.
use std::ffi::OsString;

use crate::{Cli, Cmd};

/// Every argument clap defines for the commands [`parse`] handles, one line each as the test's
/// `describe` prints it (id, names, aliases, `env`, defaults, `num_args`, action, position): the
/// top level's (`""`, the global arguments included), then each fast-pathed subcommand's own.
/// `parse` fills these fields itself, so a change to one of them (an `env`, a default, an alias,
/// a new flag or positional) is a change it would silently ignore. A test compares this list
/// with `Cli::command()` and fails until `parse` handles the change and the line here is updated,
/// or the command is dropped from the fast path.
#[cfg(test)]
pub(crate) const DECLARED: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "in_process long=in-process default=false num_args=0 action=SetTrue global=true",
            "autostart long=autostart default=false num_args=0 action=SetTrue",
            "log_dir long=log-dir num_args=1 action=Set",
            "verbose long=verbose default=false num_args=0 action=SetTrue global=true",
            "set long=set num_args=1 action=Set global=true",
            "state_dir long=state-dir num_args=1 action=Set global=true",
            "cache_dir long=cache-dir num_args=1 action=Set global=true",
            "download_dir long=download-dir num_args=1 action=Set global=true",
            "run_dir long=run-dir num_args=1 action=Set global=true",
            "avd_dir long=avd-dir num_args=1 action=Set global=true",
            "android_sdk_dir long=android-sdk-dir num_args=1 action=Set global=true",
            "ios_device_set long=ios-device-set num_args=1 action=Set global=true",
            "xcode_dir long=xcode-dir num_args=1 action=Set global=true",
            "namespace long=namespace num_args=1 action=Set global=true",
            "allow_shared long=allow-shared default=false num_args=0 action=SetTrue global=true",
            "owner long=owner env=SIMEE_LEASE_OWNER num_args=1 action=Set global=true",
            "help long=help short=h num_args=0 action=Help",
            "version long=version short=V num_args=0 action=Version",
        ],
    ),
    (
        "screenshot",
        &[
            "device num_args=1 action=Set index=1",
            "path num_args=1 action=Set index=2",
            "display long=display default=main num_args=1 action=Set",
            "scale long=scale num_args=1 action=Set",
            "max_size long=max-size num_args=1 action=Set",
            "format long=format num_args=1 action=Set",
            "quality long=quality num_args=1 action=Set",
            "simulate long=simulate num_args=1 action=Set",
            "severity long=severity num_args=1 action=Set",
            "backend long=backend num_args=1 action=Set",
            "crop long=crop num_args=1 action=Set",
            "padding long=padding num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "tap",
        &[
            "device num_args=1 action=Set index=1",
            "x num_args=1 action=Set index=2",
            "y num_args=1 action=Set index=3",
            "on long=on num_args=1 action=Set",
            "search_ms long=search-ms num_args=1 action=Set",
            "ensure_checked long=ensure-checked num_args=1 action=Set",
            "coordinate_space long=coordinate-space num_args=1 action=Set",
            "hold long=hold num_args=1 action=Set",
            "display long=display default=main num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "swipe",
        &[
            "device num_args=1 action=Set index=1",
            "x1 num_args=1 action=Set index=2",
            "y1 num_args=1 action=Set index=3",
            "x2 num_args=1 action=Set index=4",
            "y2 num_args=1 action=Set index=5",
            "coordinate_space long=coordinate-space num_args=1 action=Set",
            "direction long=direction num_args=1 action=Set",
            "container long=container num_args=1 action=Set",
            "look_for long=look-for num_args=1 action=Set",
            "max_swipes long=max-swipes num_args=1 action=Set",
            "max_time_ms long=max-time-ms num_args=1 action=Set",
            "duration long=duration num_args=1 action=Set",
            "settle long=settle default=false num_args=0 action=SetTrue",
            "display long=display default=main num_args=1 action=Set",
            "edge long=edge num_args=1 action=Set",
            "inset long=inset num_args=1 action=Set",
            "at long=at num_args=1 action=Set",
            "return long=return default=false num_args=0 action=SetTrue",
            "return_pause long=return-pause num_args=1 action=Set",
            "return_speed long=return-speed num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "button",
        &[
            "device num_args=1 action=Set index=1",
            "button num_args=1 action=Set index=2",
            "hold long=hold num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "type",
        &[
            "device num_args=1 action=Set index=1",
            "text num_args=1 action=Set index=2",
            "on long=on num_args=1 action=Set",
            "search_ms long=search-ms num_args=1 action=Set",
            "mode long=mode num_args=1 action=Set",
            "keyboard_profile long=keyboard-profile num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "key",
        &[
            "device num_args=1 action=Set index=1",
            "key num_args=1 action=Set index=2",
            "keycode long=keycode default=false num_args=0 action=SetTrue",
            "modifiers long=modifier num_args=1 action=Append",
            "long_press long=long-press default=false num_args=0 action=SetTrue",
            "hold long=hold num_args=1 action=Set",
            "backend long=backend num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "open-url",
        // `--route` and `--bundle-id` (iOS, #3052) leave the fast path: it takes only `open-url <device> <url>`.
        &[
            "device num_args=1 action=Set index=1",
            "url num_args=1 action=Set index=2",
            "route long=route num_args=1 action=Set",
            "bundle_id long=bundle-id num_args=1 action=Set",
            "accept_prompt long=accept-prompt default=false num_args=0 action=SetTrue",
            "secret long=secret default=false num_args=0 action=SetTrue",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "launch",
        &[
            "device num_args=1 action=Set index=1",
            "bundle_id num_args=1 action=Set index=2",
            "ui_trace long=ui-trace default=false num_args=0 action=SetTrue",
            "nav_reader long=nav-reader default=false num_args=0 action=SetTrue",
            "malloc_stack_logging long=malloc-stack-logging default=false num_args=0 action=SetTrue",
            "activity long=activity num_args=1 action=Set",
            "wait_foreground long=wait-foreground default=false num_args=0 action=SetTrue",
            "extras long=extras num_args=1 action=Set",
            "flags long=flag num_args=1 action=Append",
            "user long=user num_args=1 action=Set",
            "backend long=backend num_args=1 action=Set",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
    (
        "terminate",
        &[
            "device num_args=1 action=Set index=1",
            "bundle_id num_args=1 action=Set index=2",
            "help long=help short=h num_args=0 action=Help",
        ],
    ),
];

/// The [`Cli`] clap would parse from `args` (the program first), when they are one of the forms
/// above; `owner_env` is `SIMEE_LEASE_OWNER`, which clap reads for `--owner`.
pub(crate) fn parse(args: &[OsString], owner_env: Option<OsString>) -> Option<Cli> {
    // Set but empty or not UTF-8: left to clap.
    let owner = match owner_env {
        None => None,
        Some(o) => Some(o.into_string().ok().filter(|o| !o.is_empty())?),
    };
    let args: Vec<&str> = args.iter().skip(1).map(|a| a.to_str()).collect::<Option<_>>()?;
    // `screenshot` takes its size and format too, after the positionals.
    let (args, shape) = match args.as_slice() {
        ["screenshot", device, path, flags @ ..] => (vec!["screenshot", device, path], shape_flags(flags)?),
        _ => (args, ShapeFlags::default()),
    };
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
            crop: None,
            padding: None,
            scale: shape.scale,
            max_size: shape.max_size,
            format: shape.format,
            quality: shape.quality,
            simulate: None,
            severity: None,
            backend: None,
        },
        ["tap", device, x, y] => Cmd::Tap {
            device: s(device),
            x: Some(f(x)?),
            y: Some(f(y)?),
            on: None,
            search_ms: None,
            ensure_checked: None,
            coordinate_space: None,
            hold: None,
            display: main(),
        },
        ["swipe", device, x1, y1, x2, y2] => Cmd::Swipe {
            device: s(device),
            x1: Some(f(x1)?),
            y1: Some(f(y1)?),
            x2: Some(f(x2)?),
            y2: Some(f(y2)?),
            coordinate_space: None,
            toward: crate::Toward::default(),
            duration: None,
            settle: false,
            display: main(),
            edge: None,
            inset: None,
            at: None,
            r#return: false,
            return_pause: None,
            return_speed: None,
        },
        ["button", device, button] => Cmd::Button { device: s(device), button: s(button), hold: None },
        ["type", device, text] => {
            Cmd::Type { device: s(device), text: s(text), on: None, search_ms: None, mode: None, keyboard_profile: None }
        }
        ["key", device, key] => {
            Cmd::Key { device: s(device), key: s(key), keycode: false, modifiers: Vec::new(), long_press: false, hold: None, backend: None }
        }
        ["open-url", device, url] => {
            Cmd::OpenUrl { device: s(device), url: s(url), route: None, bundle_id: None, accept_prompt: false, secret: false }
        }
        ["launch", device, bundle_id] => Cmd::Launch {
            device: s(device),
            bundle_id: s(bundle_id),
            ui_trace: false,
            nav_reader: false,
            malloc_stack_logging: false,
            activity: None,
            wait_foreground: false,
            extras: None,
            flags: Vec::new(),
            user: None,
            backend: None,
        },
        ["terminate", device, bundle_id] => Cmd::Terminate { device: s(device), bundle_id: s(bundle_id) },
        _ => return None,
    };
    Some(Cli {
        in_process: false,
        autostart: false,
        log_dir: None,
        verbose: false,
        set: None,
        state_dir: None,
        cache_dir: None,
        download_dir: None,
        run_dir: None,
        avd_dir: None,
        android_sdk_dir: None,
        ios_device_set: None,
        xcode_dir: None,
        namespace: None,
        allow_shared: false,
        owner,
        command,
    })
}

/// A `screenshot`'s size and format flags.
#[derive(Default)]
struct ShapeFlags {
    scale: Option<f64>,
    max_size: Option<u64>,
    format: Option<String>,
    quality: Option<u64>,
}

/// `flags` as `--name value` pairs, each name at most once and each value one clap takes as it is.
fn shape_flags(flags: &[&str]) -> Option<ShapeFlags> {
    let (pairs, []) = flags.as_chunks::<2>() else { return None };
    let mut shape = ShapeFlags::default();
    for [name, value] in pairs {
        if value.is_empty() || value.starts_with('-') {
            return None;
        }
        let given_twice = match *name {
            "--scale" => shape.scale.replace(sim_core::screenshot::parse_scale(value).ok()?).is_some(),
            "--max-size" => shape.max_size.replace(value.parse().ok()?).is_some(),
            "--format" => shape.format.replace((*value).to_owned()).is_some(),
            "--quality" => shape.quality.replace(value.parse().ok()?).is_some(),
            _ => return None,
        };
        if given_twice {
            return None;
        }
    }
    // The two don't go together, which clap says.
    (shape.scale.is_none() || shape.max_size.is_none()).then_some(shape)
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
            Cmd::Screenshot { device, path, display, crop, padding, scale, max_size, format, quality, simulate, severity, backend } => {
                format!(
                    "screenshot {device} {path} {display} {crop:?} {padding:?} {scale:?} {max_size:?} {format:?} {quality:?} {simulate:?} {severity:?} {backend:?}"
                )
            }
            Cmd::Tap { device, x, y, on, search_ms, ensure_checked, coordinate_space, hold, display } => {
                format!("tap {device} {x:?} {y:?} {coordinate_space:?} {on:?} {search_ms:?} {ensure_checked:?} {hold:?} {display}")
            }
            Cmd::Swipe {
                device,
                x1,
                y1,
                x2,
                y2,
                coordinate_space,
                toward,
                duration,
                settle,
                display,
                edge,
                inset,
                at,
                r#return,
                return_pause,
                return_speed,
            } => {
                format!(
                    "swipe {device} {x1:?} {y1:?} {x2:?} {y2:?} {coordinate_space:?} {toward:?} {duration:?} {settle} {display} {edge:?} {inset:?} {at:?} {} {return_pause:?} {return_speed:?}",
                    r#return
                )
            }
            Cmd::Button { device, button, hold } => format!("button {device} {button} {hold:?}"),
            Cmd::Type { device, text, on, search_ms, mode, keyboard_profile } => {
                format!("type {device} {text} {on:?} {search_ms:?} {mode:?} {keyboard_profile:?}")
            }
            Cmd::Key { device, key, keycode, modifiers, long_press, hold, backend } => {
                format!("key {device} {key} {keycode} {modifiers:?} {long_press} {hold:?} {backend:?}")
            }
            Cmd::OpenUrl { device, url, route, bundle_id, accept_prompt, secret } => {
                format!("open-url {device} {url} {route:?} {bundle_id:?} {accept_prompt} {secret}")
            }
            Cmd::Launch {
                device,
                bundle_id,
                ui_trace,
                nav_reader,
                malloc_stack_logging,
                activity,
                wait_foreground,
                extras,
                flags,
                user,
                backend,
            } => {
                format!(
                    "launch {device} {bundle_id} {ui_trace} {nav_reader} {malloc_stack_logging} {activity:?} {wait_foreground} {extras:?} {flags:?} {user:?} {backend:?}"
                )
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
            &["screenshot", "pixel", "-", "--scale", "0.5", "--format", "jpeg"],
            &["screenshot", "pixel", "shot.jpg", "--quality", "70", "--max-size", "1024"],
            &["screenshot", "pixel", "shot.png", "--format", "gif"],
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
            &["screenshot", "pixel", "shot.png", "--scale", "2"],
            &["screenshot", "pixel", "shot.png", "--scale", "-1"],
            &["screenshot", "pixel", "shot.png", "--scale"],
            &["screenshot", "pixel", "shot.png", "--scale=0.5"],
            &["screenshot", "pixel", "shot.png", "--scale", "0.5", "--scale", "0.5"],
            &["screenshot", "pixel", "shot.png", "--scale", "0.5", "--max-size", "9"],
            &["screenshot", "pixel", "shot.png", "--quality", "x"],
            &["screenshot", "pixel", "shot.png", "--crop", "1,2,3,4"],
            &["screenshot", "--scale", "0.5", "pixel", "shot.png"],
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

    /// One argument's definition: its id, then every field the fast path depends on that isn't
    /// empty (names, aliases, `env`, defaults, `num_args`, action, position).
    fn describe(a: &clap::Arg) -> String {
        let mut out = a.get_id().to_string();
        let mut field = |name: &str, value: String| out.push_str(&format!(" {name}={value}"));
        if let Some(l) = a.get_long() {
            field("long", l.to_owned());
        }
        if let Some(c) = a.get_short() {
            field("short", c.to_string());
        }
        if let Some(v) = a.get_all_aliases().filter(|v| !v.is_empty()) {
            field("aliases", v.join(","));
        }
        if let Some(v) = a.get_all_short_aliases().filter(|v| !v.is_empty()) {
            field("short_aliases", v.iter().collect());
        }
        if let Some(e) = a.get_env() {
            field("env", e.to_string_lossy().into_owned());
        }
        let defaults: Vec<_> = a.get_default_values().iter().map(|v| v.to_string_lossy().into_owned()).collect();
        if !defaults.is_empty() {
            field("default", defaults.join(","));
        }
        field("num_args", a.get_num_args().map_or_else(|| "unset".to_owned(), |n| n.to_string()));
        field("action", format!("{:?}", a.get_action()));
        if let Some(i) = a.get_index() {
            field("index", i.to_string());
        }
        if a.is_global_set() {
            field("global", "true".to_owned());
        }
        out
    }

    /// The arguments clap defines on `cmd`, as [`describe`] prints them. A subcommand's copies of
    /// the global arguments are left out: the top level's entry covers them.
    fn arguments(cmd: &clap::Command, top: bool) -> Vec<String> {
        cmd.get_arguments().filter(|a| top || !a.is_global_set()).map(describe).collect()
    }

    #[test]
    fn clap_defines_the_fast_paths_arguments_as_declared() {
        use clap::CommandFactory as _;
        let mut root = Cli::command();
        // Building propagates the global arguments and adds `--help`, as parsing does.
        root.build();
        let mut problems = Vec::new();
        let mut actual_all = String::new();
        for (name, declared) in DECLARED {
            let label = if name.is_empty() { "simee (top level)".to_owned() } else { format!("simee {name}") };
            let cmd = if name.is_empty() {
                &root
            } else {
                match root.find_subcommand(name) {
                    Some(c) => c,
                    None => {
                        problems.push(format!("`{name}`: no such subcommand in clap"));
                        continue;
                    }
                }
            };
            let actual = arguments(cmd, name.is_empty());
            actual_all.push_str(&format!("    (\"{name}\", &[\n"));
            for a in &actual {
                actual_all.push_str(&format!("        {a:?},\n"));
            }
            actual_all.push_str("    ]),\n");
            for a in &actual {
                if !declared.contains(&a.as_str()) {
                    problems.push(format!("{label}: clap has an argument the fast path doesn't declare: {a}"));
                }
            }
            for d in *declared {
                if !actual.iter().any(|a| a == d) {
                    problems.push(format!("{label}: the fast path declares an argument clap doesn't have: {d}"));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "clap's definition of a fast-pathed command changed, and fast_args::parse fills every \
             field itself, so it would silently ignore the change (an `env`, a default, an alias, a \
             new argument). Update fast_args::parse to handle it and fast_args::DECLARED to match, or \
             drop the command from the fast path.\n{}\n\nclap's definition now:\n{actual_all}",
            problems.join("\n")
        );
    }

    /// Every subcommand `parse` handles has an entry in [`DECLARED`], so the test above covers it.
    #[test]
    fn every_fast_pathed_command_is_declared() {
        use clap::CommandFactory as _;
        for sub in Cli::command().get_subcommands() {
            let name = sub.get_name();
            for n in 0..=8 {
                let args: Vec<&str> = std::iter::once(name).chain(std::iter::repeat_n("1", n)).collect();
                if parse(&os(&args), None).is_some() {
                    assert!(
                        DECLARED.iter().any(|(d, _)| *d == name),
                        "fast_args::parse handles `{name}`; add its arguments to fast_args::DECLARED"
                    );
                }
            }
        }
    }
}
