//! Throwaway: fails everywhere, so on mek's machine.
#[test]
fn mek_sees_this_fail() {
    assert_eq!(1 + 1, 3, "a deliberate failure for mek");
}
