--------------------------- MODULE ObserveDiff ---------------------------
(* The observe/watch diff protocol (epic #2112): a reader makes frames, the device's watch feed
   keeps the diffs between them, and a client applies those after its cursor, or starts again from
   a whole frame when it can't.

   Models docs/observe.md "Applying a diff" and "Watching"; code: `FeedState` and `Feed::poll` in
   crates/sim-api-engine/src/observe.rs, `wire::Frame::diff` and `wire::Frame::apply` in
   crates/sim-a11y/src/wire.rs. Configs and how to run: docs/specs/README.md.

   A tree is a map from node keys to values; a diff carries the keys that changed between its two
   frames. So a diff applied to a tree that isn't its base gives a wrong tree, and `ClientCorrect`
   sees it: every frame and diff also carries the tree the device had (`truth`), which no step reads.

   A cursor is a position in the feed, not an epoch and a seq. Diffs, resets and UI events each take
   the next position. The epoch and `base_seq` in a diff are the client's own check.

   Switches seed the design questions:
   - ResetMovesBase: does a reset put every older cursor out of reach (`FeedState::base`)?
   - EpochOnRestart: does a restarted reader, whose seq starts over, take a new epoch?
   - SettleFirst: is a waiting carry (a read that moved only `seq`) given its position before the
     next diff (`FeedState::settle` in `push`)?  *)
EXTENDS Naturals, Sequences

CONSTANTS Keys, Vals, MaxReads, MaxRestarts, MaxDrops, MaxEvents,
          ResetMovesBase, EpochOnRestart, SettleFirst

Keep == "keep"   \* a key a diff leaves alone

VARIABLES screen,   \* what the reader would read now
          seq,      \* the reader's read counter
          frame,    \* the feed's whole frame, the last one the reader sent: [epoch, seq, tree]
          diffs,    \* the diffs the feed keeps, oldest first: [pos, epoch, base, seq, delta, truth]
          carry,    \* the merged carry that waits for a position: <<[base, seq]>>, or <<>>
          head,     \* the last position given
          base,     \* the position of the last reset
          dropped,  \* the position of the last diff dropped
          cl,       \* the client's frame and cursor: <<[epoch, seq, tree, truth, at]>>, or <<>>
          refused,  \* the client refused a diff the feed gave it
          reads, restarts, drops, events

feed == <<frame, diffs, carry, head, base, dropped>>
vars == <<screen, seq, feed, cl, refused, reads, restarts, drops, events>>

Trees == [Keys -> Vals]

Delta(a, b) == [k \in Keys |-> IF a[k] = b[k] THEN Keep ELSE b[k]]
Apply(t, d) == [k \in Keys |-> IF d[k] = Keep THEN t[k] ELSE d[k]]

Init == /\ screen \in Trees
        /\ seq = 1
        /\ frame = [epoch |-> 1, seq |-> 1, tree |-> screen]
        /\ diffs = <<>> /\ carry = <<>>
        /\ head = 0 /\ base = 0 /\ dropped = 0
        /\ cl = <<>> /\ refused = FALSE
        /\ reads = 1 /\ restarts = 0 /\ drops = 0 /\ events = 0

\* The diff of the waiting carry, at position `pos`: it changes no key.
Carried(pos) == [pos |-> pos, epoch |-> frame.epoch, base |-> carry[1].base, seq |-> carry[1].seq,
                 delta |-> [k \in Keys |-> Keep], truth |-> frame.tree]

\* `FeedState::settle`, as the diffs and the head it leaves.
Settled == IF carry = <<>> THEN [diffs |-> diffs, head |-> head]
                           ELSE [diffs |-> Append(diffs, Carried(head + 1)), head |-> head + 1]

\* ---- the device ----
Change == /\ reads < MaxReads
          /\ \E t \in Trees : screen' = t
          /\ UNCHANGED <<seq, feed, cl, refused, reads, restarts, drops, events>>

\* A read that found a change: a diff from the last frame sent.
ReadChanged == /\ reads < MaxReads /\ screen /= frame.tree
               /\ LET s == IF SettleFirst THEN Settled ELSE [diffs |-> diffs, head |-> head]
                  IN /\ diffs' = Append(s.diffs, [pos |-> s.head + 1, epoch |-> frame.epoch, base |-> frame.seq,
                                                  seq |-> seq + 1, delta |-> Delta(frame.tree, screen),
                                                  truth |-> screen])
                     /\ head' = s.head + 1
               /\ carry' = IF SettleFirst THEN <<>> ELSE carry
               /\ frame' = [frame EXCEPT !.seq = seq + 1, !.tree = screen]
               /\ seq' = seq + 1 /\ reads' = reads + 1
               /\ UNCHANGED <<screen, base, dropped, cl, refused, restarts, drops, events>>

\* A read that found none sends nothing, or a carry to the newer read.
ReadSame == /\ reads < MaxReads /\ screen = frame.tree
            /\ seq' = seq + 1 /\ reads' = reads + 1
            /\ \/ UNCHANGED <<frame, carry>>
               \/ /\ carry' = <<[base |-> IF carry = <<>> THEN frame.seq ELSE carry[1].base, seq |-> seq + 1]>>
                  /\ frame' = [frame EXCEPT !.seq = seq + 1]
            /\ UNCHANGED <<screen, diffs, head, base, dropped, cl, refused, restarts, drops, events>>

\* The reader restarts and the feed follows it: `FeedState::reset`.
Restart == /\ restarts < MaxRestarts /\ restarts' = restarts + 1
           /\ seq' = 1
           /\ frame' = [epoch |-> IF EpochOnRestart THEN frame.epoch + 1 ELSE frame.epoch, seq |-> 1, tree |-> screen]
           /\ carry' = <<>> /\ diffs' = <<>>
           /\ head' = head + 1
           /\ base' = IF ResetMovesBase THEN head + 1 ELSE base
           /\ UNCHANGED <<screen, dropped, cl, refused, reads, drops, events>>

\* The feed keeps a bounded amount: it drops the oldest diff.
Drop == /\ drops < MaxDrops /\ diffs /= <<>>
        /\ drops' = drops + 1
        /\ dropped' = Head(diffs).pos /\ diffs' = Tail(diffs)
        /\ UNCHANGED <<screen, seq, frame, carry, head, base, cl, refused, reads, restarts, events>>

\* A UI event takes a position and changes no frame.
Event == /\ events < MaxEvents /\ events' = events + 1
         /\ head' = head + 1
         /\ UNCHANGED <<screen, seq, frame, diffs, carry, base, dropped, cl, refused, reads, restarts, drops>>

\* ---- the client: watch from its cursor, apply what comes ----
Whole(at) == <<[epoch |-> frame.epoch, seq |-> frame.seq, tree |-> frame.tree, truth |-> frame.tree, at |-> at]>>

\* Step 1 of "Applying a diff": one that fails refuses this diff and all after it.
Step(c, d) == IF c = <<>> \/ d.epoch /= c[1].epoch \/ d.base /= c[1].seq THEN <<>>
              ELSE <<[c[1] EXCEPT !.seq = d.seq, !.tree = Apply(c[1].tree, d.delta), !.truth = d.truth]>>

ApplyAll(c, ds) == LET held[i \in 0..Len(ds)] == IF i = 0 THEN c ELSE Step(held[i - 1], ds[i])
                   IN held[Len(ds)]

\* `Feed::poll`: settle the carry; a whole frame without a cursor or for one out of reach, and
\* otherwise the diffs after it. A client that refuses one comes back without a cursor.
Watch == LET s == Settled
             reaches == cl[1].at >= base /\ cl[1].at >= dropped
             After(d) == d.pos > cl[1].at
             next == ApplyAll(cl, SelectSeq(s.diffs, After))
         IN /\ diffs' = s.diffs /\ head' = s.head /\ carry' = <<>>
            /\ IF cl = <<>> THEN cl' = Whole(s.head) /\ UNCHANGED refused
               ELSE IF ~reaches THEN cl' = Whole(s.head) /\ UNCHANGED refused
               ELSE IF next = <<>> THEN cl' = <<>> /\ refused' = TRUE
               ELSE cl' = <<[next[1] EXCEPT !.at = s.head]>> /\ UNCHANGED refused
            /\ UNCHANGED <<screen, seq, frame, base, dropped, reads, restarts, drops, events>>

Next == Change \/ ReadChanged \/ ReadSame \/ Restart \/ Drop \/ Event \/ Watch

Spec == Init /\ [][Next]_vars /\ WF_vars(Watch) /\ WF_vars(ReadChanged \/ ReadSame)

TypeOK == /\ screen \in Trees /\ frame.tree \in Trees
          /\ base <= head /\ dropped <= head
          /\ \A i \in 1..Len(diffs) : diffs[i].pos <= head /\ (i > 1 => diffs[i - 1].pos < diffs[i].pos)
          /\ Len(cl) <= 1 /\ Len(carry) <= 1 /\ refused \in BOOLEAN

\* The client's tree is the tree of the frame it names, the one a whole frame gives.
ClientCorrect == cl /= <<>> => cl[1].tree = cl[1].truth

\* The feed never gives a diff the client can't apply: a client starts again only when told to.
NeverRefused == ~refused

\* Once the device is no longer read, a client that keeps watching reaches the feed's frame.
Converges == <>[](cl /= <<>> /\ cl[1].epoch = frame.epoch /\ cl[1].seq = frame.seq /\ cl[1].tree = frame.tree)
=============================================================================
