//! What a boot on simee's own arm64 CPU leaves out (`EMU_ARM_CPU=interpreter`, #6233). That CPU runs the guest's kernel one
//! instruction at a time, so an Android first boot takes about an hour of guest time on a hosted runner, and what the guest does
//! that nobody waits for takes that hour too. Each [`Trim`] is something the guest is told not to do, by a bootconfig entry
//! (`androidboot.*`, which init turns into `ro.boot.*`) or a property in the ramdisk's `build.prop`, which init loads first (as
//! `slow_guest.rs`'s and `java_heap.rs`'s are; the image's own lines for the same names are made comments over the system disk's
//! copy in memory). Stock's `qemu-props` can't carry them: it sets only `vendor.` names. No image file is changed, and no other CPU
//! gets any of them.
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
    /// The package manager's first-boot dexopt only extracts each package's dex (`pm.dexopt.first-boot=extract`) instead of verifying
    /// it with `dex2oat`. On the API 36 `default` image it ran `dex2oat` for 20 packages that live in updatable modules, 90 to 140 s
    /// each, while the system server's boot waited.
    FirstBootDexopt,
    /// Zygote doesn't load the graphics driver before it forks (`ro.zygote.disable_gl_preload`).
    GlPreload,
}

/// Every trim, in the order a boot says them.
pub const ALL: [Trim; 3] = [Trim::BootAnimation, Trim::FirstBootDexopt, Trim::GlPreload];

/// The trims a boot has when `EMU_ARM_TRIMS` says nothing.
pub const DEFAULT: [Trim; 1] = [Trim::BootAnimation];

impl Trim {
    /// What `EMU_ARM_TRIMS` calls it.
    pub const fn name(self) -> &'static str {
        match self {
            Trim::BootAnimation => "boot-animation",
            Trim::FirstBootDexopt => "first-boot-dexopt",
            Trim::GlPreload => "gl-preload",
        }
    }

    /// The bootconfig entries it adds.
    pub const fn bootconfig(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[("androidboot.debug.sf.nobootanimation", "1")],
            Trim::FirstBootDexopt | Trim::GlPreload => &[],
        }
    }

    /// The properties it adds to the ramdisk's `build.prop`.
    pub const fn props(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[],
            Trim::FirstBootDexopt => &[
                ("pm.dexopt.first-boot", "extract"),
                ("pm.dexopt.boot-after-ota", "extract"),
                ("pm.dexopt.boot-after-mainline-update", "extract"),
            ],
            Trim::GlPreload => &[("ro.zygote.disable_gl_preload", "true")],
        }
    }

    /// What a user has less of with it.
    pub const fn loses(self) -> &'static str {
        match self {
            Trim::BootAnimation => "the boot animation, which no window shows in a `-no-window` boot anyway (the same as `-no-boot-anim`)",
            Trim::FirstBootDexopt => {
                "the verification the boot's dexopt does for apps in updatable modules: their first start verifies classes as they load"
            }
            Trim::GlPreload => "zygote's head start on the graphics driver: each app loads it when it first draws",
        }
    }
}

/// The properties `trims` add, in order.
pub fn props(trims: &[Trim]) -> Vec<(&'static str, &'static str)> {
    trims.iter().flat_map(|t| t.props().iter().copied()).collect()
}

/// [`props`] as a property file's lines.
pub fn lines(trims: &[Trim]) -> String {
    props(trims).iter().map(|(name, value)| format!("{name}={value}\n")).collect()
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
        assert_eq!(parse(Some("first-boot-dexopt,boot-animation")), Ok(vec![Trim::FirstBootDexopt, Trim::BootAnimation]));
    }

    #[test]
    fn a_name_that_isnt_one_is_an_error_that_lists_them() {
        let why = parse(Some("boot-animation,speed")).expect_err("no such trim");
        assert!(why.contains("`speed`") && why.contains("boot-animation") && why.contains(ENV), "{why}");
        assert!(parse(Some("none,boot-animation")).is_err(), "`none` stands alone");
    }

    #[test]
    fn the_properties_go_into_one_file_in_the_order_of_the_trims() {
        assert_eq!(lines(&[]), "");
        assert_eq!(lines(&[Trim::BootAnimation]), "");
        assert_eq!(
            lines(&[Trim::GlPreload, Trim::FirstBootDexopt]),
            "ro.zygote.disable_gl_preload=true\npm.dexopt.first-boot=extract\npm.dexopt.boot-after-ota=extract\n\
             pm.dexopt.boot-after-mainline-update=extract\n"
        );
    }

    #[test]
    fn every_trim_has_a_unique_name_and_says_what_it_costs() {
        for (i, t) in ALL.iter().enumerate() {
            assert!(!t.loses().is_empty());
            assert!(ALL[i + 1..].iter().all(|u| u.name() != t.name()));
            assert!(t.bootconfig().iter().all(|(k, _)| k.starts_with("androidboot.")), "{t}");
            assert!(!t.bootconfig().is_empty() || !t.props().is_empty(), "{t} changes nothing");
        }
        assert!(DEFAULT.iter().all(|t| ALL.contains(t)));
    }
}
