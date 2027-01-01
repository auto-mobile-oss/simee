//! The way into translated code and the way out, at the start of the code cache.
//!
//! The way in is an `extern "C" fn(area, code)` in AAPCS64. It keeps what that wants kept (X19 to
//! X30 and SP), puts the guest's general registers in their homes and jumps to `code`. The way out
//! stores them and returns from that call.
//!
//! V0 to V31 are not loaded on the way in: the first instruction of a block that uses them goes to
//! [`Gate::load`], which keeps what AAPCS64 wants of the host's (`d8` to `d15` and `FPCR`) and
//! loads the guest's. The way out stores them when they were loaded.

use alloc::vec::Vec;

use crate::map::{self, HOMES, T0};
use crate::{area, asm};

/// The words of both, and where in them the way out begins.
#[derive(Debug)]
pub struct Gate {
    pub code: Vec<u32>,
    pub exit: u32,
    /// Where in them V0 to V31, `FPCR` and `FPSR` are loaded. It is branched to with the address to
    /// go on at in `x17`, and uses `x15`.
    pub load: u32,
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
    // Nothing of the guest's floating point is in the host's unless a block loaded it.
    let vectors = (0..32).step_by(2);
    let kept = [8u32, 10, 12, 14];
    code.push(asm::ldr(T0, map::SP, area::FP));
    let skip = code.len();
    code.push(0);
    code.push(asm::ldr(T0, map::SP, area::V));
    for v in vectors.clone() {
        code.push(asm::stp_q(v, v + 1, T0, 16 * v as i32));
    }
    code.push(asm::mrs_fpsr(T0));
    code.push(asm::str(T0, map::SP, area::FPSR));
    for (i, d) in kept.into_iter().enumerate() {
        code.push(asm::ldp_d(d, d + 1, map::SP, (area::HOST_D + 16 * i as u32) as i32));
    }
    code.push(asm::ldr(T0, map::SP, area::HOST_FPCR));
    code.push(asm::msr_fpcr(T0));
    code.push(asm::movz(T0, area::FP_ALLOWED as u16, 0));
    code.push(asm::str(T0, map::SP, area::FP));
    // `tbz x15, #1`: not loaded.
    code[skip] = asm::test_branch(false, T0, 1, (code.len() - skip) as i32);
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

    let load = code.len() as u32;
    code.push(asm::mrs_fpcr(T0));
    code.push(asm::str(T0, map::SP, area::HOST_FPCR));
    for (i, d) in kept.into_iter().enumerate() {
        code.push(asm::stp_d(d, d + 1, map::SP, (area::HOST_D + 16 * i as u32) as i32));
    }
    code.push(asm::ldr(T0, map::SP, area::FPCR));
    code.push(asm::msr_fpcr(T0));
    code.push(asm::ldr(T0, map::SP, area::FPSR));
    code.push(asm::msr_fpsr(T0));
    code.push(asm::ldr(T0, map::SP, area::V));
    for v in vectors {
        code.push(asm::ldp_q(v, v + 1, T0, 16 * v as i32));
    }
    code.push(asm::movz(T0, area::FP_LOADED as u16, 0));
    code.push(asm::str(T0, map::SP, area::FP));
    code.push(asm::br(map::T2));
    Gate { code, exit, load }
}
