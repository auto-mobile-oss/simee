//! RDRAND and RDSEED (SDM volume 2B), with the numbers of the test.

use super::system::*;
use super::*;
use rflags::{ARITHMETIC, CF};

const NUMBER: u64 = 0xfedc_ba98_7654_3210;

/// Both instructions: the last byte with register 0, and where the number is asked for.
const BOTH: [(u8, Random); 2] = [(0xf0, Random::Rdrand), (0xf8, Random::Rdseed)];

fn has(from: Random, number: Option<u64>) -> Ram {
    Ram { random: [(from, number)].into(), ..Ram::default() }
}

#[test]
fn a_number_fills_the_register_and_nothing_more() {
    const OLD: u64 = 0x1111_2222_3333_4444;
    for (last, from) in BOTH {
        for (number, cf) in [(Some(NUMBER), CF), (Some(0), CF), (None, 0)] {
            let value = number.unwrap_or(0);
            for (prefix, want) in [
                (&[][..], value & 0xffff_ffff),
                (&[0x48], value),
                (&[0x66], OLD & !0xffff | value & 0xffff),
                // REX.W counts and 66 doesn't (SDM 2A 2.2.1.2).
                (&[0x66, 0x48], value),
            ] {
                for register in 0..16u8 {
                    // REX.B goes into the REX prefix that is there, or one of its own.
                    let mut bytes = prefix.to_vec();
                    if register >= 8 {
                        match bytes.last_mut() {
                            Some(rex) if *rex == 0x48 => *rex = 0x49,
                            _ => bytes.push(0x41),
                        }
                    }
                    bytes.extend([0x0f, 0xc7, last | register & 7]);
                    // Every other flag is 0 afterwards, whatever it was.
                    for before in [0, ARITHMETIC, ARITHMETIC & !CF] {
                        let (mut s, mut ram) = (user(long()), has(from, number));
                        s.gpr = [OLD; 16];
                        s.rflags = rflags::ONE | rflags::DF | rflags::IF | before;
                        let mut expect = s.clone();
                        expect.gpr[usize::from(register)] = want;
                        expect.rflags = rflags::ONE | rflags::DF | rflags::IF | cf;
                        expect.rip += bytes.len() as u64;
                        ok(&mut s, &mut ram, &bytes);
                        assert_eq!(s, expect, "{bytes:02x?} of {number:x?}");
                        assert!(ram.touched.is_empty() && ram.accesses.is_empty() && ram.random.is_empty(), "{bytes:02x?}");
                    }
                }
            }
        }
    }
}

#[test]
fn each_mode_has_its_own_size() {
    for (last, from) in BOTH {
        for (mode, prefix, want) in [
            (Mode::Bits16, &[][..], 0xffff_3210),
            (Mode::Bits16, &[0x66], NUMBER & 0xffff_ffff),
            (Mode::Bits32, &[], NUMBER & 0xffff_ffff),
            (Mode::Bits32, &[0x66], 0xffff_3210),
        ] {
            let (mut s, mut ram) = (state(mode), has(from, Some(NUMBER)));
            s.gpr[3] = 0xffff_ffff;
            ok(&mut s, &mut ram, &[prefix, &[0x0f, 0xc7, last | 3]].concat());
            assert_eq!((s.gpr[3], s.rflags & ARITHMETIC), (want, CF), "{mode:?} {prefix:02x?}");
        }
    }
}

/// Without the feature it is #UD, and no number is asked for: `Ram` has none here. So it is with LOCK, which no model changes.
#[test]
fn a_cpu_without_it_raises_ud() {
    for (last, from) in BOTH {
        let feature = if from == Random::Rdrand { emu_x86dec::Feature::RDRAND } else { emu_x86dec::Feature::RDSEED };
        let other = if from == Random::Rdrand { emu_x86dec::Feature::RDSEED } else { emu_x86dec::Feature::RDRAND };
        let plain = Model::ANDROID_SHA_AES;
        for (model, prefix, runs) in [
            (plain, &[][..], false),
            (plain.with(&[other]), &[], false),
            (plain.with(&[feature]), &[], true),
            (Model::ANDROID_ALL, &[0xf0], false),
            (Model::ANDROID_ALL, &[0xf2], false),
            (Model::ANDROID_ALL, &[0xf3], false),
        ] {
            let (mut s, mut ram) = user_mode();
            if runs {
                ram.random.push_back((from, Some(NUMBER)));
            }
            let bytes = [prefix, &[0x0f, 0xc7, last]].concat();
            ram.poke(s.rip, &bytes);
            let (at, before) = (s.rip, s.gpr[0]);
            crate::turn(&mut s, &mut ram, &model).expect("a good table");
            let went = if runs { at + bytes.len() as u64 } else { HANDLERS + 16 * u64::from(vector::UD) };
            assert_eq!((s.rip, s.gpr[0]), (went, if runs { NUMBER & 0xffff_ffff } else { before }), "{bytes:02x?}");
        }
    }
}
