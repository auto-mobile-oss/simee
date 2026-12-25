//! The SDK emulator's flags that configure the guest at boot (#3595): `-timezone`,
//! `-change-locale`, `-change-language`, `-change-country`, `-selinux`, `-lowram`,
//! `-append-userspace-opt`, `-bootchart`, `-dalvik-vm-checkjni`, `-feature`, `-phone-number` and
//! `-no-sim`. What each takes, stock's words for a value it refuses, and the properties each one
//! gives the guest. Pure, so an API method can boot a device with them too; `apps/emu` puts the
//! result in the bootconfig, the kernel command line, the `qemu-props` and the modem.
//!
//! Every name and rule here was read from SDK emulator 37.2.13's own runs on API 30 and API 36
//! google_apis images (docs/android.md, "Guest configuration flags").

/// What the flags of one launch ask for; the default asks for nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuestFlags {
    /// `-timezone`: the guest's zone instead of the host's.
    pub timezone: Option<String>,
    pub locale: LocaleChange,
    /// `-selinux permissive` (or `disabled`, which stock turns into it).
    pub selinux_permissive: bool,
    /// `-lowram`: the AVD's `hw.ramSize` as it is, with no memory added.
    pub low_ram: bool,
    /// `-append-userspace-opt KEY=VALUE`, in order.
    pub userspace_opts: Vec<(String, String)>,
    /// `-bootchart`: the seconds init is asked to chart.
    pub bootchart: Option<u16>,
    /// `-dalvik-vm-checkjni`.
    pub check_jni: bool,
    /// `-phone-number`: the SIM's own number, digits only.
    pub phone_number: Option<String>,
    /// `-no-sim`.
    pub no_sim: bool,
}

/// The bootconfig key of `-dalvik-vm-checkjni`, and its name on the command line of images without
/// bootconfig (API 30 and older).
pub const CHECK_JNI: &str = "androidboot.dalvik.vm.checkjni";
pub const CHECK_JNI_LEGACY: &str = "android.checkjni";

/// Stock's notice for `-selinux disabled`.
pub const SELINUX_DISABLED: &str = "SELinux 'disabled' is no longer supported starting with API level 23, switching to 'permissive'";

impl GuestFlags {
    /// The `androidboot.*` entries the flags add, under their bootconfig names and before
    /// `-append-userspace-opt`'s own, which replace an entry of the same name.
    pub fn bootconfig(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if self.check_jni {
            out.push((CHECK_JNI, "1".to_owned()));
        }
        if let Some(seconds) = self.bootchart {
            out.push(("androidboot.bootchart", seconds.to_string()));
        }
        if self.selinux_permissive {
            out.push(("androidboot.selinux", "permissive".to_owned()));
        }
        out
    }
}

/// `-timezone`: a zoneinfo name. Stock takes anything with a `/` in it, and for a name without one
/// prints this error text and boots on the host's zone, so the caller warns and goes on.
pub fn parse_timezone(v: &str) -> Result<String, String> {
    if v.contains('/') && !v.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(v.to_owned())
    } else {
        Err(format!("it seems the timezone '{v}' is not in zoneinfo format, using the host's"))
    }
}

/// `-selinux`: whether the value is stock's `disabled` (which it boots as permissive, with
/// [`SELINUX_DISABLED`]) rather than `permissive`.
pub fn parse_selinux(v: &str) -> Result<bool, String> {
    match v {
        "permissive" => Ok(false),
        "disabled" => Ok(true),
        _ => Err("-selinux must be \"disabled\" or \"permissive\"".to_owned()),
    }
}

/// `-bootchart`: whole seconds up to 900. 0 asks for none, as in stock.
pub fn parse_bootchart(v: &str) -> Result<Option<u16>, String> {
    match v.parse::<u16>() {
        Ok(0) => Ok(None),
        Ok(s) if s <= 900 => Ok(Some(s)),
        _ => Err("timeout specified for -bootchart option is invalid.\nplease use integers between 1 and 900".to_owned()),
    }
}

/// `-append-userspace-opt KEY=VALUE`, split at the first `=`; without one the value is empty, as in
/// stock. A key the kernel's bootconfig parser can't read would cost the guest every other
/// property, so it is refused.
pub fn parse_userspace_opt(v: &str) -> Result<(String, String), String> {
    let (key, value) = v.split_once('=').unwrap_or((v, ""));
    let word = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if !key.split('.').all(word) {
        return Err(format!("-append-userspace-opt takes KEY=VALUE, the key words of letters, digits, '_' and '-' joined by '.': {v:?}"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("-append-userspace-opt's value can't hold control characters: {v:?}"));
    }
    Ok((key.to_owned(), value.to_owned()))
}

/// The longest number stock takes (E.164's 15 digits).
const PHONE_NUMBER_MAX: usize = 15;

/// `-phone-number`: digits, with the dashes of a written number dropped as stock drops them.
pub fn parse_phone_number(v: &str) -> Result<String, String> {
    let digits: String = v.chars().filter(|c| *c != '-').collect();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("Phone number should be all decimal digits: {v:?}"));
    }
    if digits.len() > PHONE_NUMBER_MAX {
        return Err(format!("length of phone_number should be at most {PHONE_NUMBER_MAX}: {v:?}"));
    }
    Ok(digits)
}

/// The heap limit stock gives an app process (`dalvik.vm.heapsize`) on a guest with `ram_mb` of
/// memory: a quarter of it, 576 MB at most.
pub fn heap_mb(ram_mb: u64) -> u64 {
    (ram_mb / 4).min(576)
}

/// The most memory a guest has for stock to tell it that it is a low-memory device
/// (`ro.config.low_ram=true` among the boot properties).
pub const LOW_RAM_MAX_MB: u64 = 512;

// ---- locale ---------------------------------------------------------------------------------

/// `-change-language`, `-change-country` and `-change-locale`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocaleChange {
    pub language: Option<String>,
    pub country: Option<String>,
    pub locale: Option<String>,
}

/// A value of the three `-change-*` flags. It goes to the guest's shell, so it is held to what a
/// language tag is made of; whether the guest knows the language is the guest's to say.
pub fn parse_locale_part(flag: &str, v: &str) -> Result<String, String> {
    if v.is_empty() || v.len() > 64 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err(format!("-{flag} takes a code of letters, digits, '-' and '_': {v:?}"));
    }
    Ok(v.to_owned())
}

impl LocaleChange {
    pub fn is_empty(&self) -> bool {
        self.language.is_none() && self.country.is_none() && self.locale.is_none()
    }

    /// The properties stock sets in the booted guest, in its order. A language also sets the locale
    /// it makes, with the country when there is one: the framework reads `persist.sys.locale`
    /// before the older pair, so the pair alone changes nothing on a guest that has a locale. A
    /// country alone is only its own property, in stock too.
    pub fn properties(&self) -> Vec<(&'static str, String)> {
        [
            ("persist.sys.language", self.language.clone()),
            ("persist.sys.country", self.country.clone()),
            ("persist.sys.locale", self.result()),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
    }

    /// The `persist.sys.locale` the flags ask for; None for a country alone.
    fn result(&self) -> Option<String> {
        match (&self.locale, &self.language, &self.country) {
            (Some(locale), ..) => Some(locale.clone()),
            (None, Some(language), Some(country)) => Some(format!("{language}-{country}")),
            (None, Some(language), None) => Some(language.clone()),
            (None, None, _) => None,
        }
    }

    /// What the guest's shell runs once it has booted: stock's `setprop`s, then the framework's
    /// restart, which is what reads them. A guest already in that locale is left running: the
    /// property persists, so only the first of an AVD's boots with the flag pays for the restart.
    /// Exits non-zero, with nothing restarted, when a property can't be set.
    pub fn shell_script(&self) -> String {
        let mut steps: Vec<String> = self.properties().iter().map(|(k, v)| format!("setprop {k} {v}")).collect();
        steps.push("setprop ctl.restart zygote".to_owned());
        let change = steps.join(" && ");
        match self.result() {
            Some(want) => format!("[ \"$(getprop persist.sys.locale)\" = {want} ] || {{ {change}; }}"),
            None => change,
        }
    }
}

// ---- features -------------------------------------------------------------------------------

/// The feature flags of `-feature` whose effect on the guest emu has, each read where the image's
/// own `advancedFeatures.ini` is. Every other name is reported as not implemented; docs/android.md
/// says why, by group.
pub const FEATURES: [&str; 9] = [
    "DeviceSkinOverlay",
    "DeviceStateOnBoot",
    "GuestAngle",
    "VirtioDualModeMouse",
    "VirtioSndCard",
    "VirtioWifi",
    "VulkanVirtualQueue",
    "YUV420888toNV21",
    "YUVCache",
];

/// A feature's name, and whether it is asked on or off.
pub type Feature = (String, bool);

/// One `-feature` (or `ANDROID_EMULATOR_FEATURES`) value: `Name` turns a feature on, `-Name` off,
/// several joined by commas.
pub fn parse_features(v: &str) -> Vec<Feature> {
    v.split(',')
        .map(str::trim)
        .filter_map(|word| {
            let (name, on) = word.strip_prefix('-').map_or((word, true), |name| (name, false));
            (!name.is_empty()).then(|| (name.to_owned(), on))
        })
        .collect()
}

/// A feature as `-feature` writes it: `Name` or `-Name`.
pub fn feature_word((name, on): &Feature) -> String {
    format!("{}{name}", if *on { "" } else { "-" })
}

/// `asked` split into the features emu acts on and the others.
pub fn split_features(asked: Vec<Feature>) -> (Vec<Feature>, Vec<Feature>) {
    asked.into_iter().partition(|(name, _)| FEATURES.contains(&name.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_flag_adds_its_own_bootconfig_entry() {
        let of = |f: GuestFlags| f.bootconfig().into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
        assert!(of(GuestFlags::default()).is_empty());
        assert_eq!(of(GuestFlags { check_jni: true, ..Default::default() }), ["androidboot.dalvik.vm.checkjni=1"]);
        assert_eq!(of(GuestFlags { bootchart: Some(10), ..Default::default() }), ["androidboot.bootchart=10"]);
        assert_eq!(of(GuestFlags { selinux_permissive: true, ..Default::default() }), ["androidboot.selinux=permissive"]);
        // These reach the guest another way: a boot property, memory, the modem or its shell.
        let others = GuestFlags {
            timezone: Some("Europe/Paris".into()),
            low_ram: true,
            phone_number: Some("5551234567".into()),
            no_sim: true,
            ..Default::default()
        };
        assert!(of(others).is_empty());
    }

    #[test]
    fn a_time_zone_has_a_slash_as_stock_checks() {
        for ok in ["Europe/Paris", "America/Argentina/Ushuaia", "Etc/UTC", "Foo/Bar"] {
            assert_eq!(parse_timezone(ok).as_deref(), Ok(ok));
        }
        for bad in ["Bogus", "CET", "UTC", "", "Europe/Paris x", "a/b\nqemu.x=1"] {
            assert!(parse_timezone(bad).is_err_and(|e| e.contains("not in zoneinfo format")), "{bad:?}");
        }
    }

    #[test]
    fn selinux_takes_stocks_two_modes() {
        assert_eq!((parse_selinux("permissive"), parse_selinux("disabled")), (Ok(false), Ok(true)));
        for bad in ["enforcing", "bogus", ""] {
            assert_eq!(parse_selinux(bad), Err("-selinux must be \"disabled\" or \"permissive\"".into()), "{bad}");
        }
    }

    #[test]
    fn bootchart_takes_up_to_900_seconds() {
        assert_eq!((parse_bootchart("1"), parse_bootchart("900")), (Ok(Some(1)), Ok(Some(900))));
        assert_eq!(parse_bootchart("0"), Ok(None));
        for bad in ["901", "abc", "-1", "", "70000"] {
            assert!(parse_bootchart(bad).is_err_and(|e| e.starts_with("timeout specified for -bootchart option is invalid.")), "{bad}");
        }
    }

    #[test]
    fn userspace_opts_split_at_the_first_equals_sign() {
        let ok = |v: &str| parse_userspace_opt(v).map(|(k, v)| (k.clone(), v.clone())).expect(v);
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(ok("androidboot.foo=bar"), pair("androidboot.foo", "bar"));
        assert_eq!(ok("a=b=c"), pair("a", "b=c"));
        assert_eq!(ok("noequals"), pair("noequals", ""));
        assert_eq!(ok("a.b=x y"), pair("a.b", "x y"));
        for bad in ["", "=x", "a b=1", "a..b=1", ".a=1", "a\"=1", "a{=1", "a=1\nb=2"] {
            assert!(parse_userspace_opt(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_phone_number_is_up_to_15_digits() {
        assert_eq!(parse_phone_number("5551234567").as_deref(), Ok("5551234567"));
        assert_eq!(parse_phone_number("555-123").as_deref(), Ok("555123"));
        assert_eq!(parse_phone_number("123456789012345").as_deref(), Ok("123456789012345"));
        assert!(parse_phone_number("1234567890123456").is_err_and(|e| e.contains("at most 15")));
        for bad in ["abc", "+15551234567", "", "-", "555 123"] {
            assert!(parse_phone_number(bad).is_err_and(|e| e.contains("all decimal digits")), "{bad:?}");
        }
    }

    #[test]
    fn the_heap_is_a_quarter_of_memory_up_to_576_mb() {
        // Stock's dalvik.vm.heapsize beside its -m, API 36.
        for (ram, heap) in [(512, 128), (1024, 256), (2048, 512), (2560, 576), (8192, 576)] {
            assert_eq!(heap_mb(ram), heap, "{ram}");
        }
    }

    #[test]
    fn a_locale_change_sets_stocks_properties_in_its_order() {
        let some = |s: &str| Some(s.to_owned());
        let c = LocaleChange { locale: some("fr-FR"), ..Default::default() };
        assert_eq!(c.properties(), [("persist.sys.locale", "fr-FR".to_owned())]);
        assert_eq!(
            c.shell_script(),
            "[ \"$(getprop persist.sys.locale)\" = fr-FR ] || { setprop persist.sys.locale fr-FR && setprop ctl.restart zygote; }"
        );
        let c = LocaleChange { language: some("fr"), country: some("CA"), locale: None };
        assert_eq!(
            c.shell_script(),
            "[ \"$(getprop persist.sys.locale)\" = fr-CA ] || { setprop persist.sys.language fr && setprop persist.sys.country CA && \
             setprop persist.sys.locale fr-CA && setprop ctl.restart zygote; }"
        );
        let c = LocaleChange { language: some("fr"), ..Default::default() };
        assert_eq!(c.properties(), [("persist.sys.language", "fr".to_owned()), ("persist.sys.locale", "fr".to_owned())]);
        // A country alone names no locale to compare with: always set.
        let c = LocaleChange { country: some("CA"), ..Default::default() };
        assert_eq!(c.shell_script(), "setprop persist.sys.country CA && setprop ctl.restart zygote");
        assert!(LocaleChange::default().is_empty() && !c.is_empty());
    }

    #[test]
    fn a_locale_value_cannot_reach_the_shell_as_anything_else() {
        for ok in ["fr", "fr-FR", "zh-Hant-TW", "en_US", "419"] {
            assert_eq!(parse_locale_part("change-locale", ok).as_deref(), Ok(ok));
        }
        for bad in ["", "fr;reboot", "$(id)", "fr FR", "fr\nx", "\"", "é"] {
            assert!(parse_locale_part("change-locale", bad).is_err_and(|e| e.starts_with("-change-locale takes")), "{bad:?}");
        }
    }

    #[test]
    fn features_are_names_with_a_dash_for_off() {
        let on = |s: &str| (s.to_owned(), true);
        let off = |s: &str| (s.to_owned(), false);
        assert_eq!(parse_features("-HVF"), [off("HVF")]);
        assert_eq!(parse_features("Wifi, -GuestAngle,,-"), [on("Wifi"), off("GuestAngle")]);
        assert_eq!([on("A"), off("B")].iter().map(feature_word).collect::<Vec<_>>(), ["A", "-B"]);
        let (ours, others) = split_features(parse_features("VirtioSndCard,-Vulkan,-GuestAngle,Bogus"));
        assert_eq!(ours, [on("VirtioSndCard"), off("GuestAngle")]);
        assert_eq!(others, [off("Vulkan"), on("Bogus")]);
        assert!(FEATURES.is_sorted());
    }
}
