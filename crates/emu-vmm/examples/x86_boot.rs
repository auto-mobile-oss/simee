//! Boots an x86_64 kernel (a bzImage, such as an Android system image's `kernel-ranchu`) on the
//! x86 machine under the Windows Hypervisor Platform or Linux's KVM, with the probe initramfs (`x86::probe`:
//! an `/init` that prints one line) unless another initrd is given, and waits for a line on the
//! serial console: the first-boot check of #2249, which the `Windows x86 boot` and `Linux x86 boot` workflows run. They
//! also expect the kernel's `ttyS0 at I/O 0x3f8` line (the DSDT's COM1, #2277).
//!
//!     cargo run --release -p simee-emu-vmm --example x86_boot -- <bzImage> [--initrd PATH]
//!         [--expect TEXT]... [--timeout SECS] [--mem MIB] [--cpus N] [--high-window] [-- cmdline...]
//!
//! `--high-window` gives the PCI root bridge the window above RAM that graphics memory goes in.
//!
//! The guest console (COM1) goes to stdout as it arrives. Exits 0 when every expected text (each
//! `--expect`; by default the probe's line) has appeared, printing the time
//! from launch to the last; 1 when the machine stops
//! first or the timeout passes, with how it stopped and its exit counters.
#[cfg(hv_x86)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use simee_emu_vmm::vcpu::StopReason;
    use simee_emu_vmm::x86::machine::X86Config;
    use simee_emu_vmm::x86::probe::{PROBE_LINE, initramfs};

    let launched = Instant::now();
    let args = match parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "x86_boot: {e}\nusage: x86_boot <bzImage> [--initrd PATH] [--expect TEXT]... [--timeout SECS] [--mem MIB] [--cpus N] [--high-window] [-- cmdline...]"
            );
            return ExitCode::from(2);
        }
    };
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("reading {p}: {e}"));
    let (kernel, initrd) = match (read(&args.kernel), args.initrd.as_deref().map(read).transpose()) {
        (Ok(k), Ok(i)) => (k, i.unwrap_or_else(|| initramfs(PROBE_LINE))),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("x86_boot: {e}");
            return ExitCode::from(2);
        }
    };
    let expect = if args.expect.is_empty() { vec![PROBE_LINE.to_string()] } else { args.expect };
    let pending = std::sync::Arc::new(std::sync::Mutex::new(expect.iter().map(|e| e.clone().into_bytes()).collect::<Vec<_>>()));
    let cmdline = args.cmdline.unwrap_or_else(|| {
        // 8250.nr_uarts=1 as stock passes it: the image's kernel builds the 8250 driver with no
        // runtime ports, and the driver (and the DSDT's COM1 it binds) is off without it.
        // The 16550 from the first instruction (earlycon), then as ttyS0; no_timer_check skips
        // the IO-APIC timer probe stock's x86 command line skips too; panic=-1 resets at once,
        // so a panic stops the machine instead of waiting out the timeout.
        "8250.nr_uarts=1 console=ttyS0 earlycon=uart8250,io,0x3f8,115200 no_timer_check panic=-1 rdinit=/init".into()
    });
    eprintln!(
        "x86_boot: kernel {} ({} bytes), initrd {} bytes, {} MiB, {} CPUs, command line: {cmdline}",
        args.kernel,
        kernel.len(),
        initrd.len(),
        args.mem_mib,
        args.cpus
    );
    let (found_tx, found_rx) = std::sync::mpsc::channel();
    let console = Watch { line: Vec::new(), pending: pending.clone(), launched, first: None, found: Some(found_tx) };
    let cfg = X86Config {
        kernel,
        initrd: Some(initrd),
        cmdline,
        ram: args.mem_mib << 20,
        cpus: args.cpus,
        high_window: args.high_window,
        acpi: Vec::new(),
        console: Box::new(console),
        clock: Default::default(),
    };
    // `EMU_X86_CPU=soft` runs the guest on simee's own CPU instead of KVM.
    #[cfg(hv_kvm_x86)]
    let started = simee_emu_vmm::hv::x86::cpu().and_then(|cpu| {
        eprintln!("x86_boot: guest CPU: {cpu:?}");
        simee_emu_vmm::x86::machine::start_with(cpu, cfg)
    });
    #[cfg(not(hv_kvm_x86))]
    let started = simee_emu_vmm::x86::machine::start(cfg);
    let running = match started {
        Ok(r) => r,
        Err(e) => {
            eprintln!("x86_boot: could not start the machine: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("x86_boot: vCPU started {} ms after launch", launched.elapsed().as_millis());
    let deadline = launched + Duration::from_secs(args.timeout_secs);
    let outcome = loop {
        if let Ok(at) = found_rx.recv_timeout(Duration::from_millis(50)) {
            break Ok(at);
        }
        let missing = || {
            pending
                .lock()
                .map(|p| p.iter().map(|m| format!("\"{}\"", String::from_utf8_lossy(m))).collect::<Vec<_>>().join(", "))
                .unwrap_or_default()
        };
        if let Some(reason) = running.wait_stop(Duration::ZERO) {
            break Err(format!("the machine stopped before {}: {reason:?}", missing()));
        }
        if Instant::now() >= deadline {
            break Err(format!("no {} within {} s", missing(), args.timeout_secs));
        }
    };
    let exits = running.exits();
    #[cfg(hv_kvm_x86)]
    if let Some(line) = running.summary() {
        eprintln!("x86_boot: {line}");
    }
    let reason = running.stop(StopReason::Requested);
    for (i, e) in exits.iter().enumerate() {
        let counts: Vec<String> = e.iter().filter(|(_, n)| *n > 0).map(|(k, n)| format!("{k}={n}")).collect();
        eprintln!("x86_boot: vcpu{i} exits: {}", counts.join(" "));
    }
    match outcome {
        Ok(at) => {
            eprintln!(
                "x86_boot: {} on the console {} ms after launch (stopped: {reason:?})",
                expect.iter().map(|e| format!("\"{e}\"")).collect::<Vec<_>>().join(" and "),
                at.as_millis()
            );
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("x86_boot: FAILED: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(hv_x86)]
struct Args {
    kernel: String,
    initrd: Option<String>,
    expect: Vec<String>,
    timeout_secs: u64,
    mem_mib: u64,
    cpus: u32,
    high_window: bool,
    cmdline: Option<String>,
}

#[cfg(hv_x86)]
fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        kernel: String::new(),
        initrd: None,
        expect: Vec::new(),
        timeout_secs: 120,
        mem_mib: 1024,
        cpus: 1,
        high_window: false,
        cmdline: None,
    };
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--initrd" => a.initrd = Some(value()?),
            "--expect" => a.expect.push(value()?),
            "--timeout" => a.timeout_secs = value()?.parse().map_err(|e| format!("--timeout: {e}"))?,
            "--mem" => a.mem_mib = value()?.parse().map_err(|e| format!("--mem: {e}"))?,
            "--cpus" => a.cpus = value()?.parse().map_err(|e| format!("--cpus: {e}"))?,
            "--high-window" => a.high_window = true,
            "--" => {
                a.cmdline = Some(it.collect::<Vec<_>>().join(" "));
                break;
            }
            other if a.kernel.is_empty() && !other.starts_with("--") => a.kernel = other.into(),
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    if a.kernel.is_empty() {
        return Err("no kernel".into());
    }
    Ok(a)
}

/// The guest console: copied to stdout as it comes, each line checked for the expected texts;
/// `found` fires when the last of `pending` has appeared.
#[cfg(hv_x86)]
struct Watch {
    line: Vec<u8>,
    pending: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    launched: std::time::Instant,
    first: Option<std::time::Duration>,
    found: Option<std::sync::mpsc::Sender<std::time::Duration>>,
}

#[cfg(hv_x86)]
impl std::io::Write for Watch {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.first.is_none() {
            let at = self.launched.elapsed();
            self.first = Some(at);
            eprintln!("x86_boot: first console output {} ms after launch", at.as_millis());
        }
        let mut out = std::io::stdout().lock();
        out.write_all(buf)?;
        out.flush()?;
        for &b in buf {
            if b == b'\n' {
                self.line.clear();
                continue;
            }
            self.line.push(b);
            let Some(tx) = self.found.as_ref() else { continue };
            let Ok(mut pending) = self.pending.lock() else { continue };
            pending.retain(|e| !e.is_empty() && !self.line.windows(e.len()).any(|w| w == e.as_slice()));
            if pending.is_empty() {
                let _ = tx.send(self.launched.elapsed());
                self.found = None;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

#[cfg(not(hv_x86))]
fn main() -> std::process::ExitCode {
    eprintln!("x86_boot runs the x86 machine on the Windows Hypervisor Platform or KVM: x86_64 Windows and Linux only");
    std::process::ExitCode::from(2)
}
