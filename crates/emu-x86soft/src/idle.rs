//! A vCPU that has nothing to do. `hlt` sleeps in `Vcpu::wait`, until a request or the timer. A `pause` says that the guest waits
//! for another vCPU ([`Spin`]).

/// How many `pause`s in one loop before the vCPU gives up its CPU.
const PATIENCE: u32 = 64;

/// The `pause`s of a loop that waits, for a lock most of the time. With more vCPUs than CPUs, the one that holds the lock may be
/// waiting for this very CPU.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Spin {
    /// Where the last one was.
    rip: u64,
    rounds: u32,
}

impl Spin {
    /// Another `pause`, at `rip`. True when the CPU should go to somebody else for a while.
    pub fn round(&mut self, rip: u64) -> bool {
        if rip != self.rip {
            *self = Spin { rip, rounds: 0 };
        }
        self.rounds += 1;
        if self.rounds < PATIENCE {
            return false;
        }
        self.rounds = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_wait_gives_up_the_cpu_and_a_short_one_does_not() {
        let mut spin = Spin::default();
        let given = |spin: &mut Spin, rip, n| (0..n).filter(|_| spin.round(rip)).count();
        assert_eq!(given(&mut spin, 0x1000, 63), 0);
        assert_eq!(given(&mut spin, 0x2000, 63), 0, "another loop");
        assert_eq!(given(&mut spin, 0x2000, 1), 1);
        assert_eq!(given(&mut spin, 0x2000, 640), 10);
    }
}
