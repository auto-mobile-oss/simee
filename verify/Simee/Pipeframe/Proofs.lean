/-
Proofs about `crates/emu-pipeframe`, the goldfish pipe's guest-controlled bounds and the pipe
services' message framing (docs/verification.md). `Simee/Pipeframe/Code/` is Aeneas's translation
of that crate: scripts/verify.sh regenerates it and fails when the committed copy is stale, so these
theorems are about the code `emu-vmm`'s `devices::goldfish_pipe` and `pipe` services run.

The guest writes every value these functions read (the command page address, buffer counts and
sizes, the signal buffer, every message byte), so no theorem assumes anything of them.
-/
import Aeneas
import Simee.Pipeframe.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.pipeframe

/-- Binding a choice between two plain values is the choice of value. -/
theorem bind_ite_ok {α β : Type} (c : Prop) [Decidable c] (a b : α) (f : α → Result β) :
    (do let x ← (if c then ok a else ok b); f x) = f (if c then a else b) := by
  split <;> simp

/-- The largest `u64`, as Aeneas's bound names it. -/
theorem rmax : U64.rMax = 2 ^ 64 - 1 := by rfl

/-- The same bound as `UScalar.max` gives it. -/
theorem umax : U64.max = 2 ^ 64 - 1 := by simp [U64.max, U64.numBits_def]

/-- `page_fits` never panics, and holds exactly when the whole command page, up to `CB_END`
(4056 bytes), lies below 2^64: every field address `cb + field` the device forms is exact. -/
theorem page_fits_spec (cb : U64) :
    page_fits cb ⦃ r => r = true ↔ cb.val + 4056 ≤ (2 ^ 64 - 1) ⦄ := by
  unfold page_fits CB_END
  have hm : core.num.U64.MAX = 18446744073709551615#u64 := by rfl
  rw [hm]
  step*

/-- `buffer_count` never panics and is the guest's count, at most 336. -/
theorem buffer_count_spec (raw : U32) :
    buffer_count raw ⦃ r => r.val = min raw.val 336 ∧ r.val ≤ 336 ⦄ := by
  unfold buffer_count MAX_BUFFERS
  split <;> simp_all; scalar_tac

/-- `add_transfer` never panics or overflows. From a total within the cap it adds the buffer's
length exactly, and refuses exactly the buffer that would pass `MAX_TRANSFER` (336 pages), so no
command's total ever passes it. -/
theorem add_transfer_spec (total : U64) (len : U32) :
    add_transfer total len ⦃ r => match r with
      | some t => t.val = total.val + len.val ∧ t.val ≤ 1376256
      | none => 1376256 < total.val + len.val ⦄ := by
  unfold add_transfer MAX_TRANSFER lift
  split
  · simp only [WP.spec_ok]; scalar_tac
  · step*

/-- `offset` never panics: `base + by` exactly, or `None` exactly when that passes 2^64. -/
theorem offset_spec (base by_ : U64) :
    offset base by_ ⦃ r => match r with
      | some a => a.val = base.val + by_.val
      | none => (2 ^ 64 - 1) < base.val + by_.val ⦄ := by
  unfold offset
  have := by_.hBounds
  step* <;> simp_all [rmax, umax] <;> omega

/-- `split` never panics: its two parts add up to the read, and the first is at most the front
slice (and all of the read when it fits there). -/
theorem split_spec (n front : U64) :
    split n front ⦃ r => r.1.val + r.2.val = n.val ∧ r.1.val ≤ front.val ∧ r.1.val = min n.val front.val ⦄ := by
  unfold split
  step*

/-- `signal_batch` never panics: the least of the guest's count, the queue's length and 64. -/
theorem signal_batch_spec (count : U32) (queued : U64) :
    signal_batch count queued ⦃ r => r.val = min (min count.val 64) queued.val ∧ r.val ≤ 64 ⦄ := by
  unfold signal_batch MAX_SIGNALED lift
  simp only [bind_ite_ok]
  generalize hc : (if count < 64#u32 then count else 64#u32) = c
  have hcv : c.val = min count.val 64 := by
    subst hc; split <;> simp_all; scalar_tac
  step*
  simp_all [UScalar.cast_val_eq]; omega

/-- `signal_slot` never panics: for `i < 64` the entry's address `base + 8 i` exactly, `None`
exactly when the 8-byte entry would pass 2^64; and `None` for `i ≥ 64`. -/
theorem signal_slot_spec (base : U64) (i : U32) :
    signal_slot base i ⦃ r => match r with
      | some a => i.val < 64 ∧ a.val = base.val + 8 * i.val ∧ a.val + 8 ≤ (2 ^ 64 - 1)
      | none => 64 ≤ i.val ∨ (2 ^ 64 - 1) < base.val + 8 * i.val + 8 ⦄ := by
  unfold signal_slot MAX_SIGNALED lift
  split
  · simp only [WP.spec_ok]; scalar_tac
  · step*
    all_goals simp_all [UScalar.cast_val_eq, rmax]
    all_goals omega

/-- `length_prefixed` never panics. It refuses exactly the lengths over `max`; otherwise the
message is complete exactly when its 4-byte prefix and body are buffered, and then ends at
`4 + len`, inside the buffer. -/
theorem length_prefixed_spec (buffered : U64) (len max : U32) :
    length_prefixed buffered len max ⦃ r => match r with
      | .Refused => max.val < len.val
      | .Partial => len.val ≤ max.val ∧ buffered.val < 4 + len.val
      | .Complete e => len.val ≤ max.val ∧ e.val = 4 + len.val ∧ e.val ≤ buffered.val ⦄ := by
  unfold length_prefixed lift
  split
  · simp only [WP.spec_ok]; scalar_tac
  · step*

/-- A byte's value as a hex digit (either case), or 16. -/
def hexv (n : Nat) : Nat :=
  if 97 ≤ n ∧ n ≤ 102 then n - 87
  else if 65 ≤ n ∧ n ≤ 70 then n - 55
  else if 48 ≤ n ∧ n ≤ 57 then n - 48
  else 16

theorem hexv_le (n : Nat) : hexv n ≤ 16 := by
  unfold hexv; split_ifs <;> omega

/-- `hex_value` never panics and is `hexv`: 0–15 for a hex digit, 16 for any other byte. -/
@[step]
theorem hex_value_spec (b : U8) : hex_value b ⦃ r => r.val = hexv b.val ⦄ := by
  unfold hex_value lift
  have hb := b.hBounds
  split
  · split
    · step*; simp_all [UScalar.cast_val_eq, hexv]; omega
    · simp only [WP.spec_ok]; simp_all [hexv]; split_ifs <;> omega
  · split
    · split
      · step*; simp_all [UScalar.cast_val_eq, hexv]; split_ifs <;> omega
      · simp only [WP.spec_ok]; simp_all [hexv]; split_ifs <;> omega
    · split
      · split
        · step*; simp_all [UScalar.cast_val_eq, hexv]; split_ifs <;> omega
        · simp only [WP.spec_ok]; simp_all [hexv]; split_ifs <;> omega
      · simp only [WP.spec_ok]; simp_all [hexv]; split_ifs <;> omega

/-- `hex4` never panics. It accepts exactly four hex digits and returns their value, most
significant first, which is below 2^16: qemud's length. -/
theorem hex4_spec (a b c d : U8) :
    hex4 a b c d ⦃ r => match r with
      | some v => hexv a.val < 16 ∧ hexv b.val < 16 ∧ hexv c.val < 16 ∧ hexv d.val < 16 ∧
          v.val = hexv a.val * 4096 + hexv b.val * 256 + hexv c.val * 16 + hexv d.val ∧
          v.val ≤ 65535
      | none => ¬(hexv a.val < 16 ∧ hexv b.val < 16 ∧ hexv c.val < 16 ∧ hexv d.val < 16) ⦄ := by
  unfold hex4
  step*
  scalar_tac

end simee.pipeframe
