use sim_core::scratch::Scratch;

use super::*;
use crate::app::OPENGL;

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

/// A program whose loader is a script that lists libraries as `ld.so --list` does: `libGLESv2.so` needs two X11 files and a
/// third that isn't installed, the others only what is under `dir/sys`.
fn with_renderer(dir: &Path, renderer: bool) -> Plan {
    let sys = dir.join("sys");
    std::fs::create_dir_all(&sys).expect("sys");
    for f in ["libX11.so.6", "libxcb.so.1", "libc.so.6"] {
        std::fs::write(sys.join(f), "x").expect(f);
    }
    // A link: a rule names the real file.
    let _ = std::os::unix::fs::symlink(sys.join("libxcb.so.1"), sys.join("libxcb-link.so"));
    let loader = dir.join("loader");
    let script = format!(
        "case \"$2\" in\n*libGLESv2.so) echo '\\tlibX11.so.6 => {0}/libX11.so.6 (0x1)'; echo '\\tlibxcb.so => {0}/libxcb-link.so (0x2)'; echo '\\tlibXext.so.6 => not found';;\n*) echo '\\tlibc.so.6 => {0}/libc.so.6 (0x3)';;\nesac\n",
        sys.display()
    );
    sim_core::script::write_script(&loader, &script);
    let program = dir.join("program");
    std::fs::write(&program, elf_with(loader.to_str().expect("utf8"))).expect("program");
    let (run, folder) = (dir.join("run"), dir.join("gles_angle"));
    std::fs::create_dir_all(&run).expect("run");
    std::fs::create_dir_all(&folder).expect("folder");
    let mut reads = vec![dir.join("given")];
    std::fs::create_dir_all(&reads[0]).expect("given");
    if renderer {
        for name in OPENGL {
            std::fs::write(folder.join(name), "x").expect(name);
        }
        reads.push(folder);
    }
    Plan::new(3, &Inputs { program: &program, run: &run, reads: &reads, env: &[] }, &never).expect("a plan")
}

#[test]
fn a_renderer_adds_the_files_its_libraries_list_and_nothing_else() {
    let dir = Scratch::new("emu-hostart-plan-renderer");
    let (with, without) = (with_renderer(&dir, true), with_renderer(&dir, false));
    let paths = |p: &Plan| p.rules.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
    let extra: Vec<_> = with.rules.iter().filter(|r| !without.rules.contains(r)).collect();
    // The folder is a read rule of its own; the rest are exactly the listed files, each by its real path, read only.
    let real = |name: &str| std::fs::canonicalize(dir.join("sys").join(name)).expect("there");
    let want = [real("libX11.so.6"), real("libxcb.so.1")];
    let files: Vec<_> = extra.iter().filter(|r| !r.path.to_bytes().ends_with(b"/gles_angle")).collect();
    assert_eq!(files.len(), want.len(), "{files:?}");
    for path in &want {
        assert_eq!(access(&with, path), fs::READ_FILE, "{path:?}");
    }
    assert!(files.iter().all(|r| r.access == fs::READ_FILE), "no directory, no write, no execute");
    assert_eq!(extra.len(), files.len() + 1, "and the renderer's folder, which was already read by `reads`");
    assert_eq!(paths(&without).len() + extra.len(), paths(&with).len());
    assert!(with.rules.iter().all(|r| r.path.to_bytes() != dir.join("sys").as_os_str().as_bytes()), "never the folder of them");
}

#[test]
fn a_library_the_loader_cant_find_is_left_out_and_the_plan_stands() {
    let dir = Scratch::new("emu-hostart-plan-notfound");
    let p = with_renderer(&dir, true);
    assert!(p.rules.iter().all(|r| !r.path.to_bytes().ends_with(b"libXext.so.6")));
}

#[test]
fn the_frameworks_native_library_adds_the_system_libraries_it_needs() {
    let dir = Scratch::new("emu-hostart-plan-framework");
    let sys = dir.join("sys");
    std::fs::create_dir_all(&sys).expect("sys");
    for f in ["librt.so.1", "libc.so.6"] {
        std::fs::write(sys.join(f), "x").expect(f);
    }
    let loader = dir.join("loader");
    let script = format!(
        "case \"$2\" in\n*libandroid_runtime.so) echo '\\tlibrt.so.1 => {0}/librt.so.1 (0x1)';;\n*) echo '\\tlibc.so.6 => {0}/libc.so.6 (0x3)';;\nesac\n",
        sys.display()
    );
    sim_core::script::write_script(&loader, &script);
    let program = dir.join("program");
    std::fs::write(&program, elf_with(loader.to_str().expect("utf8"))).expect("program");
    let (run, lib64) = (dir.join("run"), dir.join("lib64"));
    std::fs::create_dir_all(&run).expect("run");
    std::fs::create_dir_all(&lib64).expect("lib64");
    std::fs::write(lib64.join("libandroid_runtime.so"), "x").expect("lib");
    let plan = |reads: &[PathBuf]| Plan::new(3, &Inputs { program: &program, run: &run, reads, env: &[] }, &never).expect("a plan");
    let (with, without) = (plan(&[lib64]), plan(&[]));
    let librt = std::fs::canonicalize(sys.join("librt.so.1")).expect("there");
    assert_eq!(access(&with, &librt), fs::READ_FILE, "read only, by its real path");
    assert_eq!(access(&without, &librt), 0, "only a run that has the library");
}
