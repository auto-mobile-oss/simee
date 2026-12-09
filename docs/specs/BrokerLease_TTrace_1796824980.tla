---- MODULE BrokerLease_TTrace_1796824980 ----
EXTENDS BrokerLease, Sequences, TLCExt, BrokerLease_TEConstants, Toolbox, Naturals, TLC

_expression ==
    LET BrokerLease_TEExpression == INSTANCE BrokerLease_TEExpression
    IN BrokerLease_TEExpression!expression
----

_trace ==
    LET BrokerLease_TETrace == INSTANCE BrokerLease_TETrace
    IN BrokerLease_TETrace!trace
----

_prop ==
    ~(([]<>(
            mpc = ("idle")
            /\
            nextId = (2)
            /\
            journal = ({})
            /\
            pc = ((c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"))
            /\
            dev = ({[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]})
            /\
            calls = ((c1 :> 2 @@ c2 :> 1 @@ c3 :> 2))
            /\
            lock = ("none")
            /\
            adm = ((c1 :> 0 @@ c2 :> 0 @@ c3 :> 0))
            /\
            lease = ([id |-> 1, owner |-> c1, st |-> "releasing"])
            /\
            released = ({})
    ))/\([]<>(
            mpc = ("claimed")
            /\
            nextId = (2)
            /\
            journal = ({})
            /\
            pc = ((c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"))
            /\
            dev = ({[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]})
            /\
            calls = ((c1 :> 2 @@ c2 :> 1 @@ c3 :> 2))
            /\
            lock = ("none")
            /\
            adm = ((c1 :> 0 @@ c2 :> 0 @@ c3 :> 0))
            /\
            lease = ([id |-> 1, owner |-> c1, st |-> "releasing"])
            /\
            released = ({})
    )))
----

_init ==
    /\ mpc = _TETrace[1].mpc
    /\ dev = _TETrace[1].dev
    /\ lock = _TETrace[1].lock
    /\ journal = _TETrace[1].journal
    /\ calls = _TETrace[1].calls
    /\ pc = _TETrace[1].pc
    /\ nextId = _TETrace[1].nextId
    /\ adm = _TETrace[1].adm
    /\ lease = _TETrace[1].lease
    /\ released = _TETrace[1].released
----

_next ==
    /\ \E i,j \in DOMAIN _TETrace:
        /\ \/ /\ j = i + 1
              /\ i = TLCGet("level")
           \/ /\ i = _TTraceLassoEnd
              /\ j = _TTraceLassoStart
        /\ mpc  = _TETrace[i].mpc
        /\ mpc' = _TETrace[j].mpc
        /\ dev  = _TETrace[i].dev
        /\ dev' = _TETrace[j].dev
        /\ lock  = _TETrace[i].lock
        /\ lock' = _TETrace[j].lock
        /\ journal  = _TETrace[i].journal
        /\ journal' = _TETrace[j].journal
        /\ calls  = _TETrace[i].calls
        /\ calls' = _TETrace[j].calls
        /\ pc  = _TETrace[i].pc
        /\ pc' = _TETrace[j].pc
        /\ nextId  = _TETrace[i].nextId
        /\ nextId' = _TETrace[j].nextId
        /\ adm  = _TETrace[i].adm
        /\ adm' = _TETrace[j].adm
        /\ lease  = _TETrace[i].lease
        /\ lease' = _TETrace[j].lease
        /\ released  = _TETrace[i].released
        /\ released' = _TETrace[j].released

\* Uncomment the ASSUME below to write the states of the error trace
\* to the given file in Json format. Note that you can pass any tuple
\* to `JsonSerialize`. For example, a sub-sequence of _TETrace.
    \* ASSUME
    \*     LET J == INSTANCE Json
    \*         IN J!JsonSerialize("BrokerLease_TTrace_1796824980.json", _TETrace)


_view ==
    <<mpc, dev, lock, journal, calls, pc, nextId, adm, lease, released, IF TLCGet("level") = _TTraceLassoEnd + 1 THEN _TTraceLassoStart ELSE TLCGet("level")>>
=============================================================================

 Note that you can extract this module `BrokerLease_TEExpression`
  to a dedicated file to reuse `expression` (the module in the 
  dedicated `BrokerLease_TEExpression.tla` file takes precedence 
  over the module `BrokerLease_TEExpression` below).

---- MODULE BrokerLease_TEExpression ----
EXTENDS BrokerLease, Sequences, TLCExt, BrokerLease_TEConstants, Toolbox, Naturals, TLC

expression == 
    [
        \* To hide variables of the `BrokerLease` spec from the error trace,
        \* remove the variables below.  The trace will be written in the order
        \* of the fields of this record.
        mpc |-> mpc
        ,dev |-> dev
        ,lock |-> lock
        ,journal |-> journal
        ,calls |-> calls
        ,pc |-> pc
        ,nextId |-> nextId
        ,adm |-> adm
        ,lease |-> lease
        ,released |-> released
        
        \* Put additional constant-, state-, and action-level expressions here:
        \* ,_stateNumber |-> _TEPosition
        \* ,_mpcUnchanged |-> mpc = mpc'
        
        \* Format the `mpc` variable as Json value.
        \* ,_mpcJson |->
        \*     LET J == INSTANCE Json
        \*     IN J!ToJson(mpc)
        
        \* Lastly, you may build expressions over arbitrary sets of states by
        \* leveraging the _TETrace operator.  For example, this is how to
        \* count the number of times a spec variable changed up to the current
        \* state in the trace.
        \* ,_mpcModCount |->
        \*     LET F[s \in DOMAIN _TETrace] ==
        \*         IF s = 1 THEN 0
        \*         ELSE IF _TETrace[s].mpc # _TETrace[s-1].mpc
        \*             THEN 1 + F[s-1] ELSE F[s-1]
        \*     IN F[_TEPosition - 1]
    ]

=============================================================================



Parsing and semantic processing can take forever if the trace below is long.
 In this case, it is advised to uncomment the module below to deserialize the
 trace from a generated binary file.

\*
\*---- MODULE BrokerLease_TETrace ----
\*EXTENDS BrokerLease, IOUtils, BrokerLease_TEConstants, TLC
\*
\*trace == IODeserialize("BrokerLease_TTrace_1796824980.bin", TRUE)
\*
\*=============================================================================
\*

---- MODULE BrokerLease_TETrace ----
EXTENDS BrokerLease, BrokerLease_TEConstants, TLC

trace == 
    <<
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {},calls |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "locked"),dev |-> {},calls |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 1),lock |-> c3,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "checked"),dev |-> {},calls |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 1),lock |-> c3,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "written"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 1),lock |-> c3,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 1),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "locked" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 0 @@ c3 :> 1),lock |-> c1,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 0 @@ c3 :> 1),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "locked" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 1 @@ c3 :> 1),lock |-> c2,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 1 @@ c3 :> 1),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "locked"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 1 @@ c3 :> 2),lock |-> c3,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 1,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 1 @@ c3 :> 2),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 0, owner |-> "none", st |-> "free"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 2,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 1 @@ c2 :> 1 @@ c3 :> 2),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "held"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 2,journal |-> {},pc |-> (c1 :> "locked" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 2 @@ c2 :> 1 @@ c3 :> 2),lock |-> c1,adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "held"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 2,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 2 @@ c2 :> 1 @@ c3 :> 2),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "lapsed"],released |-> {}]),
    ([mpc |-> "claimed",nextId |-> 2,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 2 @@ c2 :> 1 @@ c3 :> 2),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "releasing"],released |-> {}]),
    ([mpc |-> "reverting",nextId |-> 2,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 2 @@ c2 :> 1 @@ c3 :> 2),lock |-> "maint",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "releasing"],released |-> {}]),
    ([mpc |-> "idle",nextId |-> 2,journal |-> {},pc |-> (c1 :> "idle" @@ c2 :> "idle" @@ c3 :> "idle"),dev |-> {[c |-> c3, lid |-> 0, n |-> 1, foreign |-> FALSE]},calls |-> (c1 :> 2 @@ c2 :> 1 @@ c3 :> 2),lock |-> "none",adm |-> (c1 :> 0 @@ c2 :> 0 @@ c3 :> 0),lease |-> [id |-> 1, owner |-> c1, st |-> "releasing"],released |-> {}])
    >>
----


=============================================================================

---- MODULE BrokerLease_TEConstants ----
EXTENDS BrokerLease

CONSTANTS c1, c2, c3, _TTraceLassoStart, _TTraceLassoEnd

=============================================================================

---- CONFIG BrokerLease_TTrace_1796824980 ----
CONSTANTS
    Clients = { c1 , c2 , c3 }
    MaxCalls = 2
    MaxLeases = 3
    AcquireTakesLock = TRUE
    RevertTakesLock = TRUE
    c3 = c3
    c2 = c2
    c1 = c1
_TTraceLassoStart = 15
_TTraceLassoEnd = 17

PROPERTY
    _prop

CHECK_DEADLOCK
    \* CHECK_DEADLOCK off because of PROPERTY or INVARIANT above.
    FALSE

INIT
    _init

NEXT
    _next

VIEW
    _view

CONSTANT
    _TETrace <- _trace

ALIAS
    _expression
=============================================================================
\* Generated on Wed Dec 09 14:03:04 UTC 2026