/-
Proofs about `crates/sim-aapframe`, Android Auto's frame lengths and message reassembly bounds
(docs/verification.md). `Simee/Aapframe/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `sim-aap`'s `frame::FrameReader` and `frame::Assembler` run.

The phone writes every byte these functions read, so no theorem assumes anything of them. `feed`
is the assembler's loop over a message's later frames, stated over their lengths.
-/
import Aeneas
import Simee.Aapframe.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.aapframe

/-- `has_total` holds exactly when the flags' two low bits are "first, not last". -/
@[step]
theorem has_total_spec (flags : U8) :
    has_total flags ⦃ r => r = true ↔ flags.val % 4 = 1 ⦄ := by
  unfold has_total
  step*

theorem bind_ite_ok {α β} (c : Prop) [Decidable c] (a b : α) (f : α → Result β) :
    (do let x ← (if c then ok a else ok b); f x) = (if c then f a else f b) := by
  split <;> simp

/-- `frame_end` never panics or overflows. A frame is complete exactly when its header (8 bytes
with a total size, 4 without) and payload are buffered, and then its payload runs from `head` to
`end = head + size`, inside the buffer. -/
theorem frame_end_spec (buffered : U64) (flags : U8) (size : U16) :
    frame_end buffered flags size ⦃ r =>
      let head := if flags.val % 4 = 1 then 8 else 4
      match r with
      | .Partial => buffered.val < head + size.val
      | .Complete h e => h.val = head ∧ e.val = head + size.val ∧ e.val ≤ buffered.val ⦄ := by
  unfold frame_end
  step as ⟨b, hb⟩
  rw [bind_ite_ok]
  have := size.hBounds
  split <;> simp only [HEADER_WITH_TOTAL, HEADER] <;> step*

/-- `start` never panics or overflows. It admits a message exactly when it is at most 4 MiB,
the unfinished messages stay within 8 MiB together, and the first frame fits it; it then holds
the first frame's bytes. -/
theorem start_spec (total : U32) (first announced : U64) :
    start total first announced ⦃ r => match r with
      | .Partial h => h = first ∧ total.val ≤ 4194304 ∧ announced.val + total.val ≤ 8388608 ∧
          first.val ≤ total.val
      | .Refused => 4194304 < total.val ∨ 8388608 < announced.val + total.val ∨ total.val < first.val
      | .Complete => False ⦄ := by
  unfold start
  simp only [MAX_MESSAGE, MAX_BUFFERED]
  step*

/-- `more` (`held` bytes held) never panics or overflows. It refuses before the bytes are kept
when they would pass the announced size; otherwise it holds them, and completes exactly when the last frame brings the
message to its size. -/
@[step]
theorem more_spec (held add total : U64) (last : Bool) :
    more held add total last ⦃ r => match r with
      | .Partial h => last = false ∧ h.val = held.val + add.val ∧ h.val ≤ total.val
      | .Complete => last = true ∧ held.val + add.val = total.val
      | .Refused => total.val < held.val + add.val ∨ (last = true ∧ held.val + add.val ≠ total.val) ⦄ := by
  unfold more
  step*

/-- The assembler's loop over a message's later frames (`add` bytes each, `last` on the final
one), from `held` bytes held, until the message completes or is refused. -/
def feed (held total : U64) : List (U64 × Bool) → Result Reassembly
  | [] => ok (.Partial held)
  | (add, last) :: fs => do
    let r ← more held add total last
    match r with
    | .Partial h => feed h total fs
    | r => ok r

/-- `feed` never fails. A message still being put together never holds more than it announced,
and holds exactly what its frames brought; a message completes only when the frames up to its
last bring exactly its announced size. -/
theorem feed_spec (fs : List (U64 × Bool)) (held total : U64) (h0 : held.val ≤ total.val) :
    feed held total fs ⦃ r => match r with
      | .Partial h => h.val ≤ total.val ∧ h.val = held.val + (fs.map (·.1.val)).sum
      | .Complete => ∃ pre, pre <+: fs ∧ held.val + (pre.map (·.1.val)).sum = total.val
      | .Refused => True ⦄ := by
  induction fs generalizing held with
  | nil => simp [feed, h0]
  | cons f fs ih =>
    obtain ⟨add, last⟩ := f
    unfold feed
    step as ⟨r, hr⟩
    cases r with
    | Refused => simp
    | Complete =>
      simp only [WP.spec_ok]
      exact ⟨[(add, last)], by simp, by simpa using hr.2⟩
    | Partial h =>
      obtain ⟨_, hh, hle⟩ := hr
      apply WP.spec_mono (ih h hle)
      intro r' hr'
      cases r' with
      | Refused => trivial
      | Partial h' =>
        obtain ⟨h1, h2⟩ := hr'
        refine ⟨h1, ?_⟩
        simp only [List.map_cons, List.sum_cons]
        omega
      | Complete =>
        obtain ⟨pre, hpre, hsum⟩ := hr'
        refine ⟨(add, last) :: pre, List.cons_prefix_cons.2 ⟨rfl, hpre⟩, ?_⟩
        simp only [List.map_cons, List.sum_cons]
        omega

end simee.aapframe
