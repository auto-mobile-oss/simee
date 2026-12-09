//! The farm profile (#2721) is process-wide, so it runs in this test binary of its own: the
//! unit tests in `host.rs` expect the classes unchanged.

use simee_emu_hvf::host::{self, Qos};

/// With the profile on, the frame path and vCPUs (`set_frame_thread`) run at UserInitiated, device
/// workers at Utility, and Utility stays Utility. Off macOS the calls are no-ops and read `None`.
#[test]
fn the_farm_profile_runs_each_thread_one_class_lower() {
    host::set_farm_profile();
    assert!(host::farm_profile());
    let read = |set: fn()| {
        std::thread::spawn(move || {
            set();
            host::qos()
        })
        .join()
        .expect("thread")
    };
    let mac = |q: Qos| cfg!(target_os = "macos").then_some(q);
    assert_eq!(read(host::set_frame_thread), mac(Qos::UserInitiated));
    assert_eq!(read(|| host::set_qos(Qos::UserInitiated)), mac(Qos::Utility));
    assert_eq!(read(|| host::set_qos(Qos::Utility)), mac(Qos::Utility));
    assert_eq!(
        read(|| {
            host::set_qos_once(Qos::UserInteractive);
        }),
        mac(Qos::UserInitiated)
    );
}
