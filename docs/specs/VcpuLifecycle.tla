------------------------- MODULE VcpuLifecycle -------------------------
(* Starting, stopping and joining the vCPU threads of one machine.

   Models crates/emu-vmm: `vcpu::spawn_vcpus` (one thread per vCPU, spawned in turn, under every
   backend's `start_vcpus`), `Cpus::request_stop`, `Cpus::is_stopping` and each backend's
   `ForceExit::force_exit_all`, and `machine.rs`'s teardown (`wait_for_stop`, `request_stop`, a
   join of every handle). Configs and how to run: docs/specs/README.md.

   A vCPU thread registers (from then on a kick reaches it), then loops: check `stopping`, enter
   the guest, come back on a guest exit or a kick. A guest exit is the guest's choice, so nothing
   forces one: a vCPU may sit in the guest for good unless it is kicked.

   Switches seed the design questions:
   - CleanupOnSpawnFail: when spawning vCPU k fails after k-1 started, does the start path request
     a stop and join those (`spawn_vcpus`), or drop their handles (the code before #3857)?
   - Kick: what a kick does to a vCPU that is on its way into the guest.
       "sticky"  the next entry returns at once: KVM's `immediate_exit`, `hv_vcpus_exit`
       "repeat"  it is lost, and a helper kicks until no thread runs: WHPX's `vcpu-cancel`
       "once"    it is lost and nobody repeats it
   - RegisterFirst: does a thread check `stopping` after it registers (what `Kicks::register`
     asks for), or only before?  *)
EXTENDS Naturals, FiniteSets

CONSTANTS NCpu, CleanupOnSpawnFail, Kick, RegisterFirst

Cpus == 1..NCpu

VARIABLES th,        \* thread of each vCPU: none, starting, checked, host, entering, guest, exited, joined
          pend,      \* a kick waits for this vCPU's next entry
          stopping,  \* Cpus::stopping
          mpc,       \* the starting thread: start, wait, join, done, failed
          spawned,   \* vCPU threads spawned so far
          ext,       \* a stop was requested from outside (the stop flag, a signal)
          kicker     \* the kick helper: idle, running

vars == <<th, pend, stopping, mpc, spawned, ext, kicker>>

Finished == mpc \in {"done", "failed"}

Init == /\ th = [i \in Cpus |-> "none"]
        /\ pend = [i \in Cpus |-> FALSE]
        /\ stopping = FALSE
        /\ mpc = "start"
        /\ spawned = 0
        /\ ext = FALSE
        /\ kicker = "idle"

\* A kick reaches the registered threads: one in the guest comes back to the host, one outside
\* keeps it for its next entry when kicks are sticky.
KickAll(t) == /\ th' = [i \in Cpus |-> IF t[i] = "guest" THEN "host" ELSE t[i]]
              /\ pend' = [i \in Cpus |-> pend[i] \/ (Kick = "sticky" /\ t[i] \in {"host", "entering"})]

\* Cpus::request_stop: set the flag, then force_exit_all.
Stop(t) == /\ stopping' = TRUE
           /\ kicker' = IF Kick = "repeat" THEN "running" ELSE kicker
           /\ KickAll(t)

\* ---- the thread that starts the machine ----
SpawnOk == /\ mpc = "start" /\ spawned < NCpu
           /\ th' = [th EXCEPT ![spawned + 1] = "starting"]
           /\ spawned' = spawned + 1
           /\ UNCHANGED <<pend, stopping, mpc, ext, kicker>>

\* thread::Builder::spawn fails (out of threads): the start path returns the error.
SpawnFail == /\ mpc = "start" /\ spawned < NCpu
             /\ IF CleanupOnSpawnFail
                THEN Stop(th) /\ mpc' = "join"
                ELSE mpc' = "failed" /\ UNCHANGED <<th, pend, stopping, kicker>>
             /\ UNCHANGED <<spawned, ext>>

Started == /\ mpc = "start" /\ spawned = NCpu
           /\ mpc' = "wait" /\ UNCHANGED <<th, pend, stopping, spawned, ext, kicker>>

\* wait_for_stop returns on a stop request or on a vCPU's request_stop, then teardown asks again.
BeginTeardown == /\ mpc = "wait" /\ (stopping \/ ext)
                 /\ Stop(th) /\ mpc' = "join" /\ UNCHANGED <<spawned, ext>>

\* JoinHandle::join, in order; blocks until that thread has exited.
Join == /\ mpc = "join"
        /\ \E i \in 1..spawned :
             /\ \A j \in 1..(i - 1) : th[j] = "joined"
             /\ th[i] = "exited"
             /\ th' = [th EXCEPT ![i] = "joined"]
        /\ UNCHANGED <<pend, stopping, mpc, spawned, ext, kicker>>

Joined == /\ mpc = "join" /\ \A i \in 1..spawned : th[i] = "joined"
          /\ mpc' = "done" /\ UNCHANGED <<th, pend, stopping, spawned, ext, kicker>>

\* ---- the outside world ----
ExtStop == /\ ~ext /\ ext' = TRUE /\ UNCHANGED <<th, pend, stopping, mpc, spawned, kicker>>

\* ---- a vCPU thread ----
Becomes(i, state) == /\ th' = [th EXCEPT ![i] = state]
                     /\ UNCHANGED <<stopping, mpc, spawned, ext, kicker>>

Register(i) == /\ th[i] = "starting" /\ RegisterFirst
               /\ Becomes(i, "host") /\ UNCHANGED pend

\* The order RegisterFirst = FALSE seeds: check, register, enter.
CheckEarly(i) == /\ th[i] = "starting" /\ ~RegisterFirst
                 /\ Becomes(i, IF stopping THEN "exited" ELSE "checked") /\ UNCHANGED pend

RegisterLate(i) == /\ th[i] = "checked" /\ Becomes(i, "entering") /\ UNCHANGED pend

Check(i) == /\ th[i] = "host"
            /\ Becomes(i, IF stopping THEN "exited" ELSE "entering") /\ UNCHANGED pend

\* A kick that waited makes the entry return, and is answered.
Enter(i) == /\ th[i] = "entering"
            /\ Becomes(i, IF pend[i] THEN "host" ELSE "guest")
            /\ pend' = [pend EXCEPT ![i] = FALSE]

\* The guest exits on its own (an MMIO access, an interrupt) and the thread loops.
GuestExit(i) == /\ th[i] = "guest" /\ Becomes(i, "host") /\ UNCHANGED pend

\* A fault, a power-off or a reset: request_stop, then the thread returns.
GuestStop(i) == /\ th[i] = "guest"
                /\ Stop([th EXCEPT ![i] = "exited"])
                /\ UNCHANGED <<mpc, spawned, ext>>

\* The helper: kick again while a vCPU thread runs.
KickStep == /\ kicker = "running"
            /\ KickAll(th)
            /\ kicker' = IF \A i \in Cpus : th[i] \in {"none", "exited", "joined"} THEN "idle" ELSE "running"
            /\ UNCHANGED <<stopping, mpc, spawned, ext>>

Next == \/ SpawnOk \/ SpawnFail \/ Started \/ BeginTeardown \/ Join \/ Joined \/ ExtStop \/ KickStep
        \/ \E i \in Cpus : \/ Register(i) \/ CheckEarly(i) \/ RegisterLate(i)
                           \/ Check(i) \/ Enter(i) \/ GuestExit(i) \/ GuestStop(i)

\* Fair: the starting thread, the vCPU threads' host-side steps and the helper. Not fair: the
\* guest (it may never exit), the outside stop, a spawn failure.
Fairness == /\ WF_vars(SpawnOk) /\ WF_vars(Started) /\ WF_vars(BeginTeardown)
            /\ WF_vars(Join) /\ WF_vars(Joined) /\ WF_vars(KickStep)
            /\ \A i \in Cpus : /\ WF_vars(Register(i)) /\ WF_vars(CheckEarly(i)) /\ WF_vars(RegisterLate(i))
                               /\ WF_vars(Check(i)) /\ WF_vars(Enter(i))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK == /\ th \in [Cpus -> {"none", "starting", "checked", "host", "entering", "guest", "exited", "joined"}]
          /\ pend \in [Cpus -> BOOLEAN]
          /\ stopping \in BOOLEAN /\ ext \in BOOLEAN
          /\ mpc \in {"start", "wait", "join", "done", "failed"}
          /\ spawned \in 0..NCpu /\ kicker \in {"idle", "running"}

\* Every started thread is joined on every exit path: when the starter is finished (returned
\* Ok or Err), no vCPU thread is left running or unjoined.
AllJoined == Finished => \A i \in Cpus : th[i] \in {"none", "joined"}

\* A stop, once requested, ends: the starter finishes even with a vCPU blocked in the guest.
StopTerminates == (stopping \/ ext) ~> Finished
=============================================================================
