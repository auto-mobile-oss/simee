//! simee's MCP server: an agent can do everything simee can, over stdio (`simee mcp`) or MCP's
//! Streamable HTTP transport (`simee mcp --http`, [`http`]).
//!
//! - **Tools**: one per method in `sim-api`'s table, generated from it ([`tools`]), plus
//!   `device_view`, in toolsets a client picks (`SIMEE_MCP_TOOLSETS`; `core` by default).
//! - **Resources**: devices, runtimes and form factors, each device's info, screen, screenshot,
//!   apps and (iOS) logs and processes, and an app's preferences ([`resources`]), with change
//!   notifications for any of them, throttled by kind ([`watch`]).
//! - **Prototype guide**: what a prototype spec can say, printed from the validator's contract, and
//!   starter specs, as resources ([`prototype_guide`]).
//! - **Tasks**: boot, create, install and the other long methods as pollable, cancelable tasks
//!   ([`tasks`]).
//! - **Prompts**: common workflows (boot and install, reproduce a bug, audit contrast, find
//!   slowness, test across form factors) naming the tools to call and their toolsets ([`prompts`]).
//! - **App**: a live, clickable view of a device, as an MCP App ([`app`]).
//! - **Safety**: destructive tools need the user's confirmation ([`safety`]), a policy says which
//!   devices and toolsets a client may use and whether it may change anything ([`policy`]), boots go
//!   through the host's admission, and every call is audited ([`audit`]): docs/mcp-safety.md.
//!
//! It speaks the current revision (2026-07-28: stateless, `server/discover`, per-request `_meta`)
//! and answers `initialize` for clients of the revisions before it ([`rpc`], [`server`]). The
//! protocol layer is hand-written, over `serde_json`: see docs/mcp.md for why. Both transports feed
//! the same [`Server`].

pub mod app;
pub mod audit;
pub mod backend;
mod bind;
#[cfg(test)]
mod client_examples;
#[cfg(test)]
mod client_gen;
#[cfg(test)]
mod client_go;
#[cfg(test)]
mod client_types;
pub mod daemon;
#[cfg(test)]
mod docs_gen;
pub mod drain;
pub mod http;
mod keeper;
pub mod outputs;
pub mod policy;
pub mod prompts;
pub mod prototype_exports;
pub mod prototype_guide;
pub mod recording_files;
pub mod resources;
pub mod rpc;
pub mod safety;
pub mod scope;
mod selection;
pub mod server;
pub mod tasks;
pub mod tickets;
pub mod tools;
pub mod viewer;
pub mod watch;

use std::io::{BufRead, Write};
use std::sync::Arc;

pub use backend::{ApiBackend, Backend};
pub use drain::Drain;
pub use policy::Policy;
pub use safety::Safety;
pub use server::Server;
pub use tools::Toolsets;

/// A sink that writes each line to stdout, whole, under the stream's lock.
pub fn stdout_sink() -> tasks::Sink {
    Arc::new(|line: String| {
        let mut out = std::io::stdout().lock();
        // A closed stdout means the client is gone; its stdin closing ends the server.
        let _ = out.write_all(line.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush());
    })
}

/// Serves one client on stdin and stdout until stdin closes, with the toolsets
/// `SIMEE_MCP_TOOLSETS` names (default `core`), the tools `SIMEE_MCP_TOOLS` adds and
/// `SIMEE_MCP_DISABLED_TOOLS` removes, and the subscription pace `SIMEE_MCP_SCREEN_FPS` sets.
/// Nothing else may be written to stdout.
pub fn serve_stdio(backend: Arc<dyn Backend>) -> std::io::Result<()> {
    let toolsets = Toolsets::from_env().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    serve_stdio_with(backend, toolsets)
}

/// [`serve_stdio`] serving `toolsets` (`simee mcp --tools`, `--disable-tools`).
pub fn serve_stdio_with(backend: Arc<dyn Backend>, toolsets: Toolsets) -> std::io::Result<()> {
    let timing = server::Timing::from_env().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    serve_lines(&Server::with_timing(backend, stdout_sink(), timing, toolsets), std::io::stdin().lock(), &stdout_gone)
}

/// [`serve_stdio_with`] bound to the open broker session `session` (`simee mcp --session`): its calls
/// go to the session's device as the session's owner, and the session is heartbeated while it serves.
pub fn serve_stdio_session(backend: Arc<dyn Backend>, toolsets: Toolsets, session: &str) -> std::io::Result<()> {
    let timing = server::Timing::from_env().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let binding = bind::bind(session, backend, &Safety::shared(), timing.session).map_err(std::io::Error::other)?;
    let server = Server::with_safety(binding.backend.clone(), stdout_sink(), timing, toolsets, binding.safety.clone());
    serve_lines(&server, std::io::stdin().lock(), &stdout_gone)
}

/// Serves the lines of `input` to completion, answering through `sink`.
pub fn serve(backend: Arc<dyn Backend>, input: impl BufRead, sink: tasks::Sink, toolsets: Toolsets) -> std::io::Result<()> {
    serve_with(backend, input, sink, toolsets, server::Timing::default())
}

/// [`serve`] with `timing`. The server, and with it every subscription, ends when `input` does.
pub fn serve_with(
    backend: Arc<dyn Backend>,
    input: impl BufRead,
    sink: tasks::Sink,
    toolsets: Toolsets,
    timing: server::Timing,
) -> std::io::Result<()> {
    serve_lines(&Server::with_timing(backend, sink, timing, toolsets), input, &|| false)
}

/// Whether nothing reads our stdout any more.
fn stdout_gone() -> bool {
    #[cfg(unix)]
    {
        sim_api::hung_up(std::io::stdout())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// How often a server whose input ended looks whether its client still reads.
const CLIENT_LOOK: std::time::Duration = std::time::Duration::from_millis(100);

/// Serves `input` until it ends. A client that only finished sending still gets the answers to its
/// requests, for as long as [`drain::DRAIN`]; then, or as soon as `gone` says nobody reads them, what
/// still runs is canceled and given as long again to undo itself, since the process ends after this.
fn serve_lines(server: &Server, mut input: impl BufRead, gone: &dyn Fn() -> bool) -> std::io::Result<()> {
    // The client's responses to a question arrive on this same stream.
    server.ask_clients_to_confirm(server::ELICIT_TIMEOUT);
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        if !text.trim().is_empty() {
            server.handle_line(text.trim_end());
        }
    }
    let until = std::time::Instant::now() + drain::DRAIN;
    while !gone() && !server.drain(CLIENT_LOOK) && std::time::Instant::now() < until {}
    server.hang_up(drain::DRAIN);
    Ok(())
}
