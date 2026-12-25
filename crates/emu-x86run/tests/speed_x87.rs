//! Experiment.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::arch::asm;
use std::time::Instant;
mod rig;

#[repr(C, align(64))]
struct Area([u8; 4096]);

fn inuse() -> u32 {
    let a: u32;
    unsafe { asm!("xgetbv", in("ecx") 1, out("eax") a, out("edx") _) };
    a
}

fn t(what: &str, mut f: impl FnMut()) {
    let start = Instant::now();
    unsafe {
        asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b", inout("rcx") 100_000u64 => _, out("rax") _, in("rdx") 1u64)
    };
    let cycle = start.elapsed().as_nanos() as f64 / 1e7;
    let mut r: Vec<f64> = (0..15)
        .map(|_| {
            let s = Instant::now();
            for _ in 0..20_000 {
                f();
            }
            s.elapsed().as_nanos() as f64 / 20_000.0 / cycle
        })
        .collect();
    r.sort_by(f64::total_cmp);
    println!("{what}\t{:.1} cycles", r[7]);
}

#[test]
#[ignore = "x"]
fn speed_x87() {
    println!(
        "CPU\t{} xgetbv1 {} xsaveopt {}",
        rig::cpu_name(),
        std::arch::x86_64::__cpuid_count(13, 1).eax & 4 != 0,
        std::arch::x86_64::__cpuid_count(13, 1).eax & 1 != 0
    );
    let mut a = Box::new(Area([0; 4096]));
    let p = a.0.as_mut_ptr();
    let init = Box::new(Area([0; 4096]));
    let i = init.0.as_ptr();
    println!("in use at the start: {:#x} cycles", inuse());
    unsafe {
        asm!("xrstor64 [{}]", in(reg) i, in("eax") 1, in("edx") 0);
        println!("after xrstor of init: {:#x} cycles", inuse());
        std::thread::sleep(std::time::Duration::from_millis(5));
        println!("after a sleep: {:#x} cycles", inuse());
        asm!("fninit");
        println!("after fninit: {:#x} cycles", inuse());
        asm!("xrstor64 [{}]", in(reg) i, in("eax") 1, in("edx") 0);
        asm!("fld1", "fstp st(0)");
        println!("after fld1, fstp: {:#x} cycles", inuse());
        asm!("xrstor64 [{}]", in(reg) i, in("eax") 1, in("edx") 0);
        asm!("pxor mm0, mm0", "emms");
        println!("after mmx, emms: {:#x} cycles", inuse());
        asm!("fninit");
        asm!("fxsave64 [{}]", in(reg) p);
        println!("image of fninit after mmx: {:x?} {:x?} cycles", &a.0[..24], &a.0[32..48]);
        asm!("xrstor64 [{}]", in(reg) i, in("eax") 1, in("edx") 0);
        let p = a.0.as_mut_ptr();
        asm!("fxsave64 [{}]", in(reg) p);
        println!("image of init: {:x?} {:x?} cycles", &a.0[..24], &a.0[32..48]);
        t("xgetbv 1", || {
            inuse();
        });
        t("fnstcw", || asm!("fnstcw [{}]", in(reg) p));
        t("fnstcw, fnstsw", || asm!("fnstcw [{}]", "fnstsw ax", in(reg) p, out("ax") _));
        t("fnstenv, fldenv", || asm!("fnstenv [{0}]", "fldenv [{0}]", in(reg) p));
        t("fnstenv", || asm!("fnstenv [{0}]", in(reg) p));
        t("fninit", || asm!("fninit"));
        t("xrstor init", || asm!("xrstor64 [{}]", in(reg) i, in("eax") 1, in("edx") 0));
        t("fxsave", || asm!("fxsave64 [{}]", in(reg) p));
        t("xsave x87", || asm!("xsave64 [{}]", in(reg) p, in("eax") 1, in("edx") 0));
        t("xsave, xrstor init", || asm!("xsave64 [{0}]", "xrstor64 [{1}]", in(reg) p, in(reg) i, in("eax") 1, in("edx") 0));
        asm!("fld1", "fstp st(0)", "xsave64 [{}]", in(reg) p, in("eax") 1, in("edx") 0);
        t(
            "xrstor x87, xsave, xrstor init",
            || asm!("xrstor64 [{0}]", "xsave64 [{0}]", "xrstor64 [{1}]", in(reg) p, in(reg) i, in("eax") 1, in("edx") 0),
        );
        t("fxrstor, fxsave, fninit", || asm!("fxrstor64 [{0}]", "fxsave64 [{0}]", "fninit", in(reg) p));
    }
}
