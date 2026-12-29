//! A boot of the Android image exactly as Google ships it. By default emu changes a few things of it in memory, to boot faster or past a
//! known fault (docs/android.md, "What emu changes in the Android image"). [`FLAG`] or [`CONFIG_KEY`] turns all of that off at once.
//!
//! Only the image counts: the board, the renderer, the CPU, the boot properties and the AVD's own user data are the same either way.

/// For one boot.
pub const FLAG: &str = "-unmodified-image";

/// For one AVD, in its `config.ini`: `unmodified`, or `fast` (the default).
pub const CONFIG_KEY: &str = "simee.image";

/// What asks for the image as shipped, `flag` being whether [`FLAG`] was given and `config` [`CONFIG_KEY`]'s value. None is the default,
/// and an error a value that is neither.
pub fn asked(flag: bool, config: Option<&str>) -> Result<Option<String>, String> {
    let config = match config {
        None | Some("" | "fast") => None,
        Some("unmodified") => Some(format!("{CONFIG_KEY}=unmodified")),
        Some(other) => return Err(format!("{CONFIG_KEY}={other}: expected unmodified or fast")),
    };
    Ok(if flag { Some(FLAG.to_string()) } else { config })
}

/// Refuses a boot that asks for the image as shipped (`by`) and for a change to it: each of `changes` is what asks for one, and whether
/// it was asked for.
pub fn refuse_changes(by: &str, changes: &[(&str, bool)]) -> Result<(), String> {
    let asked: Vec<&str> = changes.iter().filter(|(_, asked)| *asked).map(|(what, _)| *what).collect();
    if asked.is_empty() {
        return Ok(());
    }
    Err(format!("{by} boots the Android image as shipped, and {} would change it: take one of them away", asked.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_or_the_avd_asks_for_the_image_as_shipped() {
        assert_eq!(asked(false, None), Ok(None));
        assert_eq!(asked(false, Some("")), Ok(None));
        assert_eq!(asked(false, Some("fast")), Ok(None));
        assert_eq!(asked(false, Some("unmodified")), Ok(Some("simee.image=unmodified".into())));
        for config in [None, Some("fast"), Some("unmodified")] {
            assert_eq!(asked(true, config), Ok(Some("-unmodified-image".into())), "{config:?}");
        }
        for flag in [false, true] {
            assert_eq!(asked(flag, Some("stock")).expect_err("neither"), "simee.image=stock: expected unmodified or fast");
        }
    }

    #[test]
    fn a_change_that_is_asked_for_too_is_named() {
        assert_eq!(refuse_changes(FLAG, &[("-balloon", false), ("-debug-boot", false)]), Ok(()));
        let why = refuse_changes(FLAG, &[("-balloon", true), ("-debug-boot", false), ("a CA", true)]).expect_err("two");
        assert_eq!(
            why,
            "-unmodified-image boots the Android image as shipped, and -balloon and a CA would change it: take one of them away"
        );
    }
}
