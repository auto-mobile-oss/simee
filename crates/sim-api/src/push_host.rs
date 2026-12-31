//! What this host offers simulators' remote pushes: its chip and macOS.

use sim_core::broker::requirement;

/// This host's chip and macOS; the Xcode is the caller's to read. The chip is the machine's, also for
/// an x86_64 build under Rosetta.
pub(crate) fn push_host() -> requirement::Host {
    let m = sim_host::machine();
    requirement::Host { apple_silicon: m.chip == Some(sim_core::support::Chip::AppleSilicon), macos: m.macos, xcode: None }
}
