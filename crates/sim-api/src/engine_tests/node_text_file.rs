//! `simee-api-engine`'s `node_text_tests.rs`: what calls through the table (#2633).

/// `act`'s help states the bound `node_text` keeps.
#[test]
fn acts_help_states_the_worst_case_wait() {
    // `act`'s help states the bound to a tenth of a second, which is exact (10200 ms).
    let help = crate::methods::METHODS.iter().find(|m| m.0 == "act").expect("act").2;
    let ms = sim_api_engine::node_text::MAX_WAIT.as_millis();
    assert_eq!(ms % 100, 0, "the bound has to be a whole number of tenths");
    let said = format!("at most {}.{} s in all", ms / 1000, ms % 1000 / 100);
    assert!(help.contains(&said), "act's help should say `{said}`");
}
