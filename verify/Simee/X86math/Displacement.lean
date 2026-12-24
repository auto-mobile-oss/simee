/-
Proofs about `crates/emu-x86math`'s `displacement.rs`, 32-bit branch displacements
(docs/verification.md).
-/
import Aeneas
import Simee.X86math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.x86math

/-- `displacement` never panics. What it returns reaches the target: added to the address after the
4 bytes at `at`, it gives `to` exactly. It refuses only a distance no 32-bit displacement has. -/
theorem displacement_spec (at' to' : U64) :
    displacement.displacement at' to' ⦃ r =>
      match r with
      | some d => (at'.val : Int) + 4 + d.val = to'.val
      | none => ∀ d : I32, (at'.val : Int) + 4 + d.val ≠ to'.val ⦄ := by
  unfold displacement.displacement
  split
  · have hle : at'.val ≤ to'.val := by scalar_tac
    step as ⟨a, ha⟩
    split
    · step with UScalar.hcast_inBounds_spec as ⟨i, hi⟩
      step as ⟨i1, hi1⟩
      step with IScalar.cast_inBounds_spec as ⟨i2, hi2⟩
      · scalar_tac
      omega
    · simp only [spec_ok]
      intro d
      scalar_tac
  · have hlt : to'.val < at'.val := by scalar_tac
    step as ⟨b, hb⟩
    split
    · step with UScalar.hcast_inBounds_spec as ⟨i, hi⟩
      step as ⟨i1, hi1⟩
      step as ⟨i2, hi2⟩
      step with IScalar.cast_inBounds_spec as ⟨i3, hi3⟩
      · scalar_tac
      omega
    · simp only [spec_ok]
      intro d
      scalar_tac

/-- `patch` never panics. What it returns reaches the target from a multiple of 4, so its 4 bytes
are inside one 64-byte line, and it refuses only another `at`, or a distance out of reach. -/
theorem patch_spec (at' to' : U64) :
    displacement.patch at' to' ⦃ r =>
      match r with
      | some d => (at'.val : Int) + 4 + d.val = to'.val ∧ at'.val % 4 = 0 ∧ at'.val % 64 + 4 ≤ 64
      | none => at'.val % 4 ≠ 0 ∨ ∀ d : I32, (at'.val : Int) + 4 + d.val ≠ to'.val ⦄ := by
  unfold displacement.patch
  step as ⟨i, hi⟩
  split
  · have : i.val = 0 := by scalar_tac
    apply spec_mono (displacement_spec at' to')
    intro r hr
    cases r with
    | none => exact Or.inr hr
    | some d => exact ⟨hr, by omega, by omega⟩
  · have : i.val ≠ 0 := by scalar_tac
    simp only [spec_ok]
    left
    omega

/-- `align_padding` never panics. It is less than 4 bytes, and puts the displacement after an opcode
of `opcode` bytes at a multiple of 4. -/
theorem align_padding_spec (at' opcode : U32) :
    displacement.align_padding at' opcode ⦃ n => n.val < 4 ∧ (at'.val + n.val + opcode.val) % 4 = 0 ⦄ := by
  unfold displacement.align_padding
  step*
  omega

end simee.x86math
