/-
Proofs about `crates/emu-elfmath`'s `arm64.rs`, the instructions a loader writes and replaces
(docs/verification.md).
-/
import Aeneas
import Simee.Elfmath.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open arm64

/-- What the 26 bits of a `b` mean to the CPU: a signed distance in words. -/
def distance (word : Nat) : Int :=
  if word % 2 ^ 26 < 2 ^ 25 then (word % 2 ^ 26 : Int) * 4 else ((word % 2 ^ 26 : Int) - 2 ^ 26) * 4

/-- `branch` never panics. What it returns is a `b` (5 in its top 6 bits) whose distance leads from
`src` exactly to `dst`. It refuses only addresses that aren't aligned, and a distance no `b` has. -/
theorem branch_spec (src dst : U64) :
    branch src dst ⦃ r => match r with
      | some w => w.val / 2 ^ 26 = 5 ∧ (src.val : Int) + distance w.val = dst.val
      | none => src.val % 4 ≠ 0 ∨ dst.val % 4 ≠ 0 ∨
          (dst.val : Int) - src.val < -2 ^ 27 ∨ 2 ^ 27 ≤ (dst.val : Int) - src.val ⦄ := by
  unfold branch distance
  simp only [arm64.B, arm64.HALF]
  step*
  all_goals simp_all
  all_goals scalar_tac

/-- `u64::MAX` as the model spells it. -/
theorem max_eq : core.num.U64.MAX = 18446744073709551615#u64 := by rfl

/-- `branch_target` never panics, and is where the CPU goes from a `b` at `src`, or `None` for
another instruction or a target outside 64 bits. -/
theorem branch_target_spec (src : U64) (word : U32) :
    branch_target src word ⦃ r => match r with
      | some dst => word.val / 2 ^ 26 = 5 ∧ (dst.val : Int) = src.val + distance word.val
      | none => word.val / 2 ^ 26 ≠ 5 ∨ (src.val : Int) + distance word.val < 0 ∨
          2 ^ 64 ≤ (src.val : Int) + distance word.val ⦄ := by
  unfold branch_target distance
  rw [max_eq]
  simp only [arm64.HALF, arm64.DISTANCES]
  step*
  all_goals simp_all
  all_goals scalar_tac

/-- A branch written for a target is read back as that target. -/
theorem branch_round_trip (src dst : U64) :
    (do
      let r ← branch src dst
      match r with
      | some w => branch_target src w
      | none => ok (some dst)) ⦃ r => r = some dst ⦄ := by
  step with branch_spec as ⟨r, hr⟩
  split
  · rename_i w
    step with branch_target_spec as ⟨t, ht⟩
    obtain ⟨h5, hd⟩ := hr
    split at ht
    · rename_i d
      have : d.val = dst.val := by omega
      simp [UScalar.eq_of_val_eq this]
    · have := dst.hBounds
      simp at this
      omega
  · simp

/-- `thread_pointer_read` never panics, and accepts exactly the instructions `mrs xN, TPIDR_EL0`
(0xd53bd040 with `N` in the low 5 bits) for the registers 0 to 30, with that `N`. -/
theorem thread_pointer_read_spec (word : U32) :
    thread_pointer_read word ⦃ r => match r with
      | some n => n.val ≤ 30 ∧ word.val = 0xd53bd040 + n.val
      | none => ∀ n ≤ 30, word.val ≠ 0xd53bd040 + n ⦄ := by
  unfold thread_pointer_read
  simp only [arm64.READ]
  step*

end simee.elfmath
