//! What a boot on simee's own arm64 CPU leaves out (`EMU_ARM_CPU=interpreter`, #6233). That CPU runs the guest's kernel one
//! instruction at a time, so an Android first boot takes about an hour of guest time on a hosted runner, and what the guest does
//! that nobody waits for takes that hour too. Each [`Trim`] is something the guest is told not to do, by a bootconfig entry
//! (`androidboot.*`, which init turns into `ro.boot.*`). No image file is changed, and no other CPU gets any of them. (Stock's
//! `qemu-props` service can't carry others: the guest's SELinux lets it set only `vendor.` names, so a trim that needs another
//! property would go in the ramdisk's `build.prop`, as `slow_guest.rs`'s does.)
//!
//! [`DEFAULT`] holds the trims that cost the user no security feature. What would turn one off isn't in it: those trims exist, so that
//! a boot can measure them (`EMU_ARM_TRIMS=name`), and are a choice for the owner (docs/research/arm64-speed/boot-work.md).

use std::fmt;

/// `EMU_ARM_TRIMS`: `default` (or unset), `none`, or names separated by commas.
pub const ENV: &str = "EMU_ARM_TRIMS";

/// One thing a boot on simee's own arm64 CPU does without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trim {
    /// SurfaceFlinger doesn't start `bootanim`: its frames cost the guest's graphics stack the whole time the system server starts.
    BootAnimation,
    /// The kernel waits for RCU grace periods by interrupting every CPU instead of waiting for them to pass a quiet state.
    RcuExpedited,
    /// The kernel's audit subsystem doesn't format SELinux denials (`avc: denied ...`) into its log; SELinux still enforces.
    AuditOff,
    /// Kernel page table isolation (KPTI) off: the kernel stays mapped while user code runs, so a system call switches no page tables.
    KptiOff,
    /// The Spectre-v2 and Spectre-v4 mitigations and KPTI off (`mitigations=off`).
    MitigationsOff,
    /// Pages are not zeroed when allocated (`init_on_alloc=0`).
    InitOnAllocOff,
    /// Copies between kernel and user memory are not bounds-checked against the object they touch.
    UsercopyOff,
}

/// Every trim, in the order a boot says them.
pub const ALL: [Trim; 7] =
    [Trim::BootAnimation, Trim::RcuExpedited, Trim::AuditOff, Trim::KptiOff, Trim::MitigationsOff, Trim::InitOnAllocOff, Trim::UsercopyOff];

/// The trims a boot has when `EMU_ARM_TRIMS` says nothing.
pub const DEFAULT: [Trim; 1] = [Trim::BootAnimation];

impl Trim {
    /// What `EMU_ARM_TRIMS` calls it.
    pub const fn name(self) -> &'static str {
        match self {
            Trim::BootAnimation => "boot-animation",
            Trim::RcuExpedited => "rcu-expedited",
            Trim::AuditOff => "audit-off",
            Trim::KptiOff => "kpti-off",
            Trim::MitigationsOff => "mitigations-off",
            Trim::InitOnAllocOff => "init-on-alloc-off",
            Trim::UsercopyOff => "usercopy-off",
        }
    }

    /// The bootconfig entries it adds.
    pub const fn bootconfig(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[("androidboot.debug.sf.nobootanimation", "1")],
            _ => &[],
        }
    }

    /// The kernel command line words it adds.
    pub const fn cmdline(self) -> &'static [&'static str] {
        match self {
            Trim::BootAnimation => &[],
            Trim::RcuExpedited => &["rcupdate.rcu_expedited=1"],
            Trim::AuditOff => &["audit=0"],
            Trim::KptiOff => &["kpti=0"],
            Trim::MitigationsOff => &["mitigations=off", "kpti=0"],
            Trim::InitOnAllocOff => &["init_on_alloc=0"],
            Trim::UsercopyOff => &["hardened_usercopy=off"],
        }
    }

    /// What a user has less of with it.
    pub const fn loses(self) -> &'static str {
        match self {
            Trim::BootAnimation => "the boot animation, which no window shows in a `-no-window` boot anyway (the same as `-no-boot-anim`)",
            Trim::RcuExpedited => "some idle time: the guest's kernel interrupts its CPUs for every RCU grace period, all the time it runs",
            Trim::AuditOff => "SELinux denial messages (`avc: denied`) in the guest's kernel log and logcat; SELinux enforces as before",
            Trim::KptiOff => "kernel page table isolation, the guest's defense against Meltdown-class attacks by its own programs",
            Trim::MitigationsOff => "the guest kernel's Spectre and Meltdown mitigations",
            Trim::InitOnAllocOff => "the guest kernel's zeroing of new pages, a defense against leaks of old memory",
            Trim::UsercopyOff => "the guest kernel's bounds checks on copies to and from user memory (hardened usercopy)",
        }
    }
}

impl fmt::Display for Trim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The trims `var` (`EMU_ARM_TRIMS`'s value) asks for, or an error that lists the names.
pub fn parse(var: Option<&str>) -> Result<Vec<Trim>, String> {
    let var = var.map(str::trim).unwrap_or("");
    match var {
        "" | "default" => return Ok(DEFAULT.to_vec()),
        "none" => return Ok(Vec::new()),
        _ => {}
    }
    let mut trims = Vec::new();
    for name in var.split(',').map(str::trim) {
        let trim = match name {
            "default" => {
                for t in DEFAULT {
                    if !trims.contains(&t) {
                        trims.push(t);
                    }
                }
                continue;
            }
            name => ALL.into_iter().find(|t| t.name() == name).ok_or_else(|| {
                let names: Vec<_> = ALL.iter().map(|t| t.name()).collect();
                format!("{ENV}: `{name}` isn't a trim; use `default`, `none` or names from {}", names.join(", "))
            })?,
        };
        if !trims.contains(&trim) {
            trims.push(trim);
        }
    }
    Ok(trims)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_is_the_default_and_none_is_nothing() {
        assert_eq!(parse(None), Ok(DEFAULT.to_vec()));
        assert_eq!(parse(Some("")), Ok(DEFAULT.to_vec()));
        assert_eq!(parse(Some(" default ")), Ok(DEFAULT.to_vec()));
        assert_eq!(parse(Some("none")), Ok(Vec::new()));
    }

    #[test]
    fn names_are_taken_once_and_in_the_order_given() {
        assert_eq!(parse(Some("boot-animation, boot-animation")), Ok(vec![Trim::BootAnimation]));
        assert_eq!(parse(Some("default,boot-animation")), Ok(DEFAULT.to_vec()));
    }

    #[test]
    fn a_name_that_isnt_one_is_an_error_that_lists_them() {
        let why = parse(Some("boot-animation,speed")).expect_err("no such trim");
        assert!(why.contains("kpti-off"), "{why}");
        assert!(why.contains("`speed`") && why.contains("boot-animation") && why.contains(ENV), "{why}");
        assert!(parse(Some("none,boot-animation")).is_err(), "`none` stands alone");
    }

    #[test]
    fn every_trim_has_a_unique_name_and_says_what_it_costs() {
        for (i, t) in ALL.iter().enumerate() {
            assert!(!t.loses().is_empty());
            assert!(ALL[i + 1..].iter().all(|u| u.name() != t.name()));
            assert!(t.bootconfig().iter().all(|(k, _)| k.starts_with("androidboot.")), "{t}");
            assert!(t.cmdline().iter().all(|w| !w.contains(' ') && w.contains('=')), "{t}");
        }
        assert!(DEFAULT.iter().all(|t| ALL.contains(t)));
    }
}
