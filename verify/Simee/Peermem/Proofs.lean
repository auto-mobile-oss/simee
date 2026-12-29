/-
Proofs about `crates/emu-peermem`, whether a mapping fits the file behind it
(docs/verification.md). `Simee/Peermem/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `emu-vmm`'s `virtio::blob_window` runs. No theorem assumes anything of the inputs.
-/
import Aeneas
import Simee.Peermem.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.peermem

/-- `u64::MAX` as the model spells it. -/
theorem u64_max : core.num.U64.MAX = 18446744073709551615#u64 := by rfl

/-- `fits_file` never panics, and holds exactly when `offset + len` is within `bound`. -/
theorem fits_file_spec (offset len bound : U64) :
    fits_file offset len bound ⦃ r => r = true ↔ offset.val + len.val ≤ bound.val ⦄ := by
  unfold fits_file
  step*

/-- `round_up` never panics or overflows: the least multiple of `page` at or above `x`, or `None`
exactly when `page` is 0 or that multiple passes `u64::MAX`. -/
theorem round_up_spec (x page : U64) :
    round_up x page ⦃ r => match r with
      | some y => 0 < page.val ∧ y.val % page.val = 0 ∧ x.val ≤ y.val ∧ y.val < x.val + page.val
      | none => page.val = 0 ∨ 2 ^ 64 - 1 < x.val + (page.val - x.val % page.val) % page.val ⦄ := by
  unfold round_up
  rw [u64_max]
  step*
  · refine ⟨?_, ?_, ?_, ?_⟩ <;> scalar_tac
  · right
    have hpos : 0 < page.val := by scalar_tac
    have hr : x.val % page.val < page.val := Nat.mod_lt _ hpos
    rw [Nat.mod_eq_of_lt (by scalar_tac)]
    scalar_tac
  · have hpos : 0 < page.val := by scalar_tac
    have hr : x.val % page.val < page.val := Nat.mod_lt _ hpos
    have hd := Nat.div_add_mod x.val page.val
    have heq : i1.val = page.val * (x.val / page.val + 1) := by
      rw [Nat.mul_add, Nat.mul_one]
      generalize page.val * (x.val / page.val) = P at hd ⊢
      scalar_tac
    refine ⟨hpos, ?_, ?_, ?_⟩
    · rw [heq]; exact Nat.mul_mod_right _ _
    · scalar_tac
    · scalar_tac

end simee.peermem
