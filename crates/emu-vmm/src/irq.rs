//! Interrupt lines from devices to the interrupt controller.
/// A wire into the interrupt controller. `set(true)` asserts it (level) or produces an edge.
pub trait IrqLine: Send + Sync {
    fn set(&self, level: bool);
}

/// Where a message-signaled interrupt goes: a PCI function's MSI-X entry writes `data` to `addr`
/// (on x86, `addr` in the local APIC's `0xfee0_0000` window names the destination and `data` the
/// vector and delivery mode). The interrupt controller model implements it; a device only calls
/// it, never with a lock of the controller's held.
pub trait MsiSink: Send + Sync {
    fn msi(&self, addr: u64, data: u32);
}

/// Test double that records every message.
#[cfg(test)]
#[derive(Default)]
pub struct TestMsi(pub std::sync::Mutex<Vec<(u64, u32)>>);

#[cfg(test)]
impl MsiSink for TestMsi {
    fn msi(&self, addr: u64, data: u32) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).push((addr, data));
    }
}

#[cfg(test)]
impl TestMsi {
    pub fn take(&self) -> Vec<(u64, u32)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// Test double that records the line level.
#[cfg(test)]
#[derive(Default)]
pub struct TestLine(pub std::sync::atomic::AtomicBool);

#[cfg(test)]
impl IrqLine for TestLine {
    fn set(&self, level: bool) {
        self.0.store(level, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
impl TestLine {
    pub fn level(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Test double that counts how often the line is driven and how often that changed its level:
/// a device that calls the controller only on changes has `calls() == transitions()`.
#[cfg(test)]
#[derive(Default)]
pub struct CountLine {
    level: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicU32,
    transitions: std::sync::atomic::AtomicU32,
}

#[cfg(test)]
impl IrqLine for CountLine {
    fn set(&self, level: bool) {
        use std::sync::atomic::Ordering::SeqCst;
        self.calls.fetch_add(1, SeqCst);
        if self.level.swap(level, SeqCst) != level {
            self.transitions.fetch_add(1, SeqCst);
        }
    }
}

#[cfg(test)]
impl CountLine {
    pub fn level(&self) -> bool {
        self.level.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn calls(&self) -> u32 {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn transitions(&self) -> u32 {
        self.transitions.load(std::sync::atomic::Ordering::SeqCst)
    }
}
