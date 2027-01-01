//! A golden's client that goes while it settles, served as the API serves its connections.

use sim_api_engine::ios::golden::ensure_in;
use sim_api_engine::ios::golden::testing::*;
use std::sync::Mutex;
use std::time::Instant;

#[cfg(unix)]
#[test]
fn a_golden_whose_client_goes_while_it_settles_is_canceled_too() {
    use std::io::Write as _;
    let (state, fake) = (state_dir("dropped"), Fake::default());
    let (mut client, server) = std::os::unix::net::UnixStream::pair().expect("a pair");
    let answer = Mutex::new(None);
    std::thread::scope(|scope| {
        let served = scope.spawn(|| {
            crate::serve_waiting(server, |method, p| {
                assert_eq!(method, "golden_ensure");
                let r = ensure_in(&fake, &state, &want(false), p);
                *answer.lock().expect("answer") = Some(r.clone());
                r
            });
        });
        client.write_all(b"{\"id\": 1, \"method\": \"golden_ensure\", \"params\": {}}\n").expect("sends");
        settling(&fake);
        // Done sending is not gone.
        client.shutdown(std::net::Shutdown::Write).expect("half-closes");
        std::thread::sleep(Fake::EVERY * 2);
        assert!(answer.lock().expect("answer").is_none(), "its client still waits");
        let gone = Instant::now();
        drop(client);
        served.join().expect("no panic");
        within_a_sample(gone);
    });
    let e = answer.lock().expect("answer").take().expect("answered").expect_err("canceled");
    assert!(e.starts_with("canceled while it settled (") && e.ends_with("the device was deleted"), "{e}");
    assert_eq!(fake.log(), ["create U-1", "boot U-1", "shutdown U-1", "delete U-1"]);
    assert_lock_free(&state);
}
