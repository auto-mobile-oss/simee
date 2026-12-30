//! Boots the pinned Redroid image in a container on this host and keeps it up:
//! `cargo run -p simee-emu-container --example boot -- DIR ADB_PORT [SECONDS] [key=value...]`.
//! DIR gets the image (a download of about 0.7 GB the first time), the device's state and `boot.log`;
//! adb reaches the device at `127.0.0.1:ADB_PORT`. The `key=value` arguments go to Android's `/init`.
//! Needs `simee-container-helper` beside the example's directory (`cargo build -p simee-emu-container --bins`).
#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use simee_emu_container::launch::{self, AdbAuth, Display, GpuMode, Helper, IdMap, Spec};
    use simee_emu_container::{ImageRequest, ensure_image, image, probe::FsView};
    use std::time::{Duration, Instant};

    let mut args = std::env::args().skip(1);
    let usage = "usage: boot DIR ADB_PORT [SECONDS] [key=value...]";
    let dir = std::path::absolute(args.next().ok_or(usage)?)?;
    let adb_port: u16 = args.next().ok_or(usage)?.parse()?;
    let mut rest: Vec<String> = args.collect();
    let secs = match rest.first().and_then(|s| s.parse().ok()) {
        Some(n) => {
            rest.remove(0);
            n
        }
        None => 600u64,
    };
    let exe = std::env::current_exe()?;
    let program = exe.ancestors().nth(2).ok_or("the example has no target directory")?.join("simee-container-helper");
    // Trial only: a program that stands in for the helper and is given the real one.
    let helper = match std::env::var("BOOT_SUPERVISOR") {
        Ok(p) => Helper { program: p.into(), prefix: vec![program.display().to_string()] },
        Err(_) => Helper { program, prefix: vec![] },
    };
    let idmap = IdMap::for_host(&FsView, rustix::process::getegid().as_raw())?;
    std::fs::create_dir_all(&dir)?;
    let arch = std::env::consts::ARCH;
    let at = Instant::now();
    let paths =
        ensure_image(&ImageRequest { cache: &dir, android: 15, arch, fetch: image::Fetch::Allowed, idmap: &idmap, helper: &helper })?;
    println!("image ready in {:.1} s: {}", at.elapsed().as_secs_f64(), paths.rootfs.display());
    // Trial only: a script that changes the unpacked image, given its path and the host uid of the container's root.
    if let Ok(script) = std::env::var("BOOT_PREPARE") {
        let ok = std::process::Command::new(script).arg(&paths.rootfs).arg(idmap.container_root_owner().0.to_string()).status()?.success();
        if !ok {
            return Err("BOOT_PREPARE failed".into());
        }
    }
    let (img, _) = image::pinned(15, arch).ok_or("no pinned image")?;
    let spec = Spec {
        dir: dir.join("device"),
        rootfs: paths.rootfs,
        entrypoint: img.entrypoint.iter().map(|s| (*s).to_string()).collect(),
        display: Display { width: 720, height: 1280, dpi: 320, fps: Some(60) },
        gpu: GpuMode::Guest,
        props: rest,
        adb_port,
        adb_auth: AdbAuth::Disabled,
    };
    let plan = launch::plan(&spec, &FsView, idmap, helper)?;
    println!("network: {:?}\ninit: {}", plan.net.uplink, plan.init.join(" "));
    let mut c = launch::start(&plan, &dir.join("boot.log"))?;
    println!("started pid {}", c.pid());
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if !c.running() {
            println!("the container ended: {}", c.wait()?);
            return Err("the container ended early (see boot.log)".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    c.kill()?;
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    println!("containers need a Linux host");
}
