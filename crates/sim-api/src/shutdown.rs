//! Shutting down on SIGINT and SIGTERM (#388): `simee-api-core`'s, with the one step that
//! `simee-api` owns, the setup step running, stopped by a second signal's hard exit.

pub use sim_api_core::shutdown::*;

/// [`sim_api_core::shutdown::watch`], once the hard exit knows to stop the setup step running.
pub fn watch(first: impl FnOnce(i32) + Send + 'static) -> std::io::Result<()> {
    #[cfg(unix)]
    sim_api_core::shutdown::on_hard_exit(crate::tooling::setup::signal_active_group);
    sim_api_core::shutdown::watch(first)
}
