//! What an iOS call's refusal says when the service's own words are no help (#4205): `The request
//! to open "x" failed.`, `Source is not authorized` and `Mach error 5` become a sentence that
//! names the cause and the way out. Pure: the raw text in, the message out. A text it doesn't
//! recognize is returned as it came, so no other failure is hidden.

/// A `launch` failure of `bundle`. The service words an app that isn't installed as `The request
/// to open "<bundle>" failed.`; `installed` is asked only then, and `Some(false)` (the app isn't
/// on the device) is the case that is rewritten. Any other launch failure keeps its text.
pub fn launch_failed(bundle: &str, raw: &str, installed: impl FnOnce() -> Option<bool>) -> String {
    let opens = raw.contains(&format!("The request to open \"{bundle}\" failed"));
    if opens && installed() == Some(false) {
        return not_installed(bundle);
    }
    raw.to_owned()
}

/// A `push` failure to `bundle`. `Source is not authorized` is the service's answer for an app
/// that isn't installed and for one that hasn't been allowed to show notifications.
pub fn push_failed(bundle: &str, raw: &str, installed: impl FnOnce() -> Option<bool>) -> String {
    if !raw.contains("Source is not authorized") {
        return raw.to_owned();
    }
    if installed() == Some(false) {
        return not_installed(bundle);
    }
    format!(
        "the device refused the push for `{bundle}`: the app hasn't been allowed to show notifications (launch it and allow them when it asks)"
    )
}

/// The refusal of a `keyboard_language` that can't be a language: a locale identifier is letters,
/// digits and one or more `_` or `-` parts (`fr`, `fr_FR`, `zh-Hans`).
pub fn check_keyboard_language(language: &str) -> Result<(), String> {
    let parts: Vec<&str> = language.split(['_', '-']).collect();
    let word = |p: &&str| !p.is_empty() && p.len() <= 8 && p.chars().all(|c| c.is_ascii_alphanumeric());
    if parts.iter().all(word) && parts[0].len() <= 3 && parts[0].chars().all(|c| c.is_ascii_alphabetic()) {
        return Ok(());
    }
    Err(format!("`{language}` isn't a language identifier: give a locale such as `fr_FR`, `en_US` or `zh-Hans`"))
}

/// The keyboard bridge's name for `language`: `en-US` is `en_US` to it, and a language alone is its
/// home region's keyboard, where the runtime takes its first by name (`de` is `de_AT`, #4858).
pub fn keyboard_locale(language: &str) -> Result<String, String> {
    check_keyboard_language(language)?;
    const HOME: &[(&str, &str)] =
        &[("de", "de_DE"), ("en", "en_US"), ("es", "es_ES"), ("fr", "fr_FR"), ("it", "it_IT"), ("nl", "nl_NL"), ("pt", "pt_BR")];
    if let Some((_, home)) = HOME.iter().find(|(l, _)| l.eq_ignore_ascii_case(language)) {
        return Ok((*home).to_owned());
    }
    Ok(match language.rsplit_once('-') {
        // The last part is a region (`US`, `419`), not a script (`Hans`).
        Some((head, region)) if region.len() == 2 || region.chars().all(|c| c.is_ascii_digit()) => {
            format!("{head}_{}", region.to_ascii_uppercase())
        }
        _ => language.to_owned(),
    })
}

/// A `keyboard_language` failure of `language`: the keyboard bridge's `Mach error 5`.
pub fn keyboard_language_failed(language: &str, raw: &str) -> String {
    if raw.contains("Mach error 5") {
        return format!(
            "the device's keyboard refused the language `{language}`: it isn't one this runtime has a keyboard for (try `fr_FR` or `en_US`)"
        );
    }
    raw.to_owned()
}

fn not_installed(bundle: &str) -> String {
    format!("`{bundle}` isn't installed on this device: `apps` lists the bundle ids that are")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyboard_language_takes_either_separator_and_its_home_region() {
        for (given, name) in [
            ("en-US", "en_US"),
            ("de", "de_DE"),
            ("de_AT", "de_AT"),
            ("zh-Hans", "zh-Hans"),
            ("zh-Hant-TW", "zh-Hant_TW"),
            ("ja", "ja"),
            ("es-419", "es_419"),
        ] {
            assert_eq!(keyboard_locale(given).as_deref(), Ok(name), "{given}");
        }
        assert!(keyboard_locale("not a language").is_err());
    }

    const OPEN: &str = "launch failed: The request to open \"com.nope.missing\" failed.";

    #[test]
    fn a_launch_of_an_app_that_isnt_installed_names_the_cause() {
        assert_eq!(
            launch_failed("com.nope.missing", OPEN, || Some(false)),
            "`com.nope.missing` isn't installed on this device: `apps` lists the bundle ids that are"
        );
    }

    #[test]
    fn a_launch_failure_that_isnt_that_keeps_its_text() {
        assert_eq!(launch_failed("com.nope.missing", OPEN, || Some(true)), OPEN, "installed: the service's text is all there is");
        assert_eq!(launch_failed("com.nope.missing", OPEN, || None), OPEN, "the list couldn't be read");
        let other = "launch failed: the app is being updated";
        assert_eq!(launch_failed("com.nope.missing", other, || panic!("not asked")), other);
        assert_eq!(launch_failed("com.other", OPEN, || panic!("not asked")), OPEN, "another bundle's text");
    }

    #[test]
    fn a_refused_push_says_why() {
        let raw = "push failed: Source is not authorized";
        assert!(push_failed("com.nope.missing", raw, || Some(false)).starts_with("`com.nope.missing` isn't installed"));
        let allowed = push_failed("com.example.app", raw, || Some(true));
        assert!(allowed.contains("hasn't been allowed to show notifications") && !allowed.contains("Source is not"), "{allowed}");
        assert!(push_failed("com.example.app", raw, || None).contains("notifications"));
        assert_eq!(push_failed("com.example.app", "push failed: bad payload", || panic!("not asked")), "push failed: bad payload");
    }

    #[test]
    fn a_keyboard_language_that_cant_be_one_is_refused_before_the_device_is_asked() {
        for good in ["fr", "fr_FR", "en-US", "zh-Hans", "zh_Hans_CN", "haw"] {
            assert_eq!(check_keyboard_language(good), Ok(()), "{good}");
        }
        for bad in ["zz_bad!", "", "_", "fr_", "1x", "english_language", "fr FR", "../x"] {
            let e = check_keyboard_language(bad).expect_err(bad);
            assert!(e.contains(&format!("`{bad}`")) && e.contains("fr_FR"), "{e}");
        }
    }

    #[test]
    fn mach_error_5_names_the_language() {
        let e = keyboard_language_failed("zz_BAD", "keyboard language failed: Mach error 5");
        assert!(e.contains("`zz_BAD`") && !e.contains("Mach"), "{e}");
        assert_eq!(keyboard_language_failed("fr_FR", "boot the device first"), "boot the device first");
    }
}
