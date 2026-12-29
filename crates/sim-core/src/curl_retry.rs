//! Trying a download again after a failed `curl` (#5645). simee never passes curl's own `--retry`: the curl of macOS 27.3.1
//! exits 0 after its last try failed (a 404, a refused connection, a body cut short), which reads as a finished download.
//! One try at a time has the real exit code, and [`retry`] says whether another is worth it. An exit code of 0 is still no
//! proof of a whole file: every caller checks what it got, by size and checksum or by reading it.
use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

/// How many times a transient failure is retried before it is reported.
pub const MAX_RETRIES: u32 = 3;

/// What to do after a transient failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Wait this long first; it doubles with each retry.
    pub delay: Duration,
    /// Pass `--http1.1` from now on: curl 92 is an HTTP/2 stream error.
    pub http1: bool,
}

/// Whether a failed curl is worth another try, after `retried` of them. `http` is the status the server answered with.
///
/// Transient are a name that didn't resolve (5, 6), dropped connections and timeouts (18, 28, 35, 52, 56, 92) and an answer
/// that says so (22 with 408, 429 or 5xx). A 404, a refused connection, a disk error or anything else fails at once.
pub fn retry(code: Option<i32>, http: Option<u16>, retried: u32) -> Option<Retry> {
    if retried >= MAX_RETRIES {
        return None;
    }
    // Without a network a name fails at once, so what falls back to a cached copy shouldn't wait long for it.
    let first = match code? {
        5 | 6 => 1,
        18 | 28 | 35 | 52 | 56 | 92 => 2,
        22 if matches!(http, Some(408 | 429 | 500..=599)) => 2,
        _ => return None,
    };
    Some(Retry { delay: Duration::from_secs(first << retried), http1: code == Some(92) })
}

/// The HTTP status in curl's message for exit 22, `The requested URL returned error: 503`.
pub fn http_status(stderr: &str) -> Option<u16> {
    let after = stderr.split("returned error:").nth(1)?.trim_start();
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Runs the curl that `command` builds, whose output goes to a file (`-o`), and again while [`retry`] says so. What curl
/// says goes to this process's stderr.
pub fn run(command: impl Fn() -> Command) -> std::io::Result<ExitStatus> {
    run_with(command, std::thread::sleep)
}

fn run_with(command: impl Fn() -> Command, wait: impl Fn(Duration)) -> std::io::Result<ExitStatus> {
    let (mut retried, mut http1) = (0, false);
    loop {
        let mut curl = command();
        if http1 {
            curl.arg("--http1.1");
        }
        let mut child = curl.args(["--write-out", "%{http_code}"]).stdout(Stdio::piped()).spawn()?;
        let mut answered = String::new();
        if let Some(out) = child.stdout.take() {
            // Not text: no status.
            let _ = out.take(64).read_to_string(&mut answered);
        }
        let status = child.wait()?;
        if status.success() {
            return Ok(status);
        }
        let Some(again) = retry(status.code(), answered.trim().parse().ok(), retried) else { return Ok(status) };
        retried += 1;
        http1 |= again.http1;
        wait(again.delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_failures_are_retried() {
        for code in [18, 28, 35, 52, 56, 92] {
            assert_eq!(retry(Some(code), None, 0).map(|r| r.delay), Some(Duration::from_secs(2)), "curl {code}");
        }
        for http in [408, 429, 500, 503] {
            assert_eq!(retry(Some(22), Some(http), 0), Some(Retry { delay: Duration::from_secs(2), http1: false }), "{http}");
        }
        assert_eq!(retry(Some(6), None, 0).map(|r| r.delay), Some(Duration::from_secs(1)));
        assert_eq!(retry(Some(92), None, 1), Some(Retry { delay: Duration::from_secs(4), http1: true }));
        assert_eq!(retry(Some(56), None, 2).map(|r| r.delay), Some(Duration::from_secs(8)));
        // Permanent: a 404 or an unknown status, a refused connection, a full disk, a refused resume, TLS, a signal.
        assert_eq!((retry(Some(22), Some(404), 0), retry(Some(22), None, 0)), (None, None));
        for code in [7, 23, 33, 60] {
            assert_eq!(retry(Some(code), None, 0), None, "curl {code}");
        }
        assert_eq!(retry(None, None, 0), None);
        // Out of retries.
        assert_eq!(retry(Some(92), None, MAX_RETRIES), None);
    }

    #[test]
    fn the_status_is_read_from_curls_message() {
        assert_eq!(http_status("curl: (22) The requested URL returned error: 503"), Some(503));
        assert_eq!(http_status("curl: (22) The requested URL returned error: 404 Not Found"), Some(404));
        assert_eq!(http_status("curl: (7) Failed to connect"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_curl_runs_again_until_it_works_or_retries_run_out() {
        let dir = crate::scratch::Scratch::new("curl-retry");
        let (curl, runs) = (dir.join("curl"), dir.join("runs"));
        let tries = |body: &str| {
            let _ = std::fs::remove_file(&runs);
            crate::script::write_script(&curl, &format!("echo \"$@\" >> '{}'\n{body}\n", runs.display()));
            let waited = std::cell::RefCell::new(Vec::new());
            let status = run_with(|| Command::new(&curl), |d| waited.borrow_mut().push(d.as_secs())).expect("runs");
            let args: Vec<String> = std::fs::read_to_string(&runs).expect("ran").lines().map(str::to_owned).collect();
            assert!(args.iter().all(|a| !a.contains("--retry")), "{args:?}");
            (status.code(), waited.into_inner(), args)
        };
        let (code, waited, _) = tries("printf 503; exit 22");
        assert_eq!((code, waited), (Some(22), vec![2, 4, 8]));
        let (code, waited, _) = tries("printf 404; exit 22");
        assert_eq!((code, waited), (Some(22), vec![]));
        // An HTTP/2 stream error, then a try without HTTP/2.
        let (code, waited, args) = tries("case \"$*\" in *--http1.1*) exit 0 ;; *) exit 92 ;; esac");
        assert_eq!((code, waited, args.len()), (Some(0), vec![2], 2));
    }
}
