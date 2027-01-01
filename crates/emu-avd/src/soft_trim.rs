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
    /// The guest's animation scales are 0 once it has booted: a scroll's frames are about a third shorter
    /// to show (docs/research/arm64-speed/frames.md). Not in [`DEFAULT`]: apps that wait for an animation see none.
    Animations,
}

/// Every trim, in the order a boot says them.
pub const ALL: [Trim; 2] = [Trim::BootAnimation, Trim::Animations];

/// The trims a boot has when `EMU_ARM_TRIMS` says nothing.
pub const DEFAULT: [Trim; 1] = [Trim::BootAnimation];

impl Trim {
    /// What `EMU_ARM_TRIMS` calls it.
    pub const fn name(self) -> &'static str {
        match self {
            Trim::BootAnimation => "boot-animation",
            Trim::Animations => "animations",
        }
    }

    /// The bootconfig entries it adds.
    pub const fn bootconfig(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trim::BootAnimation => &[("androidboot.debug.sf.nobootanimation", "1")],
            Trim::Animations => &[],
        }
    }

    /// A shell line for the guest once it has booted (the settings have no property), if the trim needs one. Three `settings put` calls and one line that says the scales as they are
    /// (the host prints it): each call takes seconds on this CPU.
    pub const fn guest_command(self) -> Option<&'static str> {
        match self {
            Trim::BootAnimation => None,
            Trim::Animations => Some(
                "settings put global window_animation_scale 0 2>&1; settings put global transition_animation_scale 0 2>&1; \
                 settings put global animator_duration_scale 0 2>&1; \
                 echo animation scales: $(settings get global window_animation_scale) $(settings get global transition_animation_scale) \
                 $(settings get global animator_duration_scale)",
            ),
        }
    }

    /// What a user has less of with it.
    pub const fn loses(self) -> &'static str {
        match self {
            Trim::BootAnimation => "the boot animation, which no window shows in a `-no-window` boot anyway (the same as `-no-boot-anim`)",
            Trim::Animations => {
                "window, transition and animator animations (the animation scales are 0, as UI test runs set them): an app that waits for one never sees it"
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
    fn animations_are_asked_for_and_set_the_three_scales() {
        assert!(!DEFAULT.contains(&Trim::Animations));
        assert_eq!(parse(Some("default,animations")), Ok(vec![Trim::BootAnimation, Trim::Animations]));
        let command = Trim::Animations.guest_command().expect("a command");
        assert_eq!(command.matches("put global").count(), 3, "{command}");
        assert!(command.contains("echo animation scales:"), "says what they are: {command}");
        assert!(command.contains("animator_duration_scale 0"), "{command}");
        assert!(Trim::BootAnimation.guest_command().is_none());
    }
}
