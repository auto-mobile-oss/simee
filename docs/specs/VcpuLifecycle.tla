------------------------- MODULE VcpuLifecycle -------------------------
(* Starting, stopping and joining the vCPU threads of one machine.

   Models crates/emu-vmm: `Hypervisor::start_vcpus` (hv/kvm.rs, hv/hvf.rs, hv/whpx.rs: one
   thread per vCPU, spawned in turn, an early `?` on a failed spawn), `Cpus::request_stop`,
   `Cpus::is_stopping` and `ForceExit::force_exit_all` (vcpu.rs; kvm.rs's `vcpu-kick` helper),
   and `boot_and_run`'s teardown (machine.rs: `wait_for_stop`, then `request_stop`, then a join
   of every handle). Configs and how to run: docs/specs/README.md.

   A vCPU thread loops: check `stopping` (host), enter the guest, come back on a guest exit
   or a kick. A guest exit is the guest's choice, so nothing forces one: a vCPU may sit in the
   guest for good unless it is kicked. A kick reaches only a vCPU that is in the guest; one
   aimed at a thread between its check and its entry is lost (the host-side race of a
   signal-based kick, as on KVM).

   Switches seed the design questions:
   - CleanupOnSpawnFail: when spawning vCPU k fails after k-1 started, does the start path
     request a stop and join the threads it started? (The code returns the error with `?` and
     drops their JoinHandles.)
   - KickRepeat: does `force_exit_all` keep kicking until no vCPU runs (kvm.rs's helper
     thread), or kick once?  *)
EXTENDS Naturals, FiniteSets

CONSTANTS NCpu, CleanupOnSpawnFail, KickRepeat

Cpus == 1..NCpu

VARIABLES th,        \* thread of each vCPU: none, host, entering, guest, exited, joined
          stopping,  \* Cpus::stopping
          mpc,       \* the starting thread: start, wait, join, done, failed
          spawned,   \* vCPU threads spawned so far
          ext,       \* a stop was requested from outside (the stop flag, a signal)
          kicker     \* the kick helper: idle, running

vars == <<th, stopping, mpc, spawned, ext, kicker>>

Finished == mpc \in {"done", "failed"}

Init == /\ th = [i \in Cpus |-> "none"]
        /\ stopping = FALSE
        /\ mpc = "start"
        /\ spawned = 0
        /\ ext = FALSE
        /\ kicker = "idle"

\* A kick: every vCPU in the guest comes back to the host.
KickGuests(t) == [i \in Cpus |-> IF t[i] = "guest" THEN "host" ELSE t[i]]

\* Cpus::request_stop: set the flag, then force_exit_all (one kick now; a helper if KickRepeat).
Stop(t) == /\ stopping' = TRUE
           /\ kicker' = IF KickRepeat THEN "running" ELSE kicker
           /\ th' = KickGuests(t)

\* ---- the thread that starts the machine (boot_and_run) ----
SpawnOk == /\ mpc = "start" /\ spawned < NCpu
           /\ th' = [th EXCEPT ![spawned + 1] = "host"]
           /\ spawned' = spawned + 1
           /\ UNCHANGED <<stopping, mpc, ext, kicker>>

\* thread::Builder::spawn fails (out of threads): the start path returns the error.
SpawnFail == /\ mpc = "start" /\ spawned < NCpu
             /\ IF CleanupOnSpawnFail
                THEN /\ Stop(th) /\ mpc' = "join"
                ELSE /\ mpc' = "failed" /\ UNCHANGED <<th, stopping, kicker>>
             /\ UNCHANGED <<spawned, ext>>

Started == /\ mpc = "start" /\ spawned = NCpu
           /\ mpc' = "wait" /\ UNCHANGED <<th, stopping, spawned, ext, kicker>>

\* wait_for_stop returns on a stop request or on a vCPU's request_stop, then teardown asks again.
BeginTeardown == /\ mpc = "wait" /\ (stopping \/ ext)
                 /\ Stop(th) /\ mpc' = "join" /\ UNCHANGED <<spawned, ext>>

\* JoinHandle::join, in order; blocks until that thread has exited.
Join == /\ mpc = "join"
        /\ \E i \in 1..spawned :
             /\ \A j \in 1..(i - 1) : th[j] = "joined"
             /\ th[i] = "exited"
             /\ th' = [th EXCEPT ![i] = "joined"]
        /\ UNCHANGED <<stopping, mpc, spawned, ext, kicker>>

Joined == /\ mpc = "join" /\ \A i \in 1..spawned : th[i] = "joined"
          /\ mpc' = "done" /\ UNCHANGED <<th, stopping, spawned, ext, kicker>>

\* ---- the outside world ----
ExtStop == /\ ~ext /\ ext' = TRUE /\ UNCHANGED <<th, stopping, mpc, spawned, kicker>>

\* ---- a vCPU thread (hv.run) ----
Check(i) == /\ th[i] = "host"
            /\ th' = [th EXCEPT ![i] = IF stopping THEN "exited" ELSE "entering"]
            /\ UNCHANGED <<stopping, mpc, spawned, ext, kicker>>

Enter(i) == /\ th[i] = "entering" /\ th' = [th EXCEPT ![i] = "guest"]
            /\ UNCHANGED <<stopping, mpc, spawned, ext, kicker>>

\* The guest exits on its own (an MMIO access, an interrupt) and the thread loops.
GuestExit(i) == /\ th[i] = "guest" /\ th' = [th EXCEPT ![i] = "host"]
                /\ UNCHANGED <<stopping, mpc, spawned, ext, kicker>>

\* A fault or a PSCI system event: request_stop, then the thread returns.
GuestFault(i) == /\ th[i] = "guest"
                 /\ Stop([th EXCEPT ![i] = "exited"])
                 /\ UNCHANGED <<mpc, spawned, ext>>

\* The helper: kick again while a vCPU is running (kvm.rs `vcpu-kick`).
KickStep == /\ kicker = "running"
            /\ th' = KickGuests(th)
            /\ kicker' = IF \E i \in Cpus : th[i] \in {"host", "entering", "guest"} THEN "running" ELSE "idle"
            /\ UNCHANGED <<stopping, mpc, spawned, ext>>

Next == \/ SpawnOk \/ SpawnFail \/ Started \/ BeginTeardown \/ Join \/ Joined \/ ExtStop \/ KickStep
        \/ \E i \in Cpus : Check(i) \/ Enter(i) \/ GuestExit(i) \/ GuestFault(i)

\* Fair: the starting thread, the vCPU threads' host-side steps and the helper. Not fair: the
\* guest (it may never exit), the outside stop, a spawn failure.
Fairness == /\ WF_vars(SpawnOk) /\ WF_vars(Started) /\ WF_vars(BeginTeardown)
            /\ WF_vars(Join) /\ WF_vars(Joined) /\ WF_vars(KickStep)
            /\ \A i \in Cpus : WF_vars(Check(i)) /\ WF_vars(Enter(i))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK == /\ th \in [Cpus -> {"none", "host", "entering", "guest", "exited", "joined"}]
          /\ stopping \in BOOLEAN /\ ext \in BOOLEAN
          /\ mpc \in {"start", "wait", "join", "done", "failed"}
          /\ spawned \in 0..NCpu /\ kicker \in {"idle", "running"}

\* Every started thread is joined on every exit path: when the starter is finished (returned
\* Ok or Err), no vCPU thread is left running or unjoined.
AllJoined == Finished => \A i \in Cpus : th[i] \in {"none", "joined"}

\* A stop, once requested, ends: the starter finishes even with a vCPU blocked in the guest.
StopTerminates == (stopping \/ ext) ~> Finished
=============================================================================
