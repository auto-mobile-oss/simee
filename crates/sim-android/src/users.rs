//! What `users`, `getprop` and `exec {root: true}` run over adb (#2474): `pm list users`,
//! `am get-current-user`, the bare `getprop`, and the probe for root. `pm` and `am` exit 0 when
//! they fail, so every parse looks at the text. Parsing is `sim_guest::android_users`,
//! `sim_guest::getprop` and `sim_guest::root_access`.

use std::collections::BTreeMap;

use sim_guest::root_access::{self, Access};

use crate::apps::Adb;
use crate::files::Allow;

impl Adb {
    /// Every user and the current one (`None` when `am` couldn't say, as on a release with no
    /// `get-current-user`).
    pub fn users(&self) -> Result<(Vec<sim_guest::android_users::User>, Option<u32>), String> {
        let (_, out) = self.shell_output("pm list users", self.deadlines.query)?;
        let users = sim_guest::android_users::parse_list(&out)?;
        let current = self
            .shell_output("am get-current-user", self.deadlines.query)
            .ok()
            .and_then(|(_, o)| sim_guest::android_users::parse_current(&o));
        Ok((users, current))
    }

    /// All the device's system properties, from one `getprop`.
    pub fn properties(&self) -> Result<BTreeMap<String, String>, String> {
        let props = sim_guest::getprop::parse(&self.shell("getprop", self.deadlines.query)?);
        if props.is_empty() {
            return Err("`getprop` listed no properties".to_owned());
        }
        Ok(props)
    }

    /// How a command runs as root on this device, or why it can't: the one probe, `Adb::root`
    /// (adbd's own root, else `su 0`; never `adb root`, which restarts adbd). An adb failure is
    /// returned as it is; only a device that answered and has no root gets the refusal, with the
    /// build's type from two `getprop`s.
    pub fn root_access(&self) -> Result<Access, String> {
        match self.probe_root(Allow::default())? {
            Ok(crate::files::Access::Su) => Ok(Access::Su),
            Ok(_) => Ok(Access::Adbd),
            Err(why) => {
                let prop = |k: &str| self.shell(&format!("getprop {k}"), self.deadlines.query).unwrap_or_default();
                Err(root_access::refusal(&prop("ro.build.type"), &prop("ro.debuggable"), &why))
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use sim_guest::root_access::Access;

    use crate::testing::AdbRig;

    #[test]
    fn root_through_su_and_the_prefix_agree() {
        let rig = AdbRig::new("rootsu");
        let adb = rig.adb("emulator-5554");
        assert_eq!(adb.root_access(), Ok(Access::Su));
        assert_eq!(adb.root_prefix(), Ok(vec!["su".to_owned(), "0".to_owned()]));
    }

    #[test]
    fn a_user_build_is_refused_with_its_build_type() {
        let rig = AdbRig::new("rootuser");
        rig.fake.no_root();
        let e = rig.adb("emulator-5554").root_access().expect_err("no root");
        assert!(e.contains("ro.build.type=user") && e.contains("not run as the shell user"), "{e}");
    }

    /// An adb that can reach no device (offline, not found, unauthorized) is an adb error, with
    /// the adb binary's own words, not a device with no root.
    #[test]
    fn adbs_own_failures_through_the_binary_are_adb_errors() {
        for said in ["error: device offline", "error: device 'emulator-5554' not found", "error: device unauthorized."] {
            let rig = AdbRig::new("rootadberr");
            rig.fake.adb_error(said);
            let adb = rig.adb("emulator-5554");
            let e = adb.root_access().expect_err("adb failed");
            assert!(e.contains(said.trim_start_matches("error: ")) && !e.contains("can't run a program as root"), "{said}: {e}");
            assert_eq!(adb.root_prefix().expect_err("same probe"), e);
        }
    }

    /// An adb that can't run is an adb error, not a device of an unknown build type.
    #[test]
    fn an_unreachable_device_is_an_adb_error_not_a_user_build() {
        let rig = AdbRig::new("rootoffline");
        let mut adb = rig.adb("emulator-5554");
        adb.adb = std::path::PathBuf::new();
        let e = adb.root_access().expect_err("no adb");
        assert!(!e.contains("unknown build type") && !e.contains("can't run a program as root"), "{e}");
        assert_eq!(adb.root_prefix().expect_err("same probe"), e);
    }
}
