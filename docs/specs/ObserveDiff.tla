--------------------------- MODULE ObserveDiff ---------------------------
(* The observe/watch diff protocol (epic #2112): a reader makes frames, the device's watch feed
   keeps the diffs after a cursor, and a client applies diffs from `base_seq` and starts again
   from a whole frame when it can't.

   Models docs/observe.md "Applying a diff" and "Watching"; code: sim-a11y `wire::Frame::diff`
   and `wire::Frame::apply` (crates/sim-a11y/src/wire.rs), and the feed behind sim-api's `watch`
   (crates/sim-api/src/observe). Configs and how to run: docs/specs/README.md.

   A tree is abstracted to a map from node keys to values; a diff carries the keys that
   changed between its two frames. So applying a diff to a tree other than its base gives a
   tree no frame has, and `ClientCorrect` sees it. What the abstraction drops: windows, the
   window hash (apply step 6, which would also catch some of what the epoch and base checks
   catch), `child_keys` walks, UI events and `wait_ms`. The feed answers one diff per call
   (the real one answers a list, applied in order: the same steps).

   The feed hands a client only a diff whose `epoch` and `base_seq` are the client's frame's
   (apply step 1 then holds; the model has no diff to refuse), and a whole frame otherwise.
   One switch seeds a design question: EpochOnRestart, whether a restarted reader starts a new
   epoch (it restarts `seq` either way). *)
EXTENDS Naturals, Sequences, TLC

CONSTANTS Keys, Vals, MaxReads, MaxRestarts, MaxDrops, EpochOnRestart

Keep == "keep"   \* a key a diff leaves alone

VARIABLES screen,   \* what the reader would read now
          epoch, seq,   \* the reader's counters: seq grows by one per read, epoch per restart
          fid,      \* ghost: an id for every frame ever made
          ftree,    \* ghost: fid -> the tree that frame holds
          head,     \* the last frame the feed sent: [fid, epoch, seq]
          log,      \* the diffs the feed still holds, oldest first
          cl,       \* the client's frame: <<[fid, epoch, seq, tree]>>, or none (<<>>)
          reads, restarts, drops

vars == <<screen, epoch, seq, fid, ftree, head, log, cl, reads, restarts, drops>>

Trees == [Keys -> Vals]
None == <<>>   \* the client holds no frame; otherwise <<frame>>

Delta(a, b) == [k \in Keys |-> IF a[k] = b[k] THEN Keep ELSE b[k]]
Apply(t, d) == [k \in Keys |-> IF d[k] = Keep THEN t[k] ELSE d[k]]

Init == /\ screen \in Trees
        /\ epoch = 1 /\ seq = 1 /\ fid = 1
        /\ ftree = (1 :> screen)
        /\ head = [fid |-> 1, epoch |-> 1, seq |-> 1]
        /\ log = <<>>
        /\ cl = None
        /\ reads = 1 /\ restarts = 0 /\ drops = 0

\* ---- the device ----
Change == /\ reads < MaxReads /\ \E t \in Trees : screen' = t
          /\ UNCHANGED <<epoch, seq, fid, ftree, head, log, cl, reads, restarts, drops>>

\* The feed reads. A read that changes nothing sends nothing; the next diff's base is the
\* last frame sent.
Read == /\ reads < MaxReads
        /\ reads' = reads + 1
        /\ seq' = seq + 1
        /\ IF screen = ftree[head.fid]
           THEN UNCHANGED <<fid, ftree, head, log>>
           ELSE /\ fid' = fid + 1
                /\ ftree' = ftree @@ ((fid + 1) :> screen)
                /\ head' = [fid |-> fid + 1, epoch |-> epoch, seq |-> seq + 1]
                /\ log' = Append(log, [epoch |-> epoch, base |-> head.seq, seq |-> seq + 1,
                                       tfid |-> fid + 1, delta |-> Delta(ftree[head.fid], screen)])
        /\ UNCHANGED <<screen, epoch, cl, restarts, drops>>

\* The reader restarts (or the feed does): a new first frame, seq from 1, the log gone.
Restart == /\ restarts < MaxRestarts
           /\ restarts' = restarts + 1
           /\ epoch' = IF EpochOnRestart THEN epoch + 1 ELSE epoch
           /\ seq' = 1
           /\ fid' = fid + 1
           /\ ftree' = ftree @@ ((fid + 1) :> screen)
           /\ head' = [fid |-> fid + 1, epoch |-> epoch', seq |-> 1]
           /\ log' = <<>>
           /\ UNCHANGED <<screen, cl, reads, drops>>

\* The feed keeps a bounded amount of diffs: it drops the oldest.
Drop == /\ drops < MaxDrops /\ log /= <<>>
        /\ drops' = drops + 1 /\ log' = Tail(log)
        /\ UNCHANGED <<screen, epoch, seq, fid, ftree, head, cl, reads, restarts>>

\* ---- the client: watch with its cursor, apply what comes ----
Whole == [fid |-> head.fid, epoch |-> head.epoch, seq |-> head.seq, tree |-> ftree[head.fid]]

Watch == /\ \/ cl = None /\ cl' = <<Whole>>                    \* no cursor: the base to apply to
            \/ /\ cl /= None
               /\ LET c == cl[1]
                      at == {i \in 1..Len(log) : log[i].epoch = c.epoch /\ log[i].base = c.seq}
                      known == c.epoch = head.epoch /\ c.seq = head.seq
                  IN \/ /\ known /\ cl' = cl             \* nothing new
                     \/ /\ ~known /\ at /= {}
                        /\ LET d == log[CHOOSE i \in at : TRUE]
                           IN cl' = <<[fid |-> d.tfid, epoch |-> d.epoch, seq |-> d.seq,
                                       tree |-> Apply(c.tree, d.delta)]>>
                     \/ /\ ~known /\ at = {} /\ cl' = <<Whole>>   \* a cursor the feed lost: reset
         /\ UNCHANGED <<screen, epoch, seq, fid, ftree, head, log, reads, restarts, drops>>

Next == Change \/ Read \/ Restart \/ Drop \/ Watch

Spec == Init /\ [][Next]_vars /\ WF_vars(Watch) /\ WF_vars(Read)

TypeOK == /\ screen \in Trees /\ log \in Seq([epoch : Nat, base : Nat, seq : Nat, tfid : Nat, delta : [Keys -> Vals \cup {Keep}]])

\* A client that applied diffs from `base_seq` holds the tree of the frame it names, the same
\* tree a full snapshot of that frame gives.
ClientCorrect == cl /= None => cl[1].tree = ftree[cl[1].fid]

\* Once the device stops changing and the feed stops losing diffs, a client that keeps
\* watching reaches the feed's last frame.
Converges == <>[](cl /= None /\ cl[1].fid = head.fid)
=============================================================================
