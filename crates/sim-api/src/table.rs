//! What the drivers (`simee-api-engine`) call of the table (#2633), registered before they can.

use sim_api_engine::table::{Table, register};

use crate::methods;
use crate::session_broker::alerts as policies;

// What the drivers' tests name as `crate::table`, for the ones that run up here.
#[cfg(test)]
#[allow(unused_imports)] // On Windows fewer of them run.
pub(crate) use methods::{call, resolve};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use sim_api_engine::table::{alerts, methods, platforms};

/// Every way into this crate that reaches a driver calls this first.
pub(crate) fn register_table() {
    register(Table {
        call: methods::call,
        resolve: methods::resolve,
        dispatch: methods::dispatch,
        apart: methods::apart,
        platforms: methods::platforms,
        methods: methods::METHODS,
        ios_state_id: methods::ios_state_id,
        ios_device_exists: methods::ios_device_exists,
        simulators: methods::simulators,
        device_set: methods::device_set,
        environment_set: methods::environment_set,
        host_admission: methods::host_admission,
        serve_stream: |stream, canned, call| crate::serve_stream(stream, canned, call),
        alerts_of: policies::of,
        alerts_any: policies::any,
        alerts_set: policies::set,
    });
}
