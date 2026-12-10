//! The wire protocol of simee's in-device `launchctl` helper (#2740).
//!
//! Every in-device `launchctl` is a spawn that costs about 180-210 ms on iOS 27.2, almost all of
//! it starting a CoreFoundation-linked program in the device; the launchd call itself is well
//! under a millisecond. The helper (sim-coresim's `native/launchctl.c`, linked against libSystem
//! alone) is started once per booted device and kept: it makes the same launchd routine calls
//! `launchctl` makes for the subcommands simee uses ([`served`]) and prints what `launchctl`
//! prints, so the callers' parsers read either. Anything else, and any call the helper can't
//! answer the way `launchctl` would, is [`Answer::Stock`]: the caller spawns `launchctl` as before.
//!
//! The helper reads requests on its stdin and writes answers on its stdout, each a frame: a 4-byte
//! little-endian body length, then the body. A request's body is the arguments joined by NUL. An
//! answer's body starts with a tag byte:
//!
//! - `H`, sent once at start: the helper is ready (the rest is its protocol version).
//! - `U`: the helper can't run on this runtime (a symbol it needs is missing): the rest says which.
//! - `R`: what `launchctl` would print: a 4-byte little-endian stdout length, stdout, then stderr.
//! - `S`: the helper leaves this call to the device's own `launchctl`: the rest says why.

/// The largest frame either side accepts: `print-disabled`'s listing is written into a 1 MiB
/// buffer, and a request is a handful of short arguments.
pub const MAX_FRAME: usize = 4 << 20;

/// The protocol version the helper's hello carries.
pub const VERSION: &str = "1";

/// One answer from the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The helper started and reads requests (its protocol version).
    Hello(String),
    /// The helper can't work on this runtime: what is missing.
    Unavailable(String),
    /// What `launchctl` would have printed.
    Ran { stdout: String, stderr: String },
    /// The helper leaves the call to `launchctl` (why).
    Stock(String),
}

/// Whether the helper answers `args` (a `launchctl` command line, without the program): the
/// environment (`getenv`, `setenv`, `unsetenv`), the jobs (`list`), the system domain's overrides
/// (`print-disabled system`) and one job in it (`disable`, `enable`, `bootout` of
/// `system/<label>`). The rest (`print`, `kickstart`, `kill`, other domains) is `launchctl`'s.
pub fn served(args: &[String]) -> bool {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let label = |target: &str| target.strip_prefix("system/").is_some_and(|l| !l.is_empty() && !l.contains('/'));
    match a.as_slice() {
        ["getenv" | "unsetenv", key] => !key.is_empty(),
        ["setenv", pairs @ ..] => !pairs.is_empty() && pairs.len() % 2 == 0 && pairs.iter().step_by(2).all(|k| !k.is_empty()),
        ["list"] | ["print-disabled", "system"] => true,
        ["disable" | "enable" | "bootout", target] => label(target),
        _ => false,
    }
}

/// The request frame for `args`. An argument holding a NUL can't be sent (nor passed to a
/// program), and a request too long for [`MAX_FRAME`] is refused.
pub fn request(args: &[String]) -> Result<Vec<u8>, String> {
    if args.is_empty() {
        return Err("a launchctl request needs a subcommand".into());
    }
    if args.iter().any(|a| a.contains('\0')) {
        return Err("a launchctl argument can't hold a NUL".into());
    }
    frame(args.join("\0").as_bytes())
}

/// `body` framed: its length (4 bytes, little-endian), then the body.
pub fn frame(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_FRAME {
        return Err(format!("a {} byte frame is over the helper's {MAX_FRAME} byte limit", body.len()));
    }
    let len = u32::try_from(body.len()).map_err(|_| "frame length".to_owned())?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// The body length a frame's header gives; one over [`MAX_FRAME`] is refused.
pub fn frame_len(header: [u8; 4]) -> Result<usize, String> {
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(format!("the helper sent a {len} byte frame, over its {MAX_FRAME} byte limit"));
    }
    Ok(len)
}

/// The arguments a request's body carries (what the helper reads).
pub fn parse_request(body: &[u8]) -> Result<Vec<String>, String> {
    if body.is_empty() {
        return Err("an empty request".into());
    }
    let text = std::str::from_utf8(body).map_err(|_| "a request that isn't UTF-8".to_owned())?;
    Ok(text.split('\0').map(str::to_owned).collect())
}

/// One answer's body (after its frame header).
pub fn parse_answer(body: &[u8]) -> Result<Answer, String> {
    let (&tag, rest) = body.split_first().ok_or("an empty answer from the helper")?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    match tag {
        b'H' => Ok(Answer::Hello(text(rest))),
        b'U' => Ok(Answer::Unavailable(text(rest))),
        b'S' => Ok(Answer::Stock(text(rest))),
        b'R' => {
            let (len, rest) = rest.split_first_chunk::<4>().ok_or("an output answer without its stdout length")?;
            let len = u32::from_le_bytes(*len) as usize;
            if len > rest.len() {
                return Err(format!("an output answer whose stdout ({len} bytes) is longer than the answer"));
            }
            let (stdout, stderr) = rest.split_at(len);
            Ok(Answer::Ran { stdout: text(stdout), stderr: text(stderr) })
        }
        other => Err(format!("an answer with an unknown tag {other:#04x}")),
    }
}

/// An answer's body (what the helper writes; the tests' stand-in writes it too).
pub fn answer(answer: &Answer) -> Vec<u8> {
    let tagged = |tag: u8, rest: &[u8]| std::iter::once(tag).chain(rest.iter().copied()).collect::<Vec<u8>>();
    match answer {
        Answer::Hello(v) => tagged(b'H', v.as_bytes()),
        Answer::Unavailable(why) => tagged(b'U', why.as_bytes()),
        Answer::Stock(why) => tagged(b'S', why.as_bytes()),
        Answer::Ran { stdout, stderr } => {
            let mut out = vec![b'R'];
            out.extend_from_slice(&u32::try_from(stdout.len()).unwrap_or(u32::MAX).to_le_bytes());
            out.extend_from_slice(stdout.as_bytes());
            out.extend_from_slice(stderr.as_bytes());
            out
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_helper_serves_the_environment_the_job_list_and_the_system_domains_jobs() {
        for served_ in [
            &["getenv", "DYLD_INSERT_LIBRARIES"][..],
            &["setenv", "A", "1"],
            &["setenv", "A", "1", "B", ""],
            &["unsetenv", "A"],
            &["list"],
            &["print-disabled", "system"],
            &["disable", "system/com.apple.tipsd"],
            &["enable", "system/com.apple.tipsd"],
            &["bootout", "system/com.apple.tipsd"],
        ] {
            assert!(served(&args(served_)), "{served_:?}");
        }
    }

    #[test]
    fn everything_else_is_left_to_launchctl() {
        for stock in [
            &[][..],
            &["getenv"],
            &["getenv", ""],
            &["getenv", "A", "B"],
            &["setenv"],
            &["setenv", "A"],
            &["setenv", "", "1"],
            &["unsetenv", "A", "B"],
            &["list", "com.apple.tipsd"],
            &["print-disabled", "user/501"],
            &["disable", "user/501/com.apple.tipsd"],
            &["disable", "system/"],
            &["disable", "com.apple.tipsd"],
            &["bootout", "system/a/b"],
            &["kickstart", "-k", "system/com.apple.SpringBoard"],
            &["kill", "SIGKILL", "system/com.apple.CarPlayApp"],
            &["print", "system/com.apple.CarPlayApp"],
        ] {
            assert!(!served(&args(stock)), "{stock:?}");
        }
    }

    #[test]
    fn a_request_is_its_arguments_joined_by_nul_in_one_frame() {
        let frame = request(&args(&["setenv", "A", "x y", "B", ""])).unwrap();
        let len = frame_len(frame[..4].try_into().unwrap()).unwrap();
        assert_eq!(len, frame.len() - 4);
        assert_eq!(&frame[4..], b"setenv\0A\0x y\0B\0");
        assert_eq!(parse_request(&frame[4..]).unwrap(), args(&["setenv", "A", "x y", "B", ""]));
    }

    #[test]
    fn a_request_that_cant_be_sent_is_refused() {
        assert!(request(&[]).is_err());
        assert!(request(&args(&["setenv", "A", "a\0b"])).unwrap_err().contains("NUL"));
        assert!(request(&[String::from("x").repeat(MAX_FRAME + 1)]).unwrap_err().contains("limit"));
        assert!(parse_request(b"").is_err());
        assert!(parse_request(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn a_frame_over_the_limit_is_refused() {
        assert_eq!(frame_len((MAX_FRAME as u32).to_le_bytes()), Ok(MAX_FRAME));
        assert!(frame_len((MAX_FRAME as u32 + 1).to_le_bytes()).unwrap_err().contains("limit"));
    }

    #[test]
    fn every_answer_round_trips() {
        for a in [
            Answer::Hello(VERSION.into()),
            Answer::Unavailable("_xpc_pipe_interface_routine".into()),
            Answer::Stock("launchd answered error 5".into()),
            Answer::Ran { stdout: "PID\tStatus\tLabel\n-\t0\tcom.apple.tipsd\n".into(), stderr: String::new() },
            Answer::Ran { stdout: String::new(), stderr: "Boot-out failed: 3: No such process\n".into() },
            Answer::Ran { stdout: String::new(), stderr: String::new() },
        ] {
            assert_eq!(parse_answer(&answer(&a)), Ok(a.clone()), "{a:?}");
        }
    }

    #[test]
    fn the_helpers_bytes_are_read_as_it_writes_them() {
        // As native/launchctl.c writes a getenv's value: tag, stdout length, stdout, no stderr.
        let body = [b"R".as_slice(), &3u32.to_le_bytes(), b"a1\n"].concat();
        assert_eq!(parse_answer(&body), Ok(Answer::Ran { stdout: "a1\n".into(), stderr: String::new() }));
        let warned = [b"R".as_slice(), &0u32.to_le_bytes(), b"Warning: Please switch\n"].concat();
        assert_eq!(parse_answer(&warned), Ok(Answer::Ran { stdout: String::new(), stderr: "Warning: Please switch\n".into() }));
    }

    #[test]
    fn a_malformed_answer_is_an_error_not_an_output() {
        assert!(parse_answer(b"").is_err());
        assert!(parse_answer(b"R\x01\x00").unwrap_err().contains("stdout length"));
        assert!(parse_answer(&[b"R".as_slice(), &9u32.to_le_bytes(), b"short"].concat()).unwrap_err().contains("longer"));
        assert!(parse_answer(b"Zwhat").unwrap_err().contains("unknown tag"));
    }
}
