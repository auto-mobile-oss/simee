# Verification

What is checked beyond unit tests, and where. A formal model states a property once; a check on
the code (a concurrency test, a proptest) holds the code to it.

## TLA+ specs

Checked with TLC by `scripts/check-specs.sh`. Details, bounds, switches and each seeded gap:
[docs/specs/README.md](specs/README.md). They model the design, not the code.

| Spec | Models | Properties | Code |
| --- | --- | --- | --- |
| `BrokerLease` | a device's lease, lock and journaled writes | `RevertComplete`, `NoForeignWrite`, `NoRevive`, `EventuallyReleased` | session broker design (#2461, #2462) |
| `VcpuLifecycle` | vCPU start, stop, cancel and join | `AllJoined`, `StopTerminates` | `crates/emu-vmm`: `hv/*.rs` `start_vcpus`, `vcpu.rs`, `machine.rs` (#2286) |
| `ObserveDiff` | the observe/watch diff protocol | `ClientCorrect`, `Converges` | `crates/sim-a11y/src/wire.rs`, `crates/sim-api/src/observe` (#2286) |

A new spec adds a row here, a config table in its README section, and its configs to
`scripts/check-specs.sh`.
