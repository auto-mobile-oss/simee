---------------------------- MODULE BrokerLease ----------------------------
(* One device's lease, its device lock, journaled writes and the maintainer's
   release, as docs/design/session-broker.md describes them (#2461, #2462).
   Clients call (lock, gate check + intent, setter, record applied, unlock),
   acquire, force a takeover, crash (the kernel drops their lock; a
   connection lease's holder is gone). Expiry is an event. The maintainer
   claims a lapsed lease, reverts its journal under the device lock and frees
   it; it can crash and resume. Two switches seed the design questions:
   AcquireTakesLock (does a plain device_lease wait for in-flight calls?) and
   RevertTakesLock (does the release's revert take the device lock?).

   Models docs/design/session-broker.md "Lease", "Lock order" and "Crash recovery"
   (code: sim_core::broker, #2461; sim-broker, #2462; neither is on main yet).
   Configs and how to run: docs/specs/README.md. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Clients, MaxCalls, MaxLeases, AcquireTakesLock, RevertTakesLock

NoOne == "none"
Maint == "maint"

VARIABLES lease,    \* [id, owner, st]; st \in {"free","held","lapsed","releasing"}
          nextId,   \* next lease id (0 = unleased)
          lock,     \* device lock holder
          pc,       \* client phase
          adm,      \* lease id a client's call was admitted under (0 = unleased)
          calls,    \* calls made per client (bound)
          dev,      \* effects on the device now: [lid, c, n, foreign]
          journal,  \* entries [lid, c, n, st]
          mpc,      \* maintainer phase
          released  \* lease ids that reached released

vars == <<lease, nextId, lock, pc, adm, calls, dev, journal, mpc, released>>

Init == /\ lease = [id |-> 0, owner |-> NoOne, st |-> "free"]
        /\ nextId = 1
        /\ lock = NoOne
        /\ pc = [c \in Clients |-> "idle"]
        /\ adm = [c \in Clients |-> 0]
        /\ calls = [c \in Clients |-> 0]
        /\ dev = {}
        /\ journal = {}
        /\ mpc = "idle"
        /\ released = {}

Pending(lid) == {e \in journal : e.lid = lid /\ e.st \in {"intent", "applied"}}

RevertEntry(e) ==
  /\ dev' = dev \ {x \in dev : x.lid = e.lid /\ x.c = e.c /\ x.n = e.n}
  /\ journal' = (journal \ {e}) \cup {[e EXCEPT !.st = "reverted"]}

\* ---- clients ----
Acquire(c) ==
  /\ pc[c] = "idle" /\ lease.st = "free" /\ nextId <= MaxLeases
  /\ AcquireTakesLock => lock = NoOne
  /\ lease' = [id |-> nextId, owner |-> c, st |-> "held"]
  /\ nextId' = nextId + 1
  /\ UNCHANGED <<lock, pc, adm, calls, dev, journal, mpc, released>>

\* force: under the device lock, revert the old holder's journal, then hand over
Force(c) ==
  /\ pc[c] = "idle" /\ lease.st = "held" /\ lease.owner /= c /\ nextId <= MaxLeases
  /\ lock = NoOne
  /\ LET old == lease.id IN
     /\ dev' = {x \in dev : x.lid /= old}
     /\ journal' = {IF e.lid = old /\ e.st \in {"intent","applied"} THEN [e EXCEPT !.st = "reverted"] ELSE e : e \in journal}
     /\ released' = released \cup {old}
  /\ lease' = [id |-> nextId, owner |-> c, st |-> "held"]
  /\ nextId' = nextId + 1
  /\ UNCHANGED <<lock, pc, adm, calls, mpc>>

Lock(c) ==
  /\ pc[c] = "idle" /\ calls[c] < MaxCalls /\ lock = NoOne
  /\ lock' = c /\ pc' = [pc EXCEPT ![c] = "locked"]
  /\ calls' = [calls EXCEPT ![c] = @ + 1]
  /\ UNCHANGED <<lease, nextId, adm, dev, journal, mpc, released>>

\* step 4: one transaction, the gate's check and the journal intent
Check(c) ==
  /\ pc[c] = "locked"
  /\ \/ /\ lease.st = "held" /\ lease.owner = c
        /\ adm' = [adm EXCEPT ![c] = lease.id]
        /\ journal' = journal \cup {[lid |-> lease.id, c |-> c, n |-> calls[c], st |-> "intent"]}
        /\ pc' = [pc EXCEPT ![c] = "checked"] /\ lock' = lock
     \/ /\ lease.st = "free"
        /\ adm' = [adm EXCEPT ![c] = 0] /\ journal' = journal
        /\ pc' = [pc EXCEPT ![c] = "checked"] /\ lock' = lock
     \/ /\ ~(lease.st = "free" \/ (lease.st = "held" /\ lease.owner = c))
        /\ pc' = [pc EXCEPT ![c] = "idle"] /\ lock' = NoOne
        /\ UNCHANGED <<adm, journal>>
  /\ UNCHANGED <<lease, nextId, calls, dev, mpc, released>>

\* step 5: the setter, no transaction open. `foreign`: an unjournaled write
\* landing on a device someone else now holds.
Setter(c) ==
  /\ pc[c] = "checked"
  /\ dev' = dev \cup {[lid |-> adm[c], c |-> c, n |-> calls[c],
                       foreign |-> (adm[c] = 0 /\ lease.st /= "free")]}
  /\ pc' = [pc EXCEPT ![c] = "written"]
  /\ UNCHANGED <<lease, nextId, lock, adm, calls, journal, mpc, released>>

\* step 6: record applied, unlock
Record(c) ==
  /\ pc[c] = "written"
  /\ journal' = {IF e.lid = adm[c] /\ e.c = c /\ e.n = calls[c] /\ e.st = "intent"
                 THEN [e EXCEPT !.st = "applied"] ELSE e : e \in journal}
  /\ pc' = [pc EXCEPT ![c] = "idle"] /\ lock' = NoOne
  /\ UNCHANGED <<lease, nextId, adm, calls, dev, mpc, released>>

\* the process dies anywhere: the kernel drops its lock; a connection lease's holder is gone
Crash(c) ==
  /\ pc[c] /= "idle" \/ (lease.owner = c /\ lease.st = "held")
  /\ pc' = [pc EXCEPT ![c] = "idle"]
  /\ lock' = IF lock = c THEN NoOne ELSE lock
  /\ lease' = IF lease.owner = c /\ lease.st = "held" THEN [lease EXCEPT !.st = "lapsed"] ELSE lease
  /\ UNCHANGED <<nextId, adm, calls, dev, journal, mpc, released>>

Expire ==
  /\ lease.st = "held"
  /\ lease' = [lease EXCEPT !.st = "lapsed"]
  /\ UNCHANGED <<nextId, lock, pc, adm, calls, dev, journal, mpc, released>>

\* ---- the maintainer ----
MClaim ==
  /\ mpc = "idle" /\ lease.st \in {"lapsed", "releasing"}   \* claim, or resume a dead claim
  /\ lease' = [lease EXCEPT !.st = "releasing"] /\ mpc' = "claimed"
  /\ UNCHANGED <<nextId, lock, pc, adm, calls, dev, journal, released>>

MLock ==
  /\ mpc = "claimed"
  /\ RevertTakesLock => lock = NoOne
  /\ lock' = IF RevertTakesLock THEN Maint ELSE lock
  /\ mpc' = "reverting"
  /\ UNCHANGED <<lease, nextId, pc, adm, calls, dev, journal, released>>

MRevert ==
  /\ mpc = "reverting"
  /\ \E e \in Pending(lease.id) : RevertEntry(e)
  /\ UNCHANGED <<lease, nextId, lock, pc, adm, calls, mpc, released>>

MDone ==
  /\ mpc = "reverting" /\ Pending(lease.id) = {}
  /\ released' = released \cup {lease.id}
  /\ lease' = [id |-> 0, owner |-> NoOne, st |-> "free"]
  /\ lock' = IF lock = Maint THEN NoOne ELSE lock
  /\ mpc' = "idle"
  /\ UNCHANGED <<nextId, pc, adm, calls, dev, journal>>

MCrash ==
  /\ mpc /= "idle"
  /\ mpc' = "idle" /\ lock' = IF lock = Maint THEN NoOne ELSE lock
  /\ UNCHANGED <<lease, nextId, pc, adm, calls, dev, journal, released>>

Next == \/ \E c \in Clients : Acquire(c) \/ Force(c) \/ Lock(c) \/ Check(c)
                              \/ Setter(c) \/ Record(c) \/ Crash(c)
        \/ Expire \/ MClaim \/ MLock \/ MRevert \/ MDone \/ MCrash

Progress == \/ \E c \in Clients : Check(c) \/ Setter(c) \/ Record(c)
            \/ MClaim \/ MLock \/ MRevert \/ MDone

Spec == Init /\ [][Next]_vars
FairSpec == /\ Spec
            /\ \A c \in Clients : WF_vars(Check(c)) /\ WF_vars(Setter(c)) /\ WF_vars(Record(c))
            /\ WF_vars(MClaim) /\ WF_vars(MLock) /\ WF_vars(MRevert) /\ WF_vars(MDone)

\* ---- properties ----
\* a released lease leaves none of its writes on the device
RevertComplete == \A e \in dev : e.lid \notin released
\* no unjournaled write lands on a device someone holds
NoForeignWrite == \A e \in dev : ~e.foreign
\* a lapsed lease is never revived
NoRevive == [][lease.st \in {"lapsed","releasing"} => lease'.st \in {"lapsed","releasing","free"}]_vars
\* every lapsed lease is eventually released
EventuallyReleased == (lease.st = "lapsed") ~> (lease.st = "free")
\* the same, if the maintainer stops crashing at some point
ReleasedIfMaintainerRecovers == (<>[][~MCrash]_vars) => EventuallyReleased
=============================================================================
