/-
Proofs about `crates/emu-x86math`'s `lines.rs`, which 64-byte lines of a page a range of bytes
touches (docs/verification.md). A guest or a device picks every address and length.
-/
import Aeneas
import Simee.X86math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.x86math

/-- `page_piece` never panics, and is how much of the range lies in `at`'s page: at least a byte of
one that isn't empty, so a caller that steps by it ends. -/
theorem page_piece_spec (at' len : U64) :
    lines.page_piece at' len ⦃ n => n.val = min len.val (4096 - at'.val % 4096) ∧ (0 < len.val → 0 < n.val) ⦄ := by
  unfold lines.page_piece
  step*

/-- `line_mask` never panics, and bit `k` is set exactly when some byte of the range is in line `k`
of the page `at` is in. No bit is set for a byte past the page's end. -/
theorem line_mask_spec (at' len : U64) :
    lines.line_mask at' len ⦃ r => ∀ k, r.val.testBit k = true ↔
      ∃ p, at'.val ≤ p ∧ p < at'.val + len.val ∧ p / 4096 = at'.val / 4096 ∧ p % 4096 / 64 = k ⦄ := by
  unfold lines.line_mask
  simp only [lines.LINE]
  step with page_piece_spec as ⟨n, hn, hn0⟩
  split
  · have : n.val = 0 := by scalar_tac
    simp only [spec_ok]
    intro k
    simp only [UScalar.ofNatCore_val_eq, Nat.zero_testBit, Bool.false_eq_true, false_iff]
    rintro ⟨p, h1, h2, h3, h4⟩
    omega
  · have hn1 : 0 < n.val := by scalar_tac
    step as ⟨i, hi⟩
    step as ⟨first, hf⟩
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    step as ⟨last, hl⟩
    step as ⟨i3, hi3, hb3⟩
    step as ⟨i4, hi4⟩
    step as ⟨i5, hi5, hb5⟩
    intro k
    have e : U64.rMax = 2 ^ 64 - 1 := by simp [U64.rMax]
    have hs : U64.size = 2 ^ 64 := by simp [U64.size_def, U64.numBits_def]
    rw [UScalar.val_and, Nat.testBit_and, hi3, hi5, e, hs, Nat.testBit_mod_two_pow, Nat.testBit_shiftLeft,
      Nat.testBit_shiftRight, Nat.testBit_two_pow_sub_one, Nat.testBit_two_pow_sub_one]
    simp only [Bool.and_eq_true, decide_eq_true_eq]
    constructor
    · rintro ⟨⟨h1, h2, h3⟩, h4⟩
      -- the first byte of the range that is in line `k`
      refine ⟨at'.val / 4096 * 4096 + max (at'.val % 4096) (64 * k), ?_, ?_, ?_, ?_⟩ <;> omega
    · rintro ⟨p, h1, h2, h3, h4⟩
      omega

end simee.x86math
