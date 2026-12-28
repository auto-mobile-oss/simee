//! The running guest's main RAM, for the console's `memory`: how much of it the host holds
//! resident (#1004). Registered by the machine once it has mapped the RAM; software mode (QEMU
//! owns the guest's memory) never registers one.
use std::sync::{Arc, Mutex, PoisonError, Weak};

use emu_hvf::GuestRam;

/// Only a view: the RAM goes with its machine, before a guest reboot makes the next one's.
static MAIN: Mutex<Weak<GuestRam>> = Mutex::new(Weak::new());

/// Records `ram` as this process's guest RAM (a guest reboot registers its new mapping).
pub fn register(ram: &Arc<GuestRam>) {
    *MAIN.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(ram);
}

/// Bytes of guest RAM resident on the host, from `mincore` over emu's own mapping; `None` when
/// no guest RAM is registered or the host can't say.
pub fn resident_bytes() -> Option<u64> {
    let ram = MAIN.lock().unwrap_or_else(PoisonError::into_inner).upgrade()?;
    ram.regions().map(|(gpa, len)| ram.resident(gpa, len)).sum()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn resident_bytes_follows_the_pages_the_mapping_has_touched() {
        assert_eq!(resident_bytes(), None, "nothing registered");
        let ram = Arc::new(GuestRam::new(0x4000_0000, 64 << 20).expect("ram"));
        register(&ram);
        assert_eq!(resident_bytes(), Some(0), "untouched pages cost nothing");
        let page = vec![1u8; 1 << 20];
        ram.write(0x4000_0000 + (8 << 20), &page).expect("write");
        let r = resident_bytes().expect("resident");
        assert!((1 << 20..=2 << 20).contains(&r), "{r}");
        drop(ram);
        assert_eq!(resident_bytes(), None, "the RAM went with its owner");
    }
}
