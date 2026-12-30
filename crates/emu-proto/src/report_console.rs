//! `-report-console <socket>` (#3594): the stock emulator's way of telling a script which console
//! port it bound, before the guest starts. The script listens (or, with `server`, connects), and
//! the emulator sends the port as decimal text with no newline, then closes the connection.
//!
//! What stock 37.2.13 accepts (`emulator -help-report-console`):
//!
//! ```text
//! tcp:<port>[,server][,max=<seconds>][,ipv6]
//! unix:<path>[,server][,max=<seconds>][,ipv6]
//! ```
//!
//! A client connection is tried once a second, `max` times (10 by default); `server` listens on
//! the address and waits for one connection instead; `ipv6` uses `::1` rather than `127.0.0.1`.
//! Any failure aborts the emulator before it boots. The error texts below are stock's, word for
//! word, as `emulator -avd <name> -report-console ...` printed them on 37.2.13.

use std::path::PathBuf;

/// How many times a client connection is tried, a second apart, without `max=`.
pub const DEFAULT_TRIES: u32 = 10;

/// Where the report goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `tcp:<port>`: on the loopback address (`::1` with `ipv6`).
    Tcp(u16),
    /// `unix:<path>`.
    Unix(PathBuf),
}

/// A parsed `-report-console` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub target: Target,
    /// `server`: listen on the target and send to the first connection, instead of connecting.
    pub server: bool,
    /// `max=<n>`: client connection attempts, one a second (stock's `maxtries`; 0 tries none).
    pub tries: u32,
    /// `ipv6`: a TCP target is `::1`.
    pub ipv6: bool,
    /// The value as given after `unix:`, options included: stock names it so when binding fails.
    pub unix_arg: String,
}

/// Stock's error for a value that is neither `tcp:` nor `unix:`.
pub const BAD_SCHEME: &str = "-report-console must be followed by a 'tcp:<port>' or 'unix:<path>'";
/// Stock's error when the TCP port isn't followed by the end or a comma (`tcp:notaport`).
pub const BAD_SUFFIX: &str = "socket port/path can be followed by [,<option>]+ only";
/// Stock's error for an option it doesn't know.
pub const BAD_OPTION: &str = "socket port/path can be followed by [,server][,max=<count>][,ipv6] only";
/// Stock's error on Windows, which has no `unix:` sockets here.
pub const NO_UNIX: &str = "sorry, the unix: protocol is not supported on Win32";

/// What stock prints after its last client attempt failed. It names the time-out whatever the
/// last attempt's error was (a refused connection, a missing socket file), so this does too.
pub fn connect_failed(spec: &Spec) -> String {
    match &spec.target {
        Target::Tcp(port) => format!("could not connect to server on TCP:{port}: Operation timed out"),
        Target::Unix(path) => format!("could not connect to unix socket on '{}': Operation timed out", path.display()),
    }
}

/// Stock's error when the `server` socket can't be made.
pub fn bind_failed(spec: &Spec, why: &str) -> String {
    match &spec.target {
        Target::Tcp(port) => format!("could not create server socket on TCP:{port}: {why}"),
        Target::Unix(_) => format!("could not bind unix socket on '{}': {why}", spec.unix_arg),
    }
}

/// Stock's error when the `server` socket's accept fails.
pub fn accept_failed(why: &str) -> String {
    format!("could not accept console-reporting client connection: {why}")
}

/// Stock's error when the port can't be sent; `errno` is the OS error number, 0 when there is none.
pub fn send_failed(errno: i32, why: &str) -> String {
    format!("could not send console number report: {errno}: {why}")
}

/// What is sent: the console port in decimal, nothing else (no newline), as stock's `"%d"`.
pub fn message(console_port: u16) -> String {
    console_port.to_string()
}

/// Parses a `-report-console` value the way stock does, with stock's error texts.
pub fn parse(value: &str) -> Result<Spec, String> {
    let (target, rest, unix_arg) = if let Some(rest) = value.strip_prefix("tcp:") {
        // Stock reads the port with strtol and then wants the end or a comma.
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let port = rest[..digits].parse::<u16>().map_err(|_| BAD_SUFFIX.to_string())?;
        (Target::Tcp(port), &rest[digits..], String::new())
    } else if let Some(rest) = value.strip_prefix("unix:") {
        if cfg!(windows) {
            return Err(NO_UNIX.into());
        }
        let (path, options) = rest.find(',').map_or((rest, ""), |i| rest.split_at(i));
        (Target::Unix(PathBuf::from(path)), options, rest.to_string())
    } else {
        return Err(BAD_SCHEME.into());
    };
    let mut spec = Spec { target, server: false, tries: DEFAULT_TRIES, ipv6: false, unix_arg };
    if rest.is_empty() {
        return Ok(spec);
    }
    let Some(options) = rest.strip_prefix(',') else { return Err(BAD_SUFFIX.into()) };
    // Stock stops at the end of the value, so a trailing comma is no option at all.
    for option in options.split(',').filter(|o| !o.is_empty()) {
        match option {
            "server" => spec.server = true,
            "ipv6" => spec.ipv6 = true,
            o => match o.strip_prefix("max=") {
                // strtol: leading digits, none is 0 (no attempt at all), a sign is a negative count.
                Some(n) if n.starts_with('-') => spec.tries = 0,
                Some(n) => {
                    let digits = &n[..n.bytes().take_while(u8::is_ascii_digit).count()];
                    spec.tries = match digits.parse::<u32>() {
                        Ok(v) => v,
                        Err(_) if digits.is_empty() => 0,
                        Err(_) => u32::MAX,
                    };
                }
                None => return Err(BAD_OPTION.into()),
            },
        }
    }
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tcp_value_takes_its_port_and_stocks_defaults() {
        let s = parse("tcp:5000").expect("tcp");
        assert_eq!(s, Spec { target: Target::Tcp(5000), server: false, tries: DEFAULT_TRIES, ipv6: false, unix_arg: String::new() });
    }

    #[test]
    fn options_set_server_tries_and_ipv6_in_any_order() {
        let s = parse("tcp:5000,max=3,ipv6,server").expect("options");
        assert!(s.server && s.ipv6);
        assert_eq!(s.tries, 3);
        assert_eq!(parse("tcp:1,max=0").expect("zero").tries, 0);
        assert_eq!(parse("tcp:1,max=abc").expect("strtol reads none").tries, 0);
        assert_eq!(parse("tcp:1,max=-2").expect("negative").tries, 0);
        assert_eq!(parse("tcp:1,max=99999999999").expect("huge").tries, u32::MAX);
    }

    #[test]
    fn a_unix_value_keeps_its_path_and_the_argument_stock_names() {
        if cfg!(windows) {
            assert_eq!(parse("unix:/tmp/x.sock").expect_err("no unix"), NO_UNIX);
            return;
        }
        let s = parse("unix:/tmp/x.sock,server,max=2").expect("unix");
        assert_eq!(s.target, Target::Unix(PathBuf::from("/tmp/x.sock")));
        assert!(s.server && !s.ipv6);
        assert_eq!(s.tries, 2);
        assert_eq!(s.unix_arg, "/tmp/x.sock,server,max=2");
        assert_eq!(parse("unix:/tmp/x.sock").expect("plain").target, Target::Unix(PathBuf::from("/tmp/x.sock")));
    }

    /// The texts stock 37.2.13 printed for each malformed value (`-report-console bogus:1`,
    /// `tcp:notaport`, `tcp:5990,bogus`).
    #[test]
    fn malformed_values_get_stocks_own_errors() {
        assert_eq!(parse("bogus:1").expect_err("scheme"), BAD_SCHEME);
        assert_eq!(parse("5000").expect_err("no scheme"), BAD_SCHEME);
        assert_eq!(parse("tcp:notaport").expect_err("port"), BAD_SUFFIX);
        assert_eq!(parse("tcp:5000x").expect_err("suffix"), BAD_SUFFIX);
        assert_eq!(parse("tcp:70000").expect_err("too big"), BAD_SUFFIX);
        assert_eq!(parse("tcp:5990,bogus").expect_err("option"), BAD_OPTION);
        assert_eq!(parse("tcp:5990,").expect("a trailing comma").target, Target::Tcp(5990));
        assert_eq!(BAD_SCHEME, "-report-console must be followed by a 'tcp:<port>' or 'unix:<path>'");
    }

    /// The report is the bare decimal port, as stock's `snprintf("%d")`; the failures read as
    /// stock's did on 37.2.13 (`tcp:5990,max=2` and `unix:<missing path>,max=2` with no listener).
    #[test]
    fn the_report_and_the_failures_read_as_stocks() {
        assert_eq!(message(5554), "5554");
        let tcp = parse("tcp:5990,max=2").expect("tcp");
        assert_eq!(connect_failed(&tcp), "could not connect to server on TCP:5990: Operation timed out");
        if cfg!(unix) {
            let unix = parse("unix:/tmp/none.sock,max=2").expect("unix");
            assert_eq!(connect_failed(&unix), "could not connect to unix socket on '/tmp/none.sock': Operation timed out");
            assert_eq!(bind_failed(&unix, "Address in use"), "could not bind unix socket on '/tmp/none.sock,max=2': Address in use");
        }
        assert_eq!(bind_failed(&tcp, "Address in use"), "could not create server socket on TCP:5990: Address in use");
        assert_eq!(accept_failed("x"), "could not accept console-reporting client connection: x");
        assert_eq!(send_failed(32, "Broken pipe"), "could not send console number report: 32: Broken pipe");
    }
}
