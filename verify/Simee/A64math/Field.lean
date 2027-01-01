/-
Proofs about `crates/emu-a64math`'s `field.rs`, the signed word offsets of the arm64 branches
(docs/verification.md). The translator writes every one through these functions.
-/
import Aeneas
import Simee.A64math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.a64math

theorem and26 (x : U32) : (x &&& 67108863#u32).val = x.val % 67108864 := by
  rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 26

theorem and19 (x : U32) : (x &&& 524287#u32).val = x.val % 524288 := by
  rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 19

theorem and14 (x : U32) : (x &&& 16383#u32).val = x.val % 16384 := by
  rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 14

/-- A signed 32-bit number as an unsigned one is the same number modulo 2^32, so its low bits are its
value modulo a power of two. -/
theorem low_bits (w : I32) (k : Nat) (hk : k ≤ 32) :
    ((IScalar.hcast .U32 w).val % 2 ^ k : Nat) = ((w.val % 2 ^ k : Int)).toNat := by
  rw [IScalar.hcast_val_eq]
  have h32 : (2 : Int) ^ 32 = 2 ^ (32 - k) * 2 ^ k := by
    rw [← pow_add]; congr 1; omega
  simp only [UScalarTy.numBits]
  have : 0 < (2 : Int) ^ k := by positivity
  have : 0 < (2 : Int) ^ (32 - k) := by positivity
  zify
  rw [Int.toNat_of_nonneg (Int.emod_nonneg _ (by positivity)), Int.toNat_of_nonneg (Int.emod_nonneg _ (by positivity))]
  rw [show (2 : Int) ^ 32 = 2 ^ (32 - k) * 2 ^ k from h32]
  exact Int.emod_emod_of_dvd _ (Dvd.intro_left _ rfl)

/-- An unsigned number below 2^31 is the same number as a signed one. -/
theorem hcast_small (f : U32) (h : f.val < 2147483648) : (UScalar.hcast .I32 f).val = f.val := by
  rw [UScalar.hcast_val_eq]
  simp only [IScalarTy.numBits]
  exact Int.bmod_eq_of_le (by omega) (by omega)

/-- `branch26` never panics. It has a field for exactly the offsets 26 bits hold, and the field is
the offset modulo 2^26. -/
theorem branch26_spec (words : I32) :
    field.branch26 words ⦃ r =>
      match r with
      | some f => -33554432 ≤ words.val ∧ words.val < 33554432 ∧ f.val < 67108864 ∧
          (f.val : Int) = words.val % 67108864
      | none => words.val < -33554432 ∨ 33554432 ≤ words.val ⦄ := by
  unfold field.branch26
  split
  · split
    · step*
      have e := low_bits words 26 (by omega)
      simp only [show (2 : Nat) ^ 26 = 67108864 from rfl, show (2 : Int) ^ 26 = 67108864 from rfl] at e
      rw [and26, i_post] at i1_post
      have : i1.val = (words.val % 67108864).toNat := by rw [i1_post, e]
      have : (0 : Int) ≤ words.val % 67108864 := Int.emod_nonneg _ (by positivity)
      refine ⟨by scalar_tac, by scalar_tac, by omega, by omega⟩
    · simp only [spec_ok]
      scalar_tac
  · simp only [spec_ok]
    scalar_tac

/-- `unbranch26` never panics, and reads the field's low 26 bits as a signed number. -/
theorem unbranch26_spec (g : U32) :
    field.unbranch26 g ⦃ r =>
      (r.val = if g.val % 67108864 ≥ 33554432 then (g.val % 67108864 : Int) - 67108864 else (g.val % 67108864 : Int)) ∧
      -33554432 ≤ r.val ∧ r.val < 33554432 ⦄ := by
  unfold field.unbranch26
  step*
  all_goals
    have hf : f.val = g.val % 67108864 := by rw [f_post, and26]
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    scalar_tac
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    split
    · refine ⟨by scalar_tac, by scalar_tac, by scalar_tac⟩
    · scalar_tac
  · have hi : (UScalar.hcast .I32 f).val = f.val := hcast_small f (by omega)
    have : f.val < 33554432 := by scalar_tac
    split
    · omega
    · refine ⟨by omega, by omega, by omega⟩

/-- What `branch26` writes, `unbranch26` reads back as the offset. -/
theorem branch26_round_trip (words : I32) (f : U32) (h : field.branch26 words = ok (some f)) :
    field.unbranch26 f ⦃ r => r = words ⦄ := by
  have hs := branch26_spec words
  rw [h] at hs
  simp only [spec_ok] at hs
  obtain ⟨h1, h2, h3, h4⟩ := hs
  apply spec_mono (unbranch26_spec f)
  intro r hr
  obtain ⟨hr, _, _⟩ := hr
  apply IScalar.eq_of_val_eq
  rw [hr]
  split <;> omega

/-- `branch19` never panics. It has a field for exactly the offsets 19 bits hold, and the field is
the offset modulo 2^19. -/
theorem branch19_spec (words : I32) :
    field.branch19 words ⦃ r =>
      match r with
      | some f => -262144 ≤ words.val ∧ words.val < 262144 ∧ f.val < 524288 ∧
          (f.val : Int) = words.val % 524288
      | none => words.val < -262144 ∨ 262144 ≤ words.val ⦄ := by
  unfold field.branch19
  split
  · split
    · step*
      have e := low_bits words 19 (by omega)
      simp only [show (2 : Nat) ^ 19 = 524288 from rfl, show (2 : Int) ^ 19 = 524288 from rfl] at e
      rw [and19, i_post] at i1_post
      have : i1.val = (words.val % 524288).toNat := by rw [i1_post, e]
      have : (0 : Int) ≤ words.val % 524288 := Int.emod_nonneg _ (by positivity)
      refine ⟨by scalar_tac, by scalar_tac, by omega, by omega⟩
    · simp only [spec_ok]
      scalar_tac
  · simp only [spec_ok]
    scalar_tac

/-- `unbranch19` never panics, and reads the field's low 19 bits as a signed number. -/
theorem unbranch19_spec (g : U32) :
    field.unbranch19 g ⦃ r =>
      (r.val = if g.val % 524288 ≥ 262144 then (g.val % 524288 : Int) - 524288 else (g.val % 524288 : Int)) ∧
      -262144 ≤ r.val ∧ r.val < 262144 ⦄ := by
  unfold field.unbranch19
  step*
  all_goals
    have hf : f.val = g.val % 524288 := by rw [f_post, and19]
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    scalar_tac
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    split
    · refine ⟨by scalar_tac, by scalar_tac, by scalar_tac⟩
    · scalar_tac
  · have hi : (UScalar.hcast .I32 f).val = f.val := hcast_small f (by omega)
    have : f.val < 262144 := by scalar_tac
    split
    · omega
    · refine ⟨by omega, by omega, by omega⟩

/-- What `branch19` writes, `unbranch19` reads back as the offset. -/
theorem branch19_round_trip (words : I32) (f : U32) (h : field.branch19 words = ok (some f)) :
    field.unbranch19 f ⦃ r => r = words ⦄ := by
  have hs := branch19_spec words
  rw [h] at hs
  simp only [spec_ok] at hs
  obtain ⟨h1, h2, h3, h4⟩ := hs
  apply spec_mono (unbranch19_spec f)
  intro r hr
  obtain ⟨hr, _, _⟩ := hr
  apply IScalar.eq_of_val_eq
  rw [hr]
  split <;> omega

/-- `branch14` never panics. It has a field for exactly the offsets 14 bits hold, and the field is
the offset modulo 2^14. -/
theorem branch14_spec (words : I32) :
    field.branch14 words ⦃ r =>
      match r with
      | some f => -8192 ≤ words.val ∧ words.val < 8192 ∧ f.val < 16384 ∧
          (f.val : Int) = words.val % 16384
      | none => words.val < -8192 ∨ 8192 ≤ words.val ⦄ := by
  unfold field.branch14
  split
  · split
    · step*
      have e := low_bits words 14 (by omega)
      simp only [show (2 : Nat) ^ 14 = 16384 from rfl, show (2 : Int) ^ 14 = 16384 from rfl] at e
      rw [and14, i_post] at i1_post
      have : i1.val = (words.val % 16384).toNat := by rw [i1_post, e]
      have : (0 : Int) ≤ words.val % 16384 := Int.emod_nonneg _ (by positivity)
      refine ⟨by scalar_tac, by scalar_tac, by omega, by omega⟩
    · simp only [spec_ok]
      scalar_tac
  · simp only [spec_ok]
    scalar_tac

/-- `unbranch14` never panics, and reads the field's low 14 bits as a signed number. -/
theorem unbranch14_spec (g : U32) :
    field.unbranch14 g ⦃ r =>
      (r.val = if g.val % 16384 ≥ 8192 then (g.val % 16384 : Int) - 16384 else (g.val % 16384 : Int)) ∧
      -8192 ≤ r.val ∧ r.val < 8192 ⦄ := by
  unfold field.unbranch14
  step*
  all_goals
    have hf : f.val = g.val % 16384 := by rw [f_post, and14]
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    scalar_tac
  · have hi : i.val = f.val := by rw [i_post, hcast_small f (by omega)]
    split
    · refine ⟨by scalar_tac, by scalar_tac, by scalar_tac⟩
    · scalar_tac
  · have hi : (UScalar.hcast .I32 f).val = f.val := hcast_small f (by omega)
    have : f.val < 8192 := by scalar_tac
    split
    · omega
    · refine ⟨by omega, by omega, by omega⟩

/-- What `branch14` writes, `unbranch14` reads back as the offset. -/
theorem branch14_round_trip (words : I32) (f : U32) (h : field.branch14 words = ok (some f)) :
    field.unbranch14 f ⦃ r => r = words ⦄ := by
  have hs := branch14_spec words
  rw [h] at hs
  simp only [spec_ok] at hs
  obtain ⟨h1, h2, h3, h4⟩ := hs
  apply spec_mono (unbranch14_spec f)
  intro r hr
  obtain ⟨hr, _, _⟩ := hr
  apply IScalar.eq_of_val_eq
  rw [hr]
  split <;> omega

end simee.a64math
