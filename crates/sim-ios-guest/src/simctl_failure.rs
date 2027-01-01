//! `xcrun simctl boot`, `shutdown` and `erase` failures (#3711): the error envelope read, the
//! failure classified and the recovery each one allows.
//!
//! Pure: text in, values out. A failure is classified by its message text, never its code: the
//! "current state" error has surfaced as 405, 163 and 165 across Xcode versions, and the same
//! 405 text is success under one verb (`boot` on a Booted device) and a conflict under another
//! (`erase` on a Booted one). The captures in `testdata/simctl-failure/` are AutoMobile's
//! (provenance and license beside them). `sim-api` runs the commands and applies the plan.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

/// The simctl verbs whose failures are understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Boot,
    Shutdown,
    Erase,
}

impl Verb {
    pub fn as_str(self) -> &'static str {
        match self {
            Verb::Boot => "boot",
            Verb::Shutdown => "shutdown",
            Verb::Erase => "erase",
        }
    }

    /// The state this verb leaves a device in, where it has one.
    fn target_state(self) -> Option<&'static str> {
        match self {
            Verb::Boot => Some("Booted"),
            Verb::Shutdown => Some("Shutdown"),
            Verb::Erase => None,
        }
    }
}

impl fmt::Display for Verb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `(domain=..., code=N):` block of simctl's error text, with the `Underlying error` blocks
/// nested under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub domain: String,
    pub code: i64,
    /// The block's own lines, trimmed and joined with `\n`.
    pub message: String,
    pub underlying: Vec<Envelope>,
}

static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\s*)(An error was encountered processing the command|Underlying error) \(domain=([^,)]*), code=(-?\d+)\):\s*$")
        .expect("header pattern")
});

impl Envelope {
    /// The first envelope in simctl's text, or `None` when it has none (`Invalid device or
    /// device pair: <arg>` carries no header). A block nests under the nearest earlier block
    /// that is less indented (the outermost block takes any `Underlying error`); text before the first header is ignored.
    pub fn parse(text: &str) -> Option<Envelope> {
        // The open blocks, outermost first, each with its header's indent.
        let mut stack: Vec<(usize, Envelope)> = Vec::new();
        let mut done: Option<Envelope> = None;
        for line in text.lines() {
            if let Some(c) = HEADER.captures(line) {
                let indent = c[1].chars().count();
                let block =
                    Envelope { domain: c[3].to_string(), code: c[4].parse().unwrap_or(0), message: String::new(), underlying: Vec::new() };
                // The outermost block is never closed by an `Underlying error`, however flush it
                // sits; a new top-level error closes everything.
                let underlying = &c[2] == "Underlying error";
                while stack.last().is_some_and(|(i, _)| *i >= indent) && !(underlying && stack.len() == 1) {
                    close_top(&mut stack, &mut done);
                }
                stack.push((indent, block));
            } else if let Some((_, top)) = stack.last_mut() {
                let line = line.trim();
                if !line.is_empty() {
                    if !top.message.is_empty() {
                        top.message.push('\n');
                    }
                    top.message.push_str(line);
                }
            }
        }
        while !stack.is_empty() {
            close_top(&mut stack, &mut done);
        }
        done
    }
}

/// Close the innermost open block: into its parent, or into `done` when it is the outermost.
fn close_top(stack: &mut Vec<(usize, Envelope)>, done: &mut Option<Envelope>) {
    let Some((_, block)) = stack.pop() else {
        return;
    };
    match stack.last_mut() {
        Some((_, parent)) => parent.underlying.push(block),
        None => {
            done.get_or_insert(block);
        }
    }
}

/// A simctl failure, classified by its message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The device is already in the state the verb asks for (`boot` on Booted): success.
    AlreadyInTargetState {
        verb: Verb,
        state: String,
    },
    /// The device's state forbids the verb (`erase` on Booted).
    StateConflict {
        verb: Verb,
        state: String,
    },
    /// The device's data directory is gone; only erase (or delete) recovers it.
    DeviceDataMissing,
    /// simctl doesn't know the device id or name.
    UnknownDevice,
    /// CoreSimulator refused another simulator because the host ran out of a system resource
    /// (typically `maxfiles`). Host-wide, so recovery is never automatic.
    ResourceExhaustion,
    /// The runtime's `launchd_sim` couldn't bind to its session: a runtime boot timeout with no
    /// reliable trigger. Reported, never induced.
    LaunchdSimBindFailure,
    Unclassified,
}

// A state is one or more words ("Booted", "Shutting Down"); a trailing "(domain=..." clause is not.
static CURRENT_STATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Unable to .+? in current state: ([A-Za-z]+(?: [A-Za-z]+)*)").expect("state"));
static DATA_MISSING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"cannot be located on disk").expect("data missing"));
static UNKNOWN_DEVICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^Invalid device or device pair: ").expect("unknown"));
static RESOURCES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"not sufficient to allow booting additional simulators").expect("resources"));
static LAUNCHD_BIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"could not bind to session").expect("bind"));

/// Classify the text (stderr and/or an error message) of a failed simctl lifecycle command.
pub fn classify(verb: Verb, text: &str) -> Failure {
    if DATA_MISSING.is_match(text) {
        return Failure::DeviceDataMissing;
    }
    if RESOURCES.is_match(text) {
        return Failure::ResourceExhaustion;
    }
    if LAUNCHD_BIND.is_match(text) {
        return Failure::LaunchdSimBindFailure;
    }
    if let Some(c) = CURRENT_STATE.captures(text) {
        let state = c[1].to_string();
        return if verb.target_state() == Some(state.as_str()) {
            Failure::AlreadyInTargetState { verb, state }
        } else {
            Failure::StateConflict { verb, state }
        };
    }
    if UNKNOWN_DEVICE.is_match(text) {
        return Failure::UnknownDevice;
    }
    Failure::Unclassified
}

/// Classify a failure from every text it left: its stderr and the message of each error in its
/// cause chain (a wrapping error's own message no longer carries simctl's text).
pub fn classify_chain<'a>(verb: Verb, texts: impl IntoIterator<Item = &'a str>) -> Failure {
    let all: Vec<&str> = texts.into_iter().collect();
    classify(verb, &all.join("\n"))
}

/// What a caller does about a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The device is where the verb wanted it: report success in `state`.
    TreatAsSuccess { state: String },
    /// Erase the device, then run the verb once more. Only with the destructive opt-in.
    EraseAndRetry,
    /// Surface the failure with this reason.
    Fail { reason: String },
}

/// The recovery a failure allows. `destructive` is the caller's opt-in to erase, which destroys
/// the device's apps and data; without it missing data still fails.
pub fn recovery(failure: &Failure, destructive: bool) -> Plan {
    let fail = |reason: String| Plan::Fail { reason };
    match failure {
        Failure::AlreadyInTargetState { state, .. } => Plan::TreatAsSuccess { state: state.clone() },
        Failure::DeviceDataMissing if destructive => Plan::EraseAndRetry,
        Failure::DeviceDataMissing => fail(
            "the simulator's data is missing on disk; erasing it would recover the device, \
             but destructive recovery was not enabled"
                .into(),
        ),
        Failure::StateConflict { verb, state } => fail(format!("simctl {verb} is not allowed while the simulator is {state}")),
        Failure::UnknownDevice => fail("simctl does not know this simulator".into()),
        Failure::ResourceExhaustion => fail(
            "the host does not have enough resources (maxfiles) to boot another simulator; \
             relaunching CoreSimulatorService is host-wide and is never done automatically"
                .into(),
        ),
        Failure::LaunchdSimBindFailure => fail("launchd_sim could not bind to its session (a known simulator runtime boot timeout)".into()),
        Failure::Unclassified => fail("unrecognized simctl failure".into()),
    }
}

/// What to tell the user about a `boot` failure that has guidance (missing data, resource
/// exhaustion, a `launchd_sim` bind failure), naming the command to run. None for any other
/// failure. Nothing here is applied automatically: erase destroys the device's data and
/// relaunching CoreSimulatorService interrupts every simulator on the host.
pub fn boot_guidance(failure: &Failure, udid: &str) -> Option<String> {
    match failure {
        Failure::DeviceDataMissing => Some(format!(
            "Simulator {udid} cannot boot because its data is missing on disk. \
             Run 'xcrun simctl erase {udid}' to recreate it (this deletes the simulator's apps and data), \
             or delete the simulator and create a new one."
        )),
        Failure::ResourceExhaustion => Some(format!(
            "Simulator {udid} cannot boot because the host does not have enough resources to boot \
             another simulator (CoreSimulator reported the maxfiles limit). Shut down simulators you are \
             not using ('xcrun simctl shutdown <udid>'), or raise the limit ('launchctl limit maxfiles'). \
             If the limit is already raised, relaunch the service with \
             'killall -9 com.apple.CoreSimulator.CoreSimulatorService'; this interrupts every simulator on the host."
        )),
        Failure::LaunchdSimBindFailure => Some(format!(
            "Simulator {udid} failed to boot because launchd_sim could not bind to its session. \
             This is a known simulator runtime boot timeout, not a problem with the device's data. \
             Shut it down ('xcrun simctl shutdown {udid}') and boot it again; if it keeps failing, \
             restart the host or try a different simulator runtime."
        )),
        _ => None,
    }
}

/// What to tell the user about an `erase` simctl refused because of the device's state (erase
/// on Booted): shut it down first. None for any other failure.
pub fn erase_conflict_guidance(failure: &Failure, udid: &str) -> Option<String> {
    match failure {
        Failure::StateConflict { verb: Verb::Erase, state } => Some(format!(
            "Simulator {udid} cannot be erased while it is {state}; erase needs it Shutdown. \
             Shut it down first ('xcrun simctl shutdown {udid}') or wait for its shutdown to finish, \
             then erase it again."
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
