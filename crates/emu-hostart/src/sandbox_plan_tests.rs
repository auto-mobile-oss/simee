use sim_core::scratch::Scratch;

use super::*;

fn never() -> bool {
    false
}

/// A 64-bit little-endian ELF header with one `PT_INTERP` program header naming `loader`.
fn elf_with(loader: &str) -> Vec<u8> {
    let mut b = vec![0u8; 64 + 56];
    b[..4].copy_from_slice(b"\x7fELF");
    b[4] = 2;
    b[5] = 1;
    b[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
    b[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
    b[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
    b[64..68].copy_from_slice(&3u32.to_le_bytes());
    let name = [loader.as_bytes(), b"\0"].concat();
    let at = b.len() as u64;
    b[72..80].copy_from_slice(&at.to_le_bytes());
    b[96..104].copy_from_slice(&(name.len() as u64).to_le_bytes());
    b.extend(name);
    b
}

#[test]
fn a_loader_is_read_from_the_program_header() {
    assert_eq!(interpreter(&elf_with("/lib64/ld-linux-x86-64.so.2")).as_deref(), Some("/lib64/ld-linux-x86-64.so.2"));
    assert_eq!(interpreter(b"#!/bin/sh\n"), None, "a script");
    assert_eq!(interpreter(&elf_with("/x")[..100]), None, "a file cut short is no loader");
    let mut statically_linked = elf_with("/x");
    statically_linked[64] = 1;
    assert_eq!(interpreter(&statically_linked), None);
    let mut lying = elf_with("/x");
    lying[0x38..0x3a].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(interpreter(&lying), Some("/x".into()), "the first header is the one");
    lying[0x20..0x28].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(interpreter(&lying), None, "an offset past the end is nothing, not a panic");
}

#[test]
fn the_loaders_listing_gives_the_paths() {
    let text = "\tlinux-vdso.so.1 (0x00007ffd)\n\tlibm.so.6 => /lib/x86_64-linux-gnu/libm.so.6 (0x00007f1)\n\
                \tlibnot.so => not found\n\t/lib64/ld-linux-x86-64.so.2 (0x00007f2)\n";
    assert_eq!(parse_list(text), [PathBuf::from("/lib/x86_64-linux-gnu/libm.so.6"), PathBuf::from("/lib64/ld-linux-x86-64.so.2")]);
}

#[test]
fn the_process_names_its_own_proc_folder() {
    let mut buf = [0u8; 32];
    for pid in [1u32, 42, 4_194_304, u32::MAX] {
        let len = Plan::proc_path(pid, &mut buf);
        assert_eq!(std::str::from_utf8(&buf[..len]).expect("text"), format!("/proc/{pid}"));
        assert_eq!(buf[len], 0);
    }
}

fn plan(abi: u32, dir: &Path) -> Plan {
    let (run, given, program) = (dir.join("run"), dir.join("given"), dir.join("program"));
    std::fs::create_dir_all(&run).expect("run");
    std::fs::create_dir_all(&given).expect("given");
    std::fs::write(dir.join("one-file"), "x").expect("file");
    sim_core::script::write_script(&program, "exit 0\n");
    let reads = [given, dir.join("one-file")];
    Plan::new(abi, &Inputs { program: &program, run: &run, reads: &reads, env: &[] }, &never).expect("a plan")
}

fn access(plan: &Plan, path: &Path) -> u64 {
    let real = std::fs::canonicalize(path).expect("there");
    plan.rules.iter().find(|r| r.path.to_bytes() == real.as_os_str().as_bytes()).map_or(0, |r| r.access)
}

#[test]
fn each_path_gets_what_its_job_needs_and_no_more() {
    let dir = Scratch::new("emu-hostart-plan");
    let p = plan(3, &dir);
    assert_eq!(access(&p, &dir.join("run")), fs::WRITE_ALL);
    assert_eq!(access(&p, &dir.join("run")) & fs::EXECUTE, 0, "nothing the app writes is run");
    assert_eq!(access(&p, &dir.join("given")), fs::READ, "a folder it may read");
    assert_eq!(access(&p, &dir.join("one-file")), fs::READ_FILE, "a file: no directory rights, which the kernel refuses on one");
    assert_eq!(access(&p, &dir.join("program")), fs::READ_FILE | fs::EXECUTE, "the one program it is started as");
    assert_eq!(p.rules.iter().filter(|r| r.access & fs::EXECUTE != 0).count(), 1, "and no other file is run");
    for r in &p.rules {
        assert_eq!(r.access & fs::WRITE_FILE != 0, r.path.to_bytes().ends_with(b"/run"), "{:?}", r.path);
    }
}

#[test]
fn what_the_kernel_lacks_isnt_asked_for() {
    let dir = Scratch::new("emu-hostart-plan-abi");
    let (three, six) = (plan(3, &dir), plan(6, &dir));
    assert_eq!((three.handled_fs, three.handled_net, three.scoped), (fs::ABI3, 0, 0));
    assert_eq!((six.handled_fs, six.handled_net, six.scoped), (fs::ABI3 | fs::IOCTL_DEV, NET_TCP, SCOPES));
    // A rule may hold only what is handled, or the kernel refuses it.
    for p in [&three, &six] {
        assert!(p.rules.iter().all(|r| r.access & !p.handled_fs == 0));
    }
    assert!(six.rules.iter().all(|r| r.access & fs::IOCTL_DEV == 0), "handled and never given: no device takes an ioctl");
}

#[test]
fn a_path_that_isnt_there_is_an_error_not_a_rule() {
    let dir = Scratch::new("emu-hostart-plan-missing");
    let program = dir.join("program");
    sim_core::script::write_script(&program, "exit 0\n");
    let reads = [dir.join("none")];
    let e = Plan::new(3, &Inputs { program: &program, run: &dir, reads: &reads, env: &[] }, &never).err();
    assert!(e.is_some_and(|e| e.to_string().contains("none")));
}
