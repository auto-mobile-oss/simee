//! What keeping the guest's arithmetic flags costs around a TLB check, a poll and the compare of a page's number, and the ways to do
//! without. The sequences called "now" are `crates/emu-x86gen/src/{flags,mem,link}.rs` of e5c61868a, instruction for instruction.
//!
//!   rustc -O --edition 2024 flags.rs && ./flags
//!
//! Every arm runs eight blocks a round of its loop, each with the same guest instructions and another address, all of it in the L1 cache.
//! It returns its registers, which have to be those of the arm without a check.
#![cfg_attr(not(all(target_arch = "x86_64", target_os = "linux")), allow(dead_code, unused_imports))]

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[path = "rig.rs"]
mod rig;

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() {
    lab::main();
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod lab {
    use std::arch::{asm, global_asm};

    use super::rig;

    const LOOPS: u64 = 50_000;
    const BLOCKS: u64 = 8;

    // Offsets from GS: SAVED_FLAGS 808, SPILL 810, the mask for pext 820, STACK_ENTRY 840, its opposite tag 868 and distance 870,
    // REQUEST 400, a pointer to a readable word 480, page numbers 9000. The TLB as it is 1000: read tag, write tag, page.
    // The same with opposite tags and distances 5000. By columns: opposite tags a000, distances b000.

    macro_rules! table {
        () => {
            "mov r11, r10\n shr r11, 7\n and r11d, 0x3fe0\n xor r10, gs:[r11 + 0x1000]\n cmp r10, 4088\n ja 8f\n add r10, gs:[r11 + 0x1010]\n"
        };
    }
    macro_rules! stack {
        () => {
            "xor r10, gs:[0x840]\n cmp r10, 4088\n ja 8f\n add r10, gs:[0x850]\n"
        };
    }
    macro_rules! save {
        () => {
            "mov r11, rax\n lahf\n seto al\n mov gs:[0x808], ax\n mov rax, r11\n"
        };
    }
    macro_rules! restore {
        () => {
            "mov r11, rax\n movzx eax, word ptr gs:[0x808]\n add al, 0x7f\n sahf\n mov rax, r11\n"
        };
    }
    macro_rules! save_dword {
        () => {
            "mov r11, rax\n lahf\n seto al\n mov gs:[0x808], eax\n mov rax, r11\n"
        };
    }
    macro_rules! save_bytes {
        () => {
            "mov r11, rax\n seto byte ptr gs:[0x808]\n lahf\n mov gs:[0x809], ah\n mov rax, r11\n"
        };
    }
    macro_rules! restore_bytes {
        () => {
            "mov r11, rax\n mov al, gs:[0x808]\n add al, 0x7f\n mov ah, gs:[0x809]\n sahf\n mov rax, r11\n"
        };
    }
    macro_rules! save_xmm {
        () => {
            "mov r11, rax\n lahf\n seto al\n vmovd xmm16, eax\n mov rax, r11\n"
        };
    }
    macro_rules! restore_xmm {
        () => {
            "mov r11, rax\n vmovd eax, xmm16\n add al, 0x7f\n sahf\n mov rax, r11\n"
        };
    }
    macro_rules! save_pushf {
        () => {
            "pushfq\n pop qword ptr gs:[0x808]\n"
        };
    }
    // A check without flags. rcx is out of the way in the area, or in xmm16.
    macro_rules! flagless {
        ($away:literal, $index:literal, $tag:literal, $distance:literal, $home:literal) => {
            concat!(
                $away, "\n", $index, "\n mov r11, gs:[rcx*8 + ", $distance, "]\n mov rcx, gs:[rcx*8 + ", $tag, "]\n",
                "lea rcx, [r10 + rcx + 7]\n lea r10, [r10 + r11]\n mov r11d, 12\n shrx rcx, rcx, r11\n jrcxz 5f\n jmp 8f\n 5:\n", $home, "\n"
            )
        };
    }
    macro_rules! rows {
        () => {
            flagless!("mov gs:[0x810], rcx", "pext rcx, r10, gs:[0x820]\n lea ecx, [rcx*4]", "0x5000", "0x5010", "mov rcx, gs:[0x810]")
        };
    }
    macro_rules! columns {
        () => {
            flagless!("mov gs:[0x810], rcx", "pext rcx, r10, gs:[0x820]", "0xa000", "0xb000", "mov rcx, gs:[0x810]")
        };
    }
    macro_rules! columns_256 {
        () => {
            flagless!("mov gs:[0x810], rcx", "rorx rcx, r10, 12\n movzx ecx, cl", "0xa000", "0xb000", "mov rcx, gs:[0x810]")
        };
    }
    macro_rules! columns_xmm {
        () => {
            flagless!("vmovq xmm16, rcx", "pext rcx, r10, gs:[0x820]", "0xa000", "0xb000", "vmovq rcx, xmm16")
        };
    }
    macro_rules! stack_flagless {
        () => {
            concat!(
                "mov gs:[0x810], rcx\n mov r11, gs:[0x868]\n lea rcx, [r10 + r11 + 7]\n mov r11d, 12\n shrx rcx, rcx, r11\n jrcxz 5f\n jmp 8f\n 5:\n",
                "mov rcx, gs:[0x810]\n mov r11, gs:[0x870]\n lea r10, [r10 + r11]\n"
            )
        };
    }

    /// `fn(loops, page, out)`. rcx is 1 and rdx counts up by it, so that no result is 0.
    macro_rules! code {
        ($name:ident, $($body:expr),* $(,)?) => {
            global_asm!(concat!(
                ".p2align 6\n", stringify!($name), ":\n",
                "push rbx\n push rbp\n push r12\n push r13\n push r14\n push r15\n push rdx\n",
                "mov r14, rdi\n mov rbx, rsi\n lea r13, [rsi + 0x800]\n mov ecx, 1\n mov edx, 1\n xor eax, eax\n xor esi, esi\n xor edi, edi\n xor ebp, ebp\n",
                ".p2align 6\n 2:\n .irp d, 0, 0x40, 0x80, 0xc0, 0x100, 0x140, 0x180, 0x1c0\n", $($body,)* ".endr\n dec r14\n jnz 2b\n",
                "pop r8\n mov [r8], rax\n mov [r8 + 8], rbx\n mov [r8 + 16], rcx\n mov [r8 + 24], rdx\n mov [r8 + 32], rsi\n mov [r8 + 40], rdi\n mov [r8 + 48], rbp\n",
                "pop r15\n pop r14\n pop r13\n pop r12\n pop rbp\n pop rbx\n ret\n 8: ud2\n"
            ));
            unsafe extern "sysv64" {
                fn $name(loops: u64, page: *mut u8, out: *mut [u64; 7]);
            }
        };
    }

    // Flags that nobody reads before they are overwritten; the next address doesn't depend on the load.
    macro_rules! dead {
        ($name:ident, $save:expr, $check:expr) => {
            code!($name, "add rdx, rcx\n", $save, "lea r10, [rbx + \\d]\n", $check, "mov rax, [r10]\n lea rsi, [rsi + rax]\n lea rdi, [rdi + rdx]\n test rax, rax\n jz 8f\n");
        };
    }
    code!(dead_free, "add rdx, rcx\n mov rax, [rbx + \\d]\n lea rsi, [rsi + rax]\n lea rdi, [rdi + rdx]\n test rax, rax\n jz 8f\n");
    dead!(dead_none, "", table!());
    dead!(dead_save, save!(), table!());
    dead!(dead_dword, save_dword!(), table!());
    dead!(dead_bytes, save_bytes!(), table!());
    dead!(dead_xmm, save_xmm!(), table!());
    dead!(dead_pushf, save_pushf!(), table!());
    dead!(dead_result, "mov gs:[0x810], rdx\n", table!());
    dead!(dead_name, "mov dword ptr gs:[0x818], 12345\n", table!());
    dead!(dead_carry, "setc byte ptr gs:[0x808]\n", table!());
    dead!(dead_rows, "", rows!());
    dead!(dead_columns, "", columns!());
    dead!(dead_columns_256, "", columns_256!());
    dead!(dead_columns_xmm, "", columns_xmm!());
    code!(dead_up, "lea r10, [rbx + \\d]\n", table!(), "add rdx, rcx\n mov rax, [r10]\n lea rsi, [rsi + rax]\n lea rdi, [rdi + rdx]\n test rax, rax\n jz 8f\n");

    // The same where each address comes from the load before.
    macro_rules! chase {
        ($name:ident, $save:expr, $check:expr) => {
            code!($name, "add rdx, rcx\n", $save, "lea r10, [rbx + 0x200]\n", $check, "mov rbx, [r10]\n lea rdi, [rdi + rdx]\n test rbx, rbx\n jz 8f\n");
        };
    }
    chase!(chase_none, "", table!());
    chase!(chase_save, save!(), table!());
    chase!(chase_bytes, save_bytes!(), table!());
    chase!(chase_rows, "", rows!());
    chase!(chase_columns, "", columns!());

    // Flags that are read behind the check: `dec`, a load, `jz`.
    macro_rules! live {
        ($name:ident, $save:expr, $check:expr, $restore:expr) => {
            code!($name, "add rdx, rcx\n", $save, "lea r10, [rbx + \\d]\n", $check, "mov rax, [r10]\n lea rsi, [rsi + rax]\n", $restore, "jz 8f\n lea rdi, [rdi + rdx]\n");
        };
    }
    live!(live_wrong, "", table!(), "");
    live!(live_save, save!(), table!(), restore!());
    live!(live_bytes, save_bytes!(), table!(), restore!());
    live!(live_bytes_both, save_bytes!(), table!(), restore_bytes!());
    live!(live_twice, concat!(save!(), restore!(), save!()), table!(), restore!());
    live!(live_xmm, save_xmm!(), table!(), restore_xmm!());
    live!(live_zero, "setz byte ptr gs:[0x808]\n", table!(), "cmp byte ptr gs:[0x808], 1\n");
    live!(live_again, "", table!(), "test rdx, rdx\n");
    live!(live_rows, "", rows!(), "");
    live!(live_columns, "", columns!(), "");
    code!(live_up, "lea r10, [rbx + \\d]\n", table!(), "add rdx, rcx\n mov rax, [r10]\n lea rsi, [rsi + rax]\n jz 8f\n lea rdi, [rdi + rdx]\n");

    // A push and a pop, with flags nobody reads before each.
    macro_rules! stacked {
        ($name:ident, $save:expr, $check:expr) => {
            code!($name, "add rdx, rcx\n", $save, "lea r10, [r13 - 8]\n", $check, "mov [r10], rdx\n lea r13, [r13 - 8]\n add rbp, rcx\n", $save, "mov r10, r13\n", $check,
                "mov rax, [r10]\n lea r13, [r13 + 8]\n lea rsi, [rsi + rax]\n");
        };
    }
    stacked!(stack_none, "", stack!());
    stacked!(stack_save, save!(), stack!());
    stacked!(stack_bytes, save_bytes!(), stack!());
    stacked!(stack_without, "", stack_flagless!());

    // A poll between a flag's maker and its reader.
    macro_rules! poll {
        ($name:ident, $poll:expr) => {
            code!($name, "mov rax, [rbx + \\d]\n lea rsi, [rsi + rax]\n add rdx, rcx\n", $poll, "jz 8f\n lea rdi, [rdi + rdx]\n");
        };
    }
    poll!(poll_none, "");
    poll!(poll_now, "mov r11, rcx\n mov ecx, gs:[0x400]\n jrcxz 5f\n .byte 0xe9\n .long 8f - . - 4\n 5:\n mov rcx, r11\n");
    poll!(poll_again, "cmp dword ptr gs:[0x400], 0\n jne 8f\n test rdx, rdx\n");
    poll!(poll_save, concat!(save!(), "cmp dword ptr gs:[0x400], 0\n jne 8f\n", restore!()));
    poll!(poll_pointer, "mov r11, gs:[0x480]\n mov r11d, [r11]\n");
    poll!(poll_page, "mov r11d, gs:[0x488]\n");

    // A jump to another page's block, whose number is compared there. Each block ends in a jump of its own.
    macro_rules! outer {
        ($name:ident, $arrive:expr) => {
            code!($name, "mov rax, [rbx + \\d]\n lea rsi, [rsi + rax]\n add rdx, rcx\n jz 8f\n", $arrive);
        };
    }
    outer!(outer_direct, "jmp 6f\n .p2align 4\n 6:\n lea rdi, [rdi + rdx]\n jmp 9f\n .p2align 4\n 9:\n");
    outer!(outer_now, "jmp 5f\n .p2align 4\n 6:\n lea rdi, [rdi + rdx]\n jmp 9f\n 5:\n mov r11, rcx\n mov ecx, gs:[0x9000 + \\d]\n lea ecx, [rcx - 7]\n jrcxz 7f\n mov rcx, r11\n jmp 8f\n 7:\n mov rcx, r11\n jmp 6b\n .p2align 4\n 9:\n");
    outer!(outer_before, "jmp 5f\n .p2align 4\n 4:\n mov rcx, r11\n jmp 8f\n .p2align 4\n 5:\n mov r11, rcx\n mov ecx, gs:[0x9000 + \\d]\n lea ecx, [rcx - 7]\n jrcxz 7f\n jmp 4b\n 7:\n mov rcx, r11\n lea rdi, [rdi + rdx]\n jmp 9f\n .p2align 4\n 9:\n");
    outer!(outer_cmp, "jmp 5f\n .p2align 4\n 6:\n lea rdi, [rdi + rdx]\n jmp 9f\n 5:\n cmp dword ptr gs:[0x9000 + \\d], 7\n jne 8f\n jmp 6b\n .p2align 4\n 9:\n");
    outer!(outer_cmp_before, "jmp 5f\n .p2align 4\n 5:\n cmp dword ptr gs:[0x9000 + \\d], 7\n jne 8f\n lea rdi, [rdi + rdx]\n jmp 9f\n .p2align 4\n 9:\n");

    type Code = unsafe extern "sysv64" fn(u64, *mut u8, *mut [u64; 7]);

    struct Bench {
        area: *mut u8,
        page: *mut u8,
    }

    impl Bench {
        fn new() -> Bench {
            let layout = std::alloc::Layout::from_size_align(0x10000, 4096).expect("a layout");
            // SAFETY: sizes above 0; both are used until the program ends.
            let (area, page) = unsafe { (std::alloc::alloc_zeroed(layout), std::alloc::alloc_zeroed(layout)) };
            let put = |at: usize, value: u64| {
                assert!(at + 8 <= 0x10000);
                // SAFETY: inside the area, aligned.
                unsafe { area.add(at).cast::<u64>().write(value) }
            };
            let tag = page as u64;
            // Guest addresses are the host's plus nothing.
            let index = (tag >> 12) as usize & 511;
            for (at, value) in [(0, tag), (8, tag), (16, tag)] {
                put(0x1000 + index * 32 + at, value);
            }
            for (at, value) in [(0, tag.wrapping_neg()), (8, tag.wrapping_neg()), (16, 0)] {
                put(0x5000 + index * 32 + at, value);
            }
            for i in [index, index & 255] {
                put(0xa000 + i * 8, tag.wrapping_neg());
                put(0xb000 + i * 8, 0);
            }
            put(0x820, 511 << 12);
            put(0x840, tag);
            put(0x850, tag);
            put(0x868, tag.wrapping_neg());
            put(0x870, 0);
            // SAFETY: inside the area.
            put(0x480, unsafe { area.add(0x4c0) } as u64);
            for block in 0..8 {
                put(0x9000 + 0x40 * block, 7);
                // SAFETY: inside the page.
                unsafe { page.add(0x40 * block).cast::<u64>().write(3 + block as u64) };
            }
            // SAFETY: inside the page: it leads back to itself.
            unsafe { page.add(0x200).cast::<u64>().write(tag) };
            let set: i64;
            // SAFETY: arch_prctl(ARCH_SET_GS): nothing else uses GS in a 64-bit Linux program.
            unsafe { asm!("syscall", inlateout("rax") 158i64 => set, in("rdi") 0x1001, in("rsi") area, out("rcx") _, out("r11") _) };
            assert_eq!(set, 0, "ARCH_SET_GS");
            Bench { area, page }
        }

        fn run(&self, code: Code, loops: u64) -> [u64; 7] {
            let mut out = [0; 7];
            // SAFETY: the code uses the area and the page as `new` made them, and saves what the ABI says.
            unsafe { code(loops, self.page, &mut out) };
            out
        }

        fn saved(&self) -> u16 {
            // SAFETY: inside the area.
            unsafe { self.area.add(0x808).cast::<u16>().read_volatile() }
        }

        /// The first arm gives the answer for all.
        fn compare(&self, what: &str, arms: &[(&str, bool, Code)]) {
            let expect = self.run(arms[0].2, LOOPS);
            let mut can = Vec::new();
            for &(name, runs, code) in arms {
                if !runs {
                    println!("skipped, this CPU can't: {name}");
                    continue;
                }
                assert_eq!(self.run(code, LOOPS), expect, "{what}: {name}");
                can.push(rig::arm(name, LOOPS * BLOCKS, move || {
                    std::hint::black_box(self.run(code, LOOPS));
                }));
            }
            rig::compare(what, &mut can);
        }
    }

    pub fn main() {
        rig::host();
        let b = Bench::new();
        let bmi2 = std::is_x86_feature_detected!("bmi2");
        let wide = std::is_x86_feature_detected!("avx512vl");
        // Each way to save has to save the same: `add rdx, 1` that gives 0x...01 to 0x...09.
        b.run(dead_save, 3);
        let now = b.saved();
        for (name, code) in [("dword", dead_dword as Code), ("bytes", dead_bytes)] {
            // SAFETY: inside the area.
            unsafe { b.area.add(0x808).cast::<u16>().write_volatile(!now) };
            b.run(code, 3);
            assert_eq!(b.saved(), now, "{name}");
        }
        println!("a block is eight guest instructions or fewer; cycles are of one block, all in L1");
        b.compare("dead flags, a load whose address is known", &[
            ("no check at all", true, dead_free),
            ("check, nothing saved (the flags lost, or known from registers)", true, dead_none),
            ("check moved up before the flags", true, dead_up),
            ("save now, check", true, dead_save),
            ("save with a dword store, check", true, dead_dword),
            ("save as two bytes, ah and seto, check", true, dead_bytes),
            ("save to xmm16, check", wide, dead_xmm),
            ("pushfq and pop, check", true, dead_pushf),
            ("store the result, check", true, dead_result),
            ("store a constant, as a block could to say what gives its flags, check", true, dead_name),
            ("store CF alone, check", true, dead_carry),
            ("check without flags, pext, rows", bmi2, dead_rows),
            ("check without flags, pext, columns", bmi2, dead_columns),
            ("check without flags, rorx and movzx, 256 entries, columns", bmi2, dead_columns_256),
            ("check without flags, pext, columns, rcx in xmm16", bmi2 && wide, dead_columns_xmm),
        ]);
        b.compare("dead flags, each address from the load before", &[
            ("check, nothing saved", true, chase_none),
            ("save now, check", true, chase_save),
            ("save as two bytes, check", true, chase_bytes),
            ("check without flags, pext, rows", bmi2, chase_rows),
            ("check without flags, pext, columns", bmi2, chase_columns),
        ]);
        b.compare("flags read behind the check", &[
            ("check, the flags lost (wrong)", true, live_wrong),
            ("check moved up", true, live_up),
            ("save now, check, sahf", true, live_save),
            ("save as two bytes, check, sahf", true, live_bytes),
            ("save as two bytes, check, back as two bytes", true, live_bytes_both),
            ("save now, sahf at a block's end, save again in the next, check, sahf", true, live_twice),
            ("save to xmm16, check, sahf", wide, live_xmm),
            ("setz to memory, check, cmp", true, live_zero),
            ("check, test of the result", true, live_again),
            ("check without flags, pext, rows", bmi2, live_rows),
            ("check without flags, pext, columns", bmi2, live_columns),
        ]);
        b.compare("a push and a pop, dead flags before each", &[
            ("checks of the kept entry, nothing saved", true, stack_none),
            ("save now before each", true, stack_save),
            ("save as two bytes before each", true, stack_bytes),
            ("checks without flags", bmi2, stack_without),
        ]);
        b.compare("a poll between a flag's maker and its reader", &[
            ("no poll", true, poll_none),
            ("jrcxz, now", true, poll_now),
            ("cmp and jne, test of the result", true, poll_again),
            ("save, cmp and jne, sahf", true, poll_save),
            ("a load through a pointer that faults when asked", true, poll_pointer),
            ("a load of a page that is taken away when asked", true, poll_page),
        ]);
        b.compare("a jump to another page's block", &[
            ("no compare", true, outer_direct),
            ("jrcxz behind the block, now", true, outer_now),
            ("jrcxz right before the block", true, outer_before),
            ("cmp and jne behind the block (the flags lost)", true, outer_cmp),
            ("cmp and jne right before the block (the flags lost)", true, outer_cmp_before),
        ]);
    }
}
