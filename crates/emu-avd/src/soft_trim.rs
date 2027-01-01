//! What a boot on simee's own arm64 CPU leaves out (`EMU_ARM_CPU=interpreter`, #6233). That CPU runs the guest's kernel one
//! instruction at a time, so an Android first boot takes about an hour of guest time on a hosted runner, and what the guest does
//! that nobody waits for takes that hour too. Each [`Trim`] is something the guest is told not to do, by a bootconfig entry
//! (`androidboot.*`, which init turns into `ro.boot.*`). No image file is changed, and no other CPU gets any of them. (Stock's
//! `qemu-props` service can't carry others: the guest's SELinux lets it set only `vendor.` names, so a trim that needs another
//! property would go in the ramdisk's `build.prop`, as `slow_guest.rs`'s does.)
//!
//! [`DEFAULT`] holds the trims that cost the user no security feature. What would turn one off isn't in it.

use std::fmt;

/// `EMU_ARM_TRIMS`: `default` (or unset), `none`, or names separated by commas.
pub const ENV: &str = "EMU_ARM_TRIMS";

/// One thing a boot on simee's own arm64 CPU does without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trim {
    /// SurfaceFlinger doesn't start `bootanim`: its frames cost the guest's graphics stack the whole time the system server starts.
    BootAnimation,
    /// SurfaceFlinger doesn't prime its render engine's shader cache at its start (`service.sf.prime_shader_cache=0`): 120 shaders
    /// that SwiftShader compiles on one thread while System UI waits for it. Shaders compile when first drawn instead. Not in
    /// [`DEFAULT`]: a way to measure it (#6233) before anyone decides.
    ShaderPriming,
}

/// Every trim, in the order a boot says them.
pub const ALL: [Trim; 2] = [Trim::BootAnimation, Trim::ShaderPriming];

/// The trims a boot has when `EMU_ARM_TRIMS` says nothing.
pub const DEFAULT: [Trim; 1] = [Trim::BootAnimation];

impl Trim {
    /// What `EMU_ARM_TRIMS` calls it.
    pub const fn name(self) -> &'static str {
        match self {
            Trim::BootAnimation => "boot-animation",
            Trim::ShaderPriming => "shader-priming",
        }
    }

    /// The bootconfig entries it adds.
    pub const fn bootconfig(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[("androidboot.debug.sf.nobootanimation", "1")],
            Trim::ShaderPriming => &[],
        }
    }

    /// The properties it adds to the ramdisk's own `build.prop` (init reads it before anything starts, and takes any name from it:
    /// stock's `qemu-props` can set only `vendor.` ones, and a bootconfig entry only `ro.boot.` ones).
    pub const fn ramdisk_props(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[],
            Trim::ShaderPriming => &[("service.sf.prime_shader_cache", "0")],
        }
    }

    /// What a user has less of with it.
    pub const fn loses(self) -> &'static str {
        match self {
            Trim::BootAnimation => "the boot animation, which no window shows in a `-no-window` boot anyway (the same as `-no-boot-anim`)",
            Trim::ShaderPriming => {
                "SurfaceFlinger's shader priming: the shaders compile when first drawn, so an app's first frames may cost more"
            }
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
        assert!(why.contains("`speed`") && why.contains("boot-animation") && why.contains(ENV), "{why}");
        assert!(parse(Some("none,boot-animation")).is_err(), "`none` stands alone");
    }

    #[test]
    fn every_trim_has_a_unique_name_and_says_what_it_costs() {
        for (i, t) in ALL.iter().enumerate() {
            assert!(!t.loses().is_empty());
            assert!(ALL[i + 1..].iter().all(|u| u.name() != t.name()));
            assert!(t.bootconfig().iter().all(|(k, _)| k.starts_with("androidboot.")), "{t}");
        }
        assert!(DEFAULT.iter().all(|t| ALL.contains(t)));
    }

    #[test]
    fn shader_priming_is_asked_for_by_name_and_is_not_a_default() {
        assert!(!DEFAULT.contains(&Trim::ShaderPriming));
        assert_eq!(parse(Some("default,shader-priming")), Ok(vec![Trim::BootAnimation, Trim::ShaderPriming]));
        assert_eq!(parse(Some("shader-priming")), Ok(vec![Trim::ShaderPriming]));
        assert_eq!(Trim::ShaderPriming.ramdisk_props(), [("service.sf.prime_shader_cache", "0")]);
        assert!(Trim::ShaderPriming.bootconfig().is_empty() && Trim::BootAnimation.ramdisk_props().is_empty());
    }
}
