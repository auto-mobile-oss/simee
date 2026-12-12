//! The time deadlines are measured on. Production reads the host's monotonic clock; a test can
//! make it jump past a deadline the moment something it watches has happened (a fake adb has
//! written its pid, a state has been reported), so "the deadline passes after X" is a fact of
//! the test and not a guess at how long a loaded host takes to reach X.
use std::time::Instant;

/// Which deadlines a test's jump reaches: the limit on one process (`Call`), or a loop waiting
/// for something to show up (`Wait`). A test that jumps a wait doesn't expire the calls the wait
/// makes meanwhile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Scope {
    Call,
    Wait,
}

/// The current time for a deadline of `scope`.
#[cfg(not(any(test, feature = "testing")))]
pub(crate) fn now(_: Scope) -> Instant {
    Instant::now()
}

#[cfg(any(test, feature = "testing"))]
pub(crate) fn now(scope: Scope) -> Instant {
    let jumped = HOOK.with(|h| h.borrow().as_ref().is_some_and(|(s, trigger)| *s == scope && trigger()));
    Instant::now() + if jumped { JUMP } else { std::time::Duration::ZERO }
}

/// A deadline has passed: the jump has done its work, and later deadlines on this thread (the
/// call that stops what timed out, say) run on the plain clock again.
#[cfg(not(any(test, feature = "testing")))]
pub(crate) fn expired() {}

#[cfg(any(test, feature = "testing"))]
pub(crate) fn expired() {
    HOOK.with(|h| *h.borrow_mut() = None);
}

/// How far the clock jumps once a trigger holds: past any limit a test gives ([`LIMIT`]).
#[cfg(any(test, feature = "testing"))]
const JUMP: std::time::Duration = std::time::Duration::from_secs(10 * 3600);

/// The limit a test gives a call or a wait it will expire by [`jump_when`]: it never passes
/// before the trigger, and always has once the trigger holds.
#[cfg(all(test, unix))]
pub(crate) const LIMIT: std::time::Duration = std::time::Duration::from_secs(3600);

#[cfg(any(test, feature = "testing"))]
type Hook = (Scope, Box<dyn Fn() -> bool>);

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

/// Until the guard drops, this thread's deadlines of `scope` see the clock jump once `trigger` holds.
#[cfg(all(unix, any(test, feature = "testing")))]
pub(crate) fn jump_when(scope: Scope, trigger: impl Fn() -> bool + 'static) -> Jump {
    HOOK.with(|h| *h.borrow_mut() = Some((scope, Box::new(trigger))));
    Jump
}

#[cfg(all(unix, any(test, feature = "testing")))]
pub(crate) struct Jump;

#[cfg(all(unix, any(test, feature = "testing")))]
impl Drop for Jump {
    fn drop(&mut self) {
        HOOK.with(|h| *h.borrow_mut() = None);
    }
}
