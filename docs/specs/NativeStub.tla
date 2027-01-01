---------------------------- MODULE NativeStub ----------------------------
(* The events and requests between the supervisor and its stub processes, for native arm64 user code.

   Models crates/emu-arm64stub (`stub.rs`: `spawn`, `started`, `fork`, `wait`, `resume`, `kick`,
   the mapper requests and `Drop`; `asm.rs`: the stub's threads) and the run loop of
   crates/emu-vmm/src/hv/soft_arm/native_el0.rs, as docs/design/arm64-translator.md "The stub"
   describes them. Configs and how to run: docs/specs/README.md.

   What one thread's reports, takes and resumes may do is data in crates/emu-stubproto, proved in
   verify/. This model is about what that proof leaves out: the order of the calls and the other
   threads and processes.

   One supervisor thread makes every `ptrace` request of a stub, so it is in one call at a time
   (`op`). In the emulator each vCPU has stubs of its own and is such a thread; this is one of them,
   and the board's request is whatever another thread wants of it.
   Stub 1 is spawned; stub 2 is a fork of it. A thread of a stub runs its start-up code, says so in
   its mailbox and spins. The supervisor traces it, and from then on it runs guest code only between
   a resume and a stop that `waitpid` reports.

   Guest code can write its own process's mailboxes at any time. One value, "other", stands for any
   write: it reads as ready, names another thread, claims a stop and gives a wrong process ID, which
   is the most each reader of a word could be told.

   Kernel behavior taken as given: a signal sent to a thread in a `ptrace` stop stays pending and
   stops it again when it is continued (KickPends), a killed process's traced threads are reported to
   the tracer before the process is, and the acknowledgement `eventfd` adds up unread writes.

   Switches, each the design's answer and the value that shows why:
   - TrustMailbox: does the supervisor take a stop from a mailbox word? (FALSE)
   - ResumeEarly: is a thread resumed before the other mailboxes are read? (FALSE)
   - KickPends, LookAgain: does a kick of a stopped thread wait for it, and does a wait that sees the
     board's request kick again? (TRUE, TRUE; either is enough)
   - MayTimeOut: can a wait's time limit pass with the other side still alive?
   - EndOnTimeout: is a stub ended when a mapper request times out?
   - MayGiveUpFork: can `fork` return before the new process has said its process ID?  *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS NCpu,          \* vCPU threads in a stub
          MaxReq,        \* mapper requests to a stub, after its start
          Forks,         \* may stub 1 be forked?
          Pokes,         \* does the board ask for the vCPU back?
          Shoots,        \* do other vCPUs ask this one to serve invalidations while its thread runs?
          GuestWrites,   \* does guest code write mailboxes?
          GroupStops,    \* stops that are no event of the guest's
          MayDie,        \* can a stub process be killed from outside the protocol?
          MayTimeOut, EndOnTimeout, MayGiveUpFork,
          TrustMailbox, ResumeEarly, KickPends, LookAgain

ASSUME NCpu \in 1..3 /\ MaxReq \in Nat

Procs == {1, 2}
Cpus == 1..NCpu
Threads == Procs \X Cpus
NoThread == <<0, 0>>

\* The thread a written mailbox names.
Other(t) == <<t[1], (t[2] % NCpu) + 1>>

VARIABLES
  \* The stub processes.
  proc,     \* none, init (a fork before it says its ID), live, dead
  th,       \* none, init, named, spin, guest, trap (ptrace stop), gstop (group stop), dead
  kst,      \* what waitpid has for a thread and nobody took: none, stop, event, exit
  pend,     \* a kick waits for the thread to be continued
  slot,     \* a mailbox: empty, tid, ready, other
  pidw,     \* the word a forked stub writes its process ID in: empty, own, other
  mapper,   \* none, init, idle, busy, dead
  seen,     \* the request number the mapper is on
  done,     \* the last request number the mapper did
  req,      \* the request number on the request page
  ack,      \* unread acknowledgements: the request each answers, FailedFork for the forker's
  forkmsg,  \* a fork message waits on stub 1's socket
  \* The supervisor.
  op,       \* the call it is in: [k, p, i]
  handle,   \* what it holds of a stub: none, new, held, dropped
  traced, stopped, unread,   \* `Vcpu` in stub.rs
  tid,      \* the thread it took for vCPU i
  pidok,    \* the process ID it has for a stub: none, own, other
  stale,    \* a request was taken as done that was not
  \* The board.
  changed,  \* it wants the vCPU back
  poking,   \* it has set `changed` and not yet kicked
  running,  \* the thread the run loop told it of
  shot      \* other vCPUs broadcast invalidations: the wait is woken, the thread not signaled

procvars == <<proc, th, pend, slot, pidw, mapper, seen, done, forkmsg>>
supvars == <<handle, traced, stopped, unread, tid, pidok>>
board == <<changed, poking, running, shot>>
vars == <<proc, th, kst, pend, slot, pidw, mapper, seen, done, req, ack, forkmsg,
          op, handle, traced, stopped, unread, tid, pidok, stale, changed, poking, running, shot>>

FailedFork == MaxReq + 1

Call(k, p, i) == [k |-> k, p |-> p, i |-> i]
Idle == Call("idle", 0, 0)

Gone(p) == proc[p] \in {"none", "dead"}

Init ==
  /\ proc = [p \in Procs |-> "none"]
  /\ th = [t \in Threads |-> "none"]
  /\ kst = [t \in Threads |-> "none"]
  /\ pend = [t \in Threads |-> FALSE]
  /\ slot = [t \in Threads |-> "empty"]
  /\ pidw = "empty"
  /\ mapper = [p \in Procs |-> "none"]
  /\ seen = [p \in Procs |-> 0]
  /\ done = [p \in Procs |-> 0]
  /\ req = [p \in Procs |-> 0]
  /\ ack = [p \in Procs |-> <<>>]
  /\ forkmsg = FALSE
  /\ op = Idle
  /\ handle = [p \in Procs |-> "none"]
  /\ traced = [t \in Threads |-> FALSE]
  /\ stopped = [t \in Threads |-> FALSE]
  /\ unread = [t \in Threads |-> FALSE]
  /\ tid = [t \in Threads |-> NoThread]
  /\ pidok = [p \in Procs |-> "none"]
  /\ stale = FALSE
  /\ changed = FALSE
  /\ poking = FALSE
  /\ running = NoThread
  /\ shot = FALSE

\* ---- the kernel ----

\* A signal to a thread: it stops a running traced one; a stopped one keeps it, or (KickPends false,
\* which no kernel does) drops it.
Signaled(t) ==
  IF th[t] = "guest"
  THEN /\ th' = [th EXCEPT ![t] = "trap"]
       /\ kst' = [kst EXCEPT ![t] = "stop"]
       /\ pend' = pend
  ELSE /\ th' = th
       /\ kst' = kst
       /\ pend' = IF KickPends /\ th[t] \in {"trap", "gstop"}
                  THEN [pend EXCEPT ![t] = TRUE] ELSE pend

\* PTRACE_CONT of a thread in a stop.
Continued(t) ==
  IF pend[t]
  THEN /\ th' = [th EXCEPT ![t] = "trap"]
       /\ kst' = [kst EXCEPT ![t] = "stop"]
       /\ pend' = [pend EXCEPT ![t] = FALSE]
  ELSE /\ th' = [th EXCEPT ![t] = "guest"]
       /\ kst' = [kst EXCEPT ![t] = "none"]
       /\ pend' = pend

\* SIGKILL: every thread ends; a traced one is reported to the supervisor.
Killed(p) ==
  /\ proc' = [proc EXCEPT ![p] = "dead"]
  /\ th' = [t \in Threads |-> IF t[1] = p THEN "dead" ELSE th[t]]
  /\ kst' = [t \in Threads |-> IF t[1] = p THEN (IF traced[t] THEN "exit" ELSE "none") ELSE kst[t]]
  /\ pend' = [t \in Threads |-> t[1] # p /\ pend[t]]
  /\ mapper' = [mapper EXCEPT ![p] = "dead"]

Die(p) ==
  /\ MayDie /\ ~Gone(p)
  /\ Killed(p)
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

GroupStop(t) ==
  /\ GroupStops /\ th[t] = "guest" /\ traced[t]
  /\ th' = [th EXCEPT ![t] = "gstop"]
  /\ kst' = [kst EXCEPT ![t] = "event"]
  /\ UNCHANGED <<proc, pend, slot, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* ---- the stub's start-up code ----

\* `gettid`, stored in the mailbox before the filter.
SayTid(t) ==
  /\ th[t] = "init"
  /\ th' = [th EXCEPT ![t] = "named"]
  /\ slot' = [slot EXCEPT ![t] = "tid"]
  /\ UNCHANGED <<proc, kst, pend, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* The filter, then READY, then the loop.
SayReady(t) ==
  /\ th[t] = "named"
  /\ th' = [th EXCEPT ![t] = "spin"]
  /\ slot' = [slot EXCEPT ![t] = "ready"]
  /\ UNCHANGED <<proc, kst, pend, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

MapperStarts(p) ==
  /\ mapper[p] = "init"
  /\ mapper' = [mapper EXCEPT ![p] = "idle"]
  /\ ack' = [ack EXCEPT ![p] = Append(@, 0)]
  /\ UNCHANGED <<proc, th, kst, pend, slot, pidw, seen, done, req, forkmsg, op, supvars, stale, board>>

MapperTakes(p) ==
  /\ mapper[p] = "idle" /\ req[p] # seen[p]
  /\ mapper' = [mapper EXCEPT ![p] = "busy"]
  /\ seen' = [seen EXCEPT ![p] = req[p]]
  /\ UNCHANGED <<proc, th, kst, pend, slot, pidw, done, req, ack, forkmsg, op, supvars, stale, board>>

MapperDoes(p) ==
  /\ mapper[p] = "busy"
  /\ mapper' = [mapper EXCEPT ![p] = "idle"]
  /\ done' = [done EXCEPT ![p] = seen[p]]
  /\ ack' = [ack EXCEPT ![p] = Append(@, seen[p])]
  /\ UNCHANGED <<proc, th, kst, pend, slot, pidw, seen, req, forkmsg, op, supvars, stale, board>>

\* The forker takes the message and clones, or says that it couldn't.
ForkerClones ==
  /\ forkmsg /\ proc[1] = "live" /\ proc[2] = "none"
  /\ forkmsg' = FALSE
  /\ \/ proc' = [proc EXCEPT ![2] = "init"] /\ ack' = ack
     \/ ack' = [ack EXCEPT ![2] = Append(@, FailedFork)] /\ proc' = proc
  /\ UNCHANGED <<th, kst, pend, slot, pidw, mapper, seen, done, req, op, supvars, stale, board>>

\* The new process writes its ID before it has any other thread.
ChildSaysPid ==
  /\ proc[2] = "init"
  /\ proc' = [proc EXCEPT ![2] = "live"]
  /\ pidw' = "own"
  /\ th' = [t \in Threads |-> IF t[1] = 2 THEN "init" ELSE th[t]]
  /\ mapper' = [mapper EXCEPT ![2] = "init"]
  /\ UNCHANGED <<kst, pend, slot, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* ---- guest code ----

\* A system call or a fault: only the kernel makes a stop.
GuestEvent(t) ==
  /\ th[t] = "guest"
  /\ th' = [th EXCEPT ![t] = "trap"]
  /\ kst' = [kst EXCEPT ![t] = "stop"]
  /\ UNCHANGED <<proc, pend, slot, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* A store to any mailbox of its own process, or to the process ID word.
GuestWrite(t) ==
  /\ GuestWrites /\ th[t] = "guest"
  /\ \/ \E u \in Threads : /\ u[1] = t[1]
                           /\ slot[u] # "other"
                           /\ slot' = [slot EXCEPT ![u] = "other"]
                           /\ pidw' = pidw
     \/ t[1] = 2 /\ pidw # "other" /\ pidw' = "other" /\ slot' = slot
  /\ UNCHANGED <<proc, th, kst, pend, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* ---- the supervisor: what every call does ----

\* `waitpid` with WNOHANG for a traced thread, from `wait` and `alive`.
Poll(t) ==
  /\ op # Idle /\ traced[t] /\ kst[t] # "none"
  /\ ~(op.k = "stopwait" /\ t = tid[<<op.p, op.i>>])
  /\ CASE kst[t] = "exit" ->
            /\ traced' = [traced EXCEPT ![t] = FALSE]
            /\ stopped' = [stopped EXCEPT ![t] = FALSE]
            /\ unread' = [unread EXCEPT ![t] = FALSE]
            /\ kst' = [kst EXCEPT ![t] = "none"]
            /\ UNCHANGED <<th, pend>>
       [] kst[t] = "stop" ->
            /\ stopped' = [stopped EXCEPT ![t] = TRUE]
            /\ unread' = [unread EXCEPT ![t] = TRUE]
            /\ kst' = [kst EXCEPT ![t] = "none"]
            /\ UNCHANGED <<th, pend, traced>>
       [] kst[t] = "event" ->
            /\ Continued(t)
            /\ UNCHANGED <<traced, stopped, unread>>
  /\ UNCHANGED <<proc, slot, pidw, mapper, seen, done, req, ack, forkmsg, op, handle, tid, pidok, stale, board>>

\* A call gives up on stub p and drops it: SIGKILL, if the process ID is known.
Drop(p) ==
  /\ handle' = handle
  /\ op' = Call("drop", p, 0)
  /\ IF pidok[p] = "own" /\ ~Gone(p)
     THEN Killed(p)
     ELSE UNCHANGED <<proc, th, kst, pend, mapper>>

\* Once every traced thread has been waited for, the process is reaped.
Dropped ==
  /\ op.k = "drop"
  /\ \A i \in Cpus : ~traced[<<op.p, i>>]
  /\ pidok[op.p] = "own" => proc[op.p] = "dead"
  /\ handle' = [handle EXCEPT ![op.p] = "dropped"]
  /\ op' = Idle
  /\ UNCHANGED <<procvars, kst, req, ack, traced, stopped, unread, tid, pidok, stale, board>>

Waiting == op.k \in {"ack", "ready", "stopwait", "map"}

\* `alive` found the stub dead, after it took what the kernel had of its threads.
FoundDead ==
  /\ Waiting \/ op.k = "wait"
  /\ proc[op.p] = "dead"
  /\ \A i \in Cpus : ~traced[<<op.p, i>>]
  /\ Drop(op.p)
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, traced, stopped, unread, tid, pidok, stale, board>>

\* A time limit of `spawn`'s or `started`'s.
StartTimesOut ==
  /\ MayTimeOut /\ op.k \in {"ack", "ready", "stopwait"}
  /\ Drop(op.p)
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, traced, stopped, unread, tid, pidok, stale, board>>

\* ---- the supervisor: spawn and started ----

Spawn ==
  /\ op = Idle /\ handle[1] = "none"
  /\ handle' = [handle EXCEPT ![1] = "new"]
  /\ proc' = [proc EXCEPT ![1] = "live"]
  /\ th' = [t \in Threads |-> IF t[1] = 1 THEN "init" ELSE th[t]]
  /\ mapper' = [mapper EXCEPT ![1] = "init"]
  /\ pidok' = [pidok EXCEPT ![1] = "own"]
  /\ op' = Call("ack", 1, 0)
  /\ UNCHANGED <<kst, pend, slot, pidw, seen, done, req, ack, forkmsg, traced, stopped, unread, tid, stale, board>>

\* `acked` in `spawn`: the mapper is up.
StartAcked ==
  /\ op.k = "ack" /\ ack[op.p] # <<>>
  /\ ack' = [ack EXCEPT ![op.p] = <<>>]
  /\ op' = Call("ready", op.p, 1)
  /\ UNCHANGED <<procvars, kst, req, supvars, stale, board>>

\* READY seen: read TID, seize and interrupt. A thread that is already traced can't be seized.
Seize ==
  /\ op.k = "ready"
  /\ LET v == <<op.p, op.i>>
         u == IF slot[v] = "other" THEN Other(v) ELSE v IN
     /\ slot[v] \in {"ready", "other"}
     /\ IF traced[u] \/ th[u] \in {"none", "dead"}
        THEN /\ Drop(op.p)
             /\ UNCHANGED <<traced, stopped, unread, tid>>
        ELSE /\ tid' = [tid EXCEPT ![v] = u]
             /\ traced' = [traced EXCEPT ![u] = TRUE]
             /\ stopped' = [stopped EXCEPT ![u] = FALSE]
             /\ unread' = [unread EXCEPT ![u] = FALSE]
             /\ th' = [th EXCEPT ![u] = "trap"]
             /\ kst' = [kst EXCEPT ![u] = "stop"]
             /\ op' = Call("stopwait", op.p, op.i)
             /\ UNCHANGED <<proc, pend, mapper, handle>>
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, pidok, stale, board>>

\* The first stop, waited for by its thread ID.
FirstStop ==
  /\ op.k = "stopwait"
  /\ LET p == op.p
         u == tid[<<op.p, op.i>>] IN
     /\ kst[u] # "none"
     /\ IF kst[u] = "exit"
        THEN /\ traced' = [traced EXCEPT ![u] = FALSE]
             /\ kst' = [kst EXCEPT ![u] = "none"]
             /\ op' = Call("drop", p, 0)
             /\ UNCHANGED <<proc, th, pend, mapper, stopped, handle>>
        ELSE /\ IF ResumeEarly
                THEN Continued(u) /\ stopped' = stopped
                ELSE /\ stopped' = [stopped EXCEPT ![u] = TRUE]
                     /\ kst' = [kst EXCEPT ![u] = "none"]
                     /\ UNCHANGED <<th, pend>>
             /\ IF op.i < NCpu
                THEN /\ op' = Call("ready", p, op.i + 1)
                     /\ handle' = handle
                ELSE /\ op' = Idle
                     /\ handle' = [handle EXCEPT ![p] = "held"]
             /\ UNCHANGED <<proc, mapper, traced>>
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, unread, tid, pidok, stale, board>>

\* ---- the supervisor: fork ----

Fork ==
  /\ Forks /\ op = Idle /\ handle[1] = "held" /\ handle[2] = "none"
  /\ handle' = [handle EXCEPT ![2] = "new"]
  /\ forkmsg' = TRUE
  /\ op' = Call("forkwait", 2, 0)
  /\ UNCHANGED <<proc, th, kst, pend, slot, pidw, mapper, seen, done, req, ack,
                 traced, stopped, unread, tid, pidok, stale, board>>

ForkAnswered ==
  /\ op.k = "forkwait" /\ ack[2] # <<>>
  /\ ack' = [ack EXCEPT ![2] = <<>>]
  /\ IF Head(ack[2]) = FailedFork
     THEN /\ op' = Call("drop", 2, 0)
          /\ pidok' = pidok
     ELSE \* The ID word is read after the acknowledgement. Zero is refused; any other is taken.
          /\ IF pidw = "empty"
             THEN pidok' = pidok /\ op' = Call("drop", 2, 0)
             ELSE /\ pidok' = [pidok EXCEPT ![2] = pidw]
                  /\ op' = Call("ready", 2, 1)
  /\ UNCHANGED <<procvars, kst, req, handle, traced, stopped, unread, tid, stale, board>>

\* The socket hangs up: no process that could answer is left, and none will be.
ForkHangsUp ==
  /\ op.k = "forkwait" /\ ack[2] = <<>>
  /\ proc[2] = "dead" \/ (proc[1] = "dead" /\ proc[2] = "none")
  /\ op' = Call("drop", 2, 0)
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, board>>

\* The time limit, or the parent found dead, while the new process may still be starting.
ForkGivenUp ==
  /\ MayGiveUpFork /\ op.k = "forkwait"
  /\ MayTimeOut \/ proc[1] = "dead"
  /\ op' = Call("drop", 2, 0)
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, board>>

\* ---- the supervisor: mapper requests ----

Request(p) ==
  /\ op = Idle /\ handle[p] = "held" /\ req[p] < MaxReq
  /\ req' = [req EXCEPT ![p] = @ + 1]
  /\ op' = Call("map", p, 0)
  /\ UNCHANGED <<procvars, kst, ack, supvars, stale, board>>

\* `acked`: one read takes all that was written. More than one write reads as a refusal.
Answered ==
  /\ op.k = "map" /\ ack[op.p] # <<>>
  /\ ack' = [ack EXCEPT ![op.p] = <<>>]
  /\ IF Len(ack[op.p]) = 1
     THEN /\ stale' = (stale \/ done[op.p] # req[op.p])
          /\ op' = Idle
          /\ UNCHANGED <<proc, th, kst, pend, mapper, handle>>
     ELSE /\ Drop(op.p)
          /\ stale' = stale
  /\ UNCHANGED <<slot, pidw, seen, done, req, forkmsg, traced, stopped, unread, tid, pidok, board>>

RequestTimesOut ==
  /\ MayTimeOut /\ op.k = "map"
  /\ IF EndOnTimeout
     THEN Drop(op.p)
     ELSE op' = Idle /\ UNCHANGED <<proc, th, kst, pend, mapper, handle>>
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, traced, stopped, unread, tid, pidok, stale, board>>

\* ---- the supervisor: the run loop ----

\* The caller picks a stopped vCPU; the loop tells the board its thread.
Enter(t) ==
  /\ op = Idle /\ handle[t[1]] = "held"
  /\ LET u == tid[t] IN u # NoThread /\ stopped[u] /\ ~unread[u]
  /\ running' = tid[t]
  /\ op' = Call("enter", t[1], t[2])
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, changed, poking, shot>>

\* The look at `changed`, then `resume`. A thread that can't be resumed ends the stub.
Resume ==
  /\ op.k = "enter"
  /\ LET u == tid[<<op.p, op.i>>] IN
     IF changed
     THEN /\ changed' = FALSE
          /\ running' = NoThread
          /\ shot' = FALSE
          /\ op' = Idle
          /\ UNCHANGED <<proc, th, kst, pend, mapper, handle, stopped>>
     ELSE /\ UNCHANGED <<changed, running>>
          /\ shot' = FALSE
          /\ IF stopped[u] /\ ~unread[u] /\ th[u] = "trap"
             THEN /\ Continued(u)
                  /\ stopped' = [stopped EXCEPT ![u] = FALSE]
                  /\ op' = Call("wait", op.p, op.i)
                  /\ UNCHANGED <<proc, mapper, handle>>
             ELSE /\ Drop(op.p)
                  /\ stopped' = stopped
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, traced, unread, tid, pidok, stale, poking>>

\* An event: the stop is taken. A mailbox that is believed is the variant of TrustMailbox.
Event ==
  /\ op.k = "wait"
  /\ LET v == <<op.p, op.i>>
         u == tid[<<op.p, op.i>>] IN
     \/ /\ unread[u]
        /\ unread' = [unread EXCEPT ![u] = FALSE]
        /\ stopped' = stopped
     \/ /\ TrustMailbox /\ slot[v] = "other" /\ traced[u] /\ ~stopped[u]
        /\ stopped' = [stopped EXCEPT ![u] = TRUE]
        /\ unread' = unread
  /\ op' = Idle
  /\ running' = NoThread
  /\ UNCHANGED <<procvars, kst, req, ack, handle, traced, tid, pidok, stale, changed, poking, shot>>

\* The wait's time limit: the thread runs on, and the caller may wait for it again later. The run
\* loop returns to no one while the board asks for the vCPU: it kicks then (LookKick).
WaitTimesOut ==
  /\ op.k = "wait" /\ ~changed /\ ~unread[tid[<<op.p, op.i>>]]
  /\ op' = Idle
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, board>>

WaitAgain(t) ==
  /\ op = Idle /\ handle[t[1]] = "held"
  /\ LET u == tid[t] IN u # NoThread /\ (~stopped[u] \/ unread[u])
  /\ running' = tid[t]
  /\ op' = Call("wait", t[1], t[2])
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, changed, poking, shot>>

\* The wait's periodic look: the board has something, so kick.
LookKick ==
  /\ LookAgain /\ op.k = "wait" /\ changed
  /\ Signaled(tid[<<op.p, op.i>>])
  /\ UNCHANGED <<proc, slot, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, board>>

\* ---- the supervisor: the caller's own drop ----

Release(p) ==
  /\ op = Idle /\ handle[p] = "held"
  /\ Drop(p)
  /\ UNCHANGED <<slot, pidw, seen, done, req, ack, forkmsg, traced, stopped, unread, tid, pidok, stale, board>>

\* ---- the board ----

PokeFlag ==
  /\ Pokes /\ ~poking /\ ~changed
  /\ changed' = TRUE
  /\ poking' = TRUE
  /\ UNCHANGED <<procvars, kst, req, ack, op, supvars, stale, running, shot>>

PokeKick ==
  /\ poking
  /\ poking' = FALSE
  /\ IF running = NoThread
     THEN UNCHANGED <<th, kst, pend>>
     ELSE Signaled(running)
  /\ UNCHANGED <<proc, slot, pidw, mapper, seen, done, req, ack, forkmsg, op, supvars, stale, changed, running, shot>>

\* Another vCPU broadcast invalidations. It sets `shot` and wakes the wait; it doesn't signal the thread.
Shoot ==
  /\ Shoots /\ ~shot
  /\ shot' = TRUE
  /\ UNCHANGED <<procvars, kst, req, ack, op, supvars, stale, changed, poking, running>>

\* The wait ends, the thread running on: the vCPU serves what was broadcast and waits again.
\* What this shows: a wait that a wake ends early leaves the calls around it as they were (the mapper requests a
\* serving makes can come between it and the next wait, `Request`), and no call is starved by a stream of wakes, each
\* of which the looks at the stub's threads and at whether it lives come before. What it does not show: the model has
\* no pages and no `DSB` answer, so that no mapping the guest dropped outlives the answer is not checked here (it rests
\* on the mapper's request having returned, and is tested natively: `tests/el0.rs`, `tests/wake.rs`); and it has no
\* lost wake, because a wake is not a state the next wait must see: the caller looks at `shot` itself before it waits
\* (`Native::waited`), so a wake that ended no wait is seen there, which is code, not part of this model. What can't be
\* made under a running thread stops it by the board's request.
WaitWoken ==
  /\ op.k = "wait" /\ shot
  \* The looks at the stub's threads and at whether it lives come first, as in `Stub::wait_woken`: a stop there is
  \* the answer, and a stub that died ends the call.
  /\ LET u == tid[<<op.p, op.i>>] IN ~unread[u] /\ ~(traced[u] /\ kst[u] # "none")
  /\ ~(proc[op.p] = "dead" /\ \A i \in Cpus : ~traced[<<op.p, i>>])
  /\ shot' = FALSE
  /\ op' = Idle
  /\ UNCHANGED <<procvars, kst, req, ack, supvars, stale, changed, poking, running>>

\* The board between entries.
Look ==
  /\ op = Idle /\ changed
  /\ changed' = FALSE
  /\ UNCHANGED <<procvars, kst, req, ack, op, supvars, stale, poking, running, shot>>

----------------------------------------------------------------------------

SupervisorStep ==
  \/ \E t \in Threads : Poll(t)
  \/ Dropped \/ FoundDead \/ StartAcked \/ Seize \/ FirstStop
  \/ ForkAnswered \/ ForkHangsUp \/ Answered \/ Resume \/ Event

Next ==
  \/ SupervisorStep
  \/ Spawn \/ Fork \/ StartTimesOut \/ ForkGivenUp \/ RequestTimesOut \/ LookKick
  \/ \E p \in Procs : \/ Request(p) \/ Release(p) \/ Die(p)
                      \/ MapperStarts(p) \/ MapperTakes(p) \/ MapperDoes(p)
  \/ WaitTimesOut \/ Shoot \/ WaitWoken
  \/ \E t \in Threads : \/ Enter(t) \/ WaitAgain(t) \/ SayTid(t) \/ SayReady(t)
                        \/ GuestEvent(t) \/ GuestWrite(t) \/ GroupStop(t)
  \/ ForkerClones \/ ChildSaysPid \/ PokeFlag \/ PokeKick \/ Look

\* Fair: every step of the supervisor and of the stub's own code, and the board's. Not fair: what the
\* caller chooses to do, guest code, group stops, deaths and time limits (a wait's own included, so
\* that BoardIsHeard doesn't lean on the caller giving up). The periodic look's is strong: it comes back
\* for as long as the board asks, so a thread that runs again and again is found running.
Fairness ==
  /\ \A t \in Threads : WF_vars(Poll(t)) /\ WF_vars(SayTid(t)) /\ WF_vars(SayReady(t))
  /\ WF_vars(Dropped) /\ WF_vars(FoundDead) /\ WF_vars(StartAcked) /\ WF_vars(Seize)
  /\ WF_vars(FirstStop) /\ WF_vars(ForkAnswered) /\ WF_vars(ForkHangsUp) /\ WF_vars(Answered)
  /\ WF_vars(Resume) /\ WF_vars(Event) /\ SF_vars(LookKick)
  /\ \A p \in Procs : WF_vars(MapperStarts(p)) /\ WF_vars(MapperTakes(p)) /\ WF_vars(MapperDoes(p))
  /\ WF_vars(ForkerClones) /\ WF_vars(ChildSaysPid) /\ WF_vars(PokeKick) /\ WF_vars(Look)

Spec == Init /\ [][Next]_vars /\ Fairness

----------------------------------------------------------------------------

TypeOK ==
  /\ proc \in [Procs -> {"none", "init", "live", "dead"}]
  /\ th \in [Threads -> {"none", "init", "named", "spin", "guest", "trap", "gstop", "dead"}]
  /\ kst \in [Threads -> {"none", "stop", "event", "exit"}]
  /\ pend \in [Threads -> BOOLEAN]
  /\ slot \in [Threads -> {"empty", "tid", "ready", "other"}]
  /\ pidw \in {"empty", "own", "other"}
  /\ mapper \in [Procs -> {"none", "init", "idle", "busy", "dead"}]
  /\ op.k \in {"idle", "ack", "ready", "stopwait", "forkwait", "map", "enter", "wait", "drop"}
  /\ handle \in [Procs -> {"none", "new", "held", "dropped"}]
  /\ traced \in [Threads -> BOOLEAN] /\ stopped \in [Threads -> BOOLEAN]
  /\ unread \in [Threads -> BOOLEAN]
  /\ tid \in [Threads -> Threads \cup {NoThread}]
  /\ \A p \in Procs : Len(ack[p]) <= MaxReq + 1

\* What the supervisor takes to be stopped is stopped (or has since been killed), whatever any
\* thread wrote to shared memory.
StoppedIsStopped == \A t \in Threads : stopped[t] => th[t] \in {"trap", "dead"}

\* Guest code runs only in a thread the supervisor traces and has resumed.
GuestIsTraced == \A t \in Threads : th[t] = "guest" => traced[t] /\ ~stopped[t]

\* The thread taken for a vCPU is that vCPU's.
TracesItsOwn == \A t \in Threads : tid[t] \in {NoThread, t}

\* A process ID the supervisor accepted is the new process's own.
PidIsOwn == \A p \in Procs : pidok[p] # "other"

\* A request taken as done was done.
DoneMeansDone == ~stale

\* Every call but a wait for guest code returns: start-up, a fork, a request and a drop.
CallsReturn ==
  (op.k \in {"ack", "ready", "stopwait", "forkwait", "map", "drop"})
    ~> (op.k \in {"idle", "enter", "wait"})

\* What the board asked for is looked at, though guest code may never stop by itself.
BoardIsHeard == changed ~> ~changed

\* A stub the supervisor dropped ends, and stays so.
NoneLeft == \A p \in Procs : <>[](handle[p] = "dropped" => Gone(p))
=============================================================================
