/-
Proofs about `crates/emu-a64math`'s `jumps.rs`, the entries of a jump cache (docs/verification.md).
-/
import Aeneas
import Simee.A64math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.a64math

theorem jumps_val : jumps.JUMPS.val = 512 := by
  unfold jumps.JUMPS
  rfl

/-- `jump_index` never panics, and is the address's word number modulo the cache's 512 entries. -/
theorem jump_index_spec (pc : U64) :
    jumps.jump_index pc ⦃ r => r.val = pc.val / 4 % 512 ⦄ := by
  unfold jumps.jump_index
  step*
  all_goals simp only [jumps_val] at *
  · omega
  · have h : i.val = pc.val / 4 := by
      simp [i_post, Nat.shiftRight_eq_div_pow]
    have h1 : i1.val = i.val % 4294967296 := by
      simp [i1_post, UScalar.cast_val_eq, UScalarTy.U32_numBits_eq]
    omega

/-- `empty_jump` never panics, and is the address of the entry after `entry`'s, wrapping round. -/
theorem empty_jump_spec (entry : U32) :
    jumps.empty_jump entry ⦃ r => r.val = (entry.val % 512 + 1) % 512 * 4 ⦄ := by
  unfold jumps.empty_jump
  step*
  all_goals simp only [jumps_val] at *
  · omega
  · scalar_tac
  · omega
  · have h3 : i3.val = i2.val := by
      simp [i3_post, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
      omega
    omega

/-- No entry of a jump cache holds an address that its own entry would look up: the empty one's
address belongs to the next entry, so no branch matches it. -/
theorem empty_jump_is_another_entry (entry : U32) :
    (do let e ← jumps.empty_jump entry
        jumps.jump_index e) ⦃ j => j.val = (entry.val % 512 + 1) % 512 ∧ j.val ≠ entry.val % 512 ⦄ := by
  apply spec_bind (empty_jump_spec entry)
  intro e he
  apply spec_mono (jump_index_spec e)
  intro j hj
  omega

end simee.a64math
