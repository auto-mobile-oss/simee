//! What `users`, `getprop` and `exec {root: true}` run over adb (#2474): `pm list users`,
//! `am get-current-user`, the bare `getprop`, and the probe for root. `pm` and `am` exit 0 when
//! they fail, so every parse looks at the text. Parsing is `sim_core::android_users`,
//! `sim_core::getprop` and `sim_core::root_access`.

use std::collections::BTreeMap;

use sim_core::root_access::{self, Access};

use crate::apps::Adb;

impl Adb {
    /// Every user and the current one (`None` when `am` couldn't say, as on a release with no
    /// `get-current-user`).
    pub fn users(&self) -> Result<(Vec<sim_core::android_users::User>, Option<u32>), String> {
        let (_, out) = self.shell_output("pm list users", self.deadlines.query)?;
        let users = sim_core::android_users::parse_list(&out)?;
        let current = self
            .shell_output("am get-current-user", self.deadlines.query)
            .ok()
            .and_then(|(_, o)| sim_core::android_users::parse_current(&o));
        Ok((users, current))
    }

    /// All the device's system properties, from one `getprop`.
    pub fn properties(&self) -> Result<BTreeMap<String, String>, String> {
        let props = sim_core::getprop::parse(&self.shell("getprop", self.deadlines.query)?);
        if props.is_empty() {
            return Err("`getprop` listed no properties".to_owned());
        }
        Ok(props)
    }

    /// How a command runs as root on this device, or why it can't: adbd's own root, else `su 0`.
    /// Nothing but `id -u`, `su 0 id -u` and two `getprop`s (for the message) runs.
    pub fn root_access(&self) -> Result<Access, String> {
        let id = self.shell_output("id -u", self.deadlines.query).map(|(_, o)| o).unwrap_or_default();
        let su = if id.trim() == "0" { None } else { self.shell_output("su 0 id -u", self.deadlines.query).ok() };
        let su_ref = su.as_ref().map(|(ok, out)| (*ok, out.as_str()));
        root_access::decide(&id, su_ref).map_err(|why| {
            let prop = |k: &str| self.shell(&format!("getprop {k}"), self.deadlines.query).unwrap_or_default();
            root_access::refusal(&prop("ro.build.type"), &prop("ro.debuggable"), &why)
        })
    }
}
