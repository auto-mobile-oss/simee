//! Sealing a finished recording's files off its caller's thread (#6298;
//! [`sim_recording::recording::files`]).

use sim_recording::recording::RecordingStore;

/// Seals what the recording `id` of `device` has left, on a thread of its own: the time grows with the
/// recording's length, and the answer to `record_stop` doesn't wait for it. A process that exits first
/// leaves it to the transcode worker or the first listing.
pub(super) fn settle_soon(store: &RecordingStore, device: &str, id: &str) {
    let (store, device, id) = (store.clone(), device.to_owned(), id.to_owned());
    let _ = std::thread::Builder::new().name("simee-record-seal".into()).spawn(move || {
        let _ = store.settle(&device, &id);
    });
}
