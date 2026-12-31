//! The way into translated code and the way out, at the start of the code cache.
//!
//! The way in is an `extern "C" fn(area, code)` in AAPCS64. It keeps what that wants kept (X19 to
//! X30 and SP; no code it runs touches a vector register), puts the guest's registers in their homes
//! and jumps to `code`. The way out stores them and returns from that call.

use alloc::vec::Vec;

use crate::map::{self, HOMES, T0};
use crate::{area, asm};

/// The words of both, and where in them the way out begins.
#[derive(Debug)]
pub struct Gate {
    pub code: Vec<u32>,
    pub exit: u32,
}

pub fn gate() -> Gate {
    let mut code = Vec::new();
    code.push(asm::push(29, 30, -96));
    for (i, pair) in [19, 21, 23, 25, 27].into_iter().enumerate() {
        code.push(asm::stp(pair, pair + 1, map::SP, 16 * (i as i32 + 1)));
    }
    // X0 is the area, X1 the code.
    code.push(asm::add_imm(T0, map::SP, 0, false));
    code.push(asm::str(T0, 0, area::HOST_SP));
    code.push(asm::add_imm(map::SP, 0, 0, false));
    code.push(asm::str(1, map::SP, area::CODE));
    code.push(asm::ldr(T0, map::SP, area::NZCV));
    code.push(asm::msr_nzcv(T0));
    for guest in 0..HOMES.len() {
        if let Some(host) = map::home(guest) {
            code.push(asm::ldr(host, map::SP, area::X + 8 * guest as u32));
        }
    }
    code.push(asm::ldr(T0, map::SP, area::CODE));
    code.push(asm::br(T0));

    let exit = code.len() as u32;
    for guest in 0..HOMES.len() {
        if let Some(host) = map::home(guest) {
            code.push(asm::str(host, map::SP, area::X + 8 * guest as u32));
        }
    }
    code.push(asm::mrs_nzcv(T0));
    code.push(asm::str(T0, map::SP, area::NZCV));
    code.push(asm::ldr(T0, map::SP, area::HOST_SP));
    code.push(asm::add_imm(map::SP, T0, 0, false));
    for (i, pair) in [19, 21, 23, 25, 27].into_iter().enumerate() {
        code.push(asm::ldp(pair, pair + 1, map::SP, 16 * (i as i32 + 1)));
    }
    code.push(asm::pop(29, 30, 96));
    code.push(asm::RET);
    Gate { code, exit }
}
