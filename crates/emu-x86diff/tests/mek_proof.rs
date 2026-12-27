//! Throwaway: fails only where a test can use KVM, so only on ci.yml's `linux-host`.
#[test]
fn only_a_host_with_kvm_sees_this_fail() {
    assert!(!std::path::Path::new("/dev/kvm").exists(), "a deliberate failure for linux-host");
}
