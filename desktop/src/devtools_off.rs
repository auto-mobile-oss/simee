//! What a build without the `devtools` feature has in the place of the DevTools host
//! (`devtools.rs`, #3862): the same names, each doing nothing, so the window's code calls them
//! with no `cfg` of its own. `scripts/check-devtools-absent.sh` proves a release binary has none
//! of the host.

use rune::{El, KeyEvent, Tx, Waker};

use crate::State;

/// The host's state: none.
#[derive(Default)]
pub struct Host {
    _private: (),
}

/// Records nothing: [`dlog!`](crate::dlog) only prints.
#[inline]
pub fn record(_target: &str, _line: &str) {}

#[inline]
pub fn start(_waker: Waker) {}

#[inline]
pub fn poll(_s: &mut State, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub fn dock(root: El, _s: &State, _t: rune::tok::Theme) -> El {
    root
}

/// No scenes: nothing to show.
pub static SCENES: &[crate::Scene] = &[];
