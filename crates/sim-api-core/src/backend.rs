//! Runs a method's native or stock path (#2428) once its declaration is known. Which paths a method
//! has is `simee-api`'s table (its `backend.rs`), which calls this; a crate below it is handed the
//! declaration.

use serde_json::Value;
use sim_core::backend::{Declared, Requested, Support};
use sim_core::platform::Platform;

use crate::params::str_param;

/// Runs `method`, whose paths on `platform` are `declared`, by the `backend` its parameters ask for.
/// `native` and `stock` are `(check, act)` pairs given `ctx`, as `sim_core::backend::run` takes them;
/// `os` gives the device's OS major version, read only when a declared path has a minimum. An object
/// result carries `backend_used` and, after a fallback, `fallback_reason`.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn run<C, N, S>(
    method: &str,
    platform: Platform,
    declared: &Declared,
    p: &Value,
    ctx: &mut C,
    os: impl FnOnce(&mut C) -> Option<u32>,
    native: (impl FnOnce(&mut C) -> Result<N, String>, impl FnOnce(&mut C, N) -> Result<Value, String>),
    stock: (impl FnOnce(&mut C) -> Result<S, String>, impl FnOnce(&mut C, S) -> Result<Value, String>),
) -> Result<Value, String> {
    let requested = Requested::parse(str_param(p, "backend"))?;
    let needs_os = matches!(declared.native, Support::Since(_)) || matches!(declared.stock, Support::Since(_));
    let version = if needs_os { os(ctx) } else { None };
    let plan = sim_core::backend::plan(requested, declared, version).map_err(|e| format!("{method} on {}: {e}", platform.as_str()))?;
    let (value, report) = sim_core::backend::run(&plan, declared.mutating, ctx, native, stock)?;
    Ok(report.stamp(value))
}
