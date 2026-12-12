use super::*;

// AutoMobile's captures (testdata/simctl-failure/): verbatim stderr from macOS 26.6.2, Xcode 26.6.
const BOOT_ON_BOOTED: &str = include_str!("../../testdata/simctl-failure/boot-already-booted-405.stderr.txt");
const SHUTDOWN_ON_SHUTDOWN: &str = include_str!("../../testdata/simctl-failure/shutdown-already-shutdown-405.stderr.txt");
const ERASE_ON_BOOTED: &str = include_str!("../../testdata/simctl-failure/erase-booted-405.stderr.txt");
const INVALID_DEVICE: &str = include_str!("../../testdata/simctl-failure/boot-invalid-device.stderr.txt");
const DATA_MISSING: &str = include_str!("../../testdata/simctl-failure/boot-data-missing-on-disk.stderr.txt");

// Not captured on a host: inducing these is host-wide or impossible. The first is the text cited
// from Apple Developer Forums thread 675824; the second carries the stable phrase.
const RESOURCE_EXHAUSTION: &str = "The current system settings are not sufficient to allow booting additional simulators: maxFiles";
const LAUNCHD_SIM_BIND: &str = "launchd_sim could not bind to session";

const UDID: &str = "11111111-2222-3333-4444-555555555555";

fn already(verb: Verb, state: &str) -> Failure {
    Failure::AlreadyInTargetState { verb, state: state.into() }
}

fn conflict(verb: Verb, state: &str) -> Failure {
    Failure::StateConflict { verb, state: state.into() }
}

#[test]
fn boot_on_booted_is_already_in_the_target_state() {
    assert_eq!(classify(Verb::Boot, BOOT_ON_BOOTED), already(Verb::Boot, "Booted"));
}

#[test]
fn shutdown_on_shutdown_is_already_in_the_target_state() {
    assert_eq!(classify(Verb::Shutdown, SHUTDOWN_ON_SHUTDOWN), already(Verb::Shutdown, "Shutdown"));
}

#[test]
fn erase_on_booted_is_a_conflict_not_success() {
    assert_eq!(classify(Verb::Erase, ERASE_ON_BOOTED), conflict(Verb::Erase, "Booted"));
}

#[test]
fn the_same_405_text_under_another_verb_is_a_conflict() {
    assert_eq!(classify(Verb::Shutdown, BOOT_ON_BOOTED), conflict(Verb::Shutdown, "Booted"));
}

#[test]
fn missing_data_is_classified_by_text_not_code() {
    assert_eq!(classify(Verb::Boot, DATA_MISSING), Failure::DeviceDataMissing);
}

#[test]
fn an_unknown_device_is_not_a_state_conflict() {
    assert_eq!(classify(Verb::Boot, INVALID_DEVICE), Failure::UnknownDevice);
}

#[test]
fn host_resource_exhaustion_and_launchd_bind_are_found_by_text() {
    assert_eq!(classify(Verb::Boot, RESOURCE_EXHAUSTION), Failure::ResourceExhaustion);
    assert_eq!(classify(Verb::Boot, &format!("Failed to boot: {LAUNCHD_SIM_BIND}")), Failure::LaunchdSimBindFailure);
}

#[test]
fn other_text_is_unclassified() {
    assert_eq!(classify(Verb::Boot, "Command failed"), Failure::Unclassified);
    assert_eq!(classify(Verb::Boot, ""), Failure::Unclassified);
}

#[test]
fn the_code_does_not_matter() {
    // The state error has carried 405, 163 and 165.
    for code in ["163", "165"] {
        let text = BOOT_ON_BOOTED.replace("code=405", &format!("code={code}"));
        assert!(text.contains(&format!("code={code}")));
        assert_eq!(classify(Verb::Boot, &text), already(Verb::Boot, "Booted"));
    }
}

#[test]
fn a_two_word_state_is_captured_whole() {
    let text = BOOT_ON_BOOTED.replace("state: Booted", "state: Shutting Down");
    assert_eq!(classify(Verb::Boot, &text), conflict(Verb::Boot, "Shutting Down"));
}

#[test]
fn a_domain_clause_after_the_state_is_not_part_of_it() {
    let text = "Unable to boot device in current state: Booted \
                (domain=com.apple.CoreSimulator.SimError, code=405)";
    assert_eq!(classify(Verb::Boot, text), already(Verb::Boot, "Booted"));
}

#[test]
fn a_wrapped_cause_chain_is_classified_from_every_text() {
    let chain = ["Simulator with UDID x not found", "boot failed", INVALID_DEVICE, "exit 148"];
    assert_eq!(classify_chain(Verb::Boot, chain), Failure::UnknownDevice);
    assert_eq!(classify_chain(Verb::Boot, ["boot failed"]), Failure::Unclassified);
}

#[test]
fn recovery_treats_an_already_reached_state_as_success_either_way() {
    let failure = classify(Verb::Boot, BOOT_ON_BOOTED);
    let want = Plan::TreatAsSuccess { state: "Booted".into() };
    assert_eq!(recovery(&failure, false), want);
    assert_eq!(recovery(&failure, true), want);
}

#[test]
fn recovery_erases_only_with_the_destructive_opt_in() {
    let failure = classify(Verb::Boot, DATA_MISSING);
    assert_eq!(recovery(&failure, true), Plan::EraseAndRetry);
    match recovery(&failure, false) {
        Plan::Fail { reason } => assert!(reason.contains("destructive recovery was not enabled")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_conflict_unknown_device_or_host_failure_never_recovers() {
    for failure in [
        classify(Verb::Erase, ERASE_ON_BOOTED),
        classify(Verb::Boot, INVALID_DEVICE),
        classify(Verb::Boot, RESOURCE_EXHAUSTION),
        classify(Verb::Boot, LAUNCHD_SIM_BIND),
        Failure::Unclassified,
    ] {
        assert!(matches!(recovery(&failure, true), Plan::Fail { .. }), "{failure:?}");
    }
    match recovery(&classify(Verb::Boot, RESOURCE_EXHAUSTION), true) {
        Plan::Fail { reason } => assert!(reason.contains("never done automatically")),
        other => panic!("{other:?}"),
    }
    match recovery(&classify(Verb::Boot, INVALID_DEVICE), true) {
        Plan::Fail { reason } => assert!(reason.contains("does not know this simulator")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn boot_guidance_names_the_erase_for_missing_data() {
    let text = boot_guidance(&classify(Verb::Boot, DATA_MISSING), UDID).expect("guidance");
    assert!(text.contains(&format!("xcrun simctl erase {UDID}")));
    assert!(text.contains("data is missing on disk"));
}

#[test]
fn boot_guidance_names_the_host_wide_relaunch_for_exhaustion_without_erase() {
    let text = boot_guidance(&classify(Verb::Boot, RESOURCE_EXHAUSTION), UDID).expect("guidance");
    assert!(text.contains("launchctl limit maxfiles"));
    assert!(text.contains("killall -9 com.apple.CoreSimulator.CoreSimulatorService"));
    assert!(text.contains("every simulator on the host"));
    assert!(!text.contains("simctl erase"));
}

#[test]
fn boot_guidance_reports_a_bind_failure_as_a_timeout_without_erase() {
    let text = boot_guidance(&classify(Verb::Boot, LAUNCHD_SIM_BIND), UDID).expect("guidance");
    assert!(text.contains("launchd_sim could not bind to its session"));
    assert!(text.contains(&format!("xcrun simctl shutdown {UDID}")));
    assert!(!text.contains("simctl erase"));
}

#[test]
fn boot_guidance_leaves_every_other_failure_to_the_caller() {
    for text in [BOOT_ON_BOOTED, INVALID_DEVICE, "something else"] {
        assert_eq!(boot_guidance(&classify(Verb::Boot, text), UDID), None);
    }
}

#[test]
fn erase_conflict_guidance_says_to_shut_down_first() {
    let text = erase_conflict_guidance(&classify(Verb::Erase, ERASE_ON_BOOTED), UDID).expect("guidance");
    assert!(text.contains("cannot be erased while it is Booted"));
    assert!(text.contains(&format!("xcrun simctl shutdown {UDID}")));
    // Another verb's conflict, or another failure, has none.
    assert_eq!(erase_conflict_guidance(&conflict(Verb::Boot, "Shutting Down"), UDID), None);
    assert_eq!(erase_conflict_guidance(&classify(Verb::Erase, "x"), UDID), None);
}

#[test]
fn the_envelope_is_read_from_a_capture() {
    let e = Envelope::parse(BOOT_ON_BOOTED).expect("envelope");
    assert_eq!(e.domain, "com.apple.CoreSimulator.SimError");
    assert_eq!(e.code, 405);
    assert_eq!(e.message, "Unable to boot device in current state: Booted");
    assert!(e.underlying.is_empty());

    let e = Envelope::parse(DATA_MISSING).expect("envelope");
    assert_eq!((e.domain.as_str(), e.code), ("NSPOSIXErrorDomain", 2));
    assert_eq!(e.message.lines().count(), 3);
    assert!(e.message.starts_with("Unable to boot device because it cannot be located on disk."));
}

#[test]
fn text_with_no_header_has_no_envelope() {
    assert_eq!(Envelope::parse(INVALID_DEVICE), None);
    assert_eq!(Envelope::parse(""), None);
}

#[test]
fn underlying_errors_nest_by_indent() {
    let text = "An error was encountered processing the command (domain=A, code=1):\n\
                Outer message\n\
                Underlying error (domain=B, code=-2):\n\
                \tMiddle message\n\
                \t\tUnderlying error (domain=C, code=3):\n\
                \t\t\tInner message\n\
                Underlying error (domain=D, code=4):\n\
                \tSecond message\n";
    let e = Envelope::parse(text).expect("envelope");
    assert_eq!((e.domain.as_str(), e.code, e.message.as_str()), ("A", 1, "Outer message"));
    assert_eq!(e.underlying.len(), 2);
    let b = &e.underlying[0];
    assert_eq!((b.domain.as_str(), b.code, b.message.as_str()), ("B", -2, "Middle message"));
    assert_eq!(b.underlying.len(), 1);
    assert_eq!(b.underlying[0].domain, "C");
    assert_eq!(b.underlying[0].message, "Inner message");
    assert_eq!(e.underlying[1].domain, "D");
    // The nested text still classifies the whole failure.
    assert_eq!(classify(Verb::Boot, text), Failure::Unclassified);
}
