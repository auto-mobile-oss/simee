/-
Proofs about `crates/emu-elfmath`'s `arm64.rs`, the instructions a loader writes and replaces
(docs/verification.md).
-/
import Simee.Elfmath.Image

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

/-- `cache_type_read` never panics, and accepts exactly the instructions `mrs xN, CTR_EL0`
(0xd53b0020 with `N` in the low 5 bits) for the registers 0 to 30, with that `N`. -/
theorem cache_type_read_spec (word : U32) :
    cache_type_read word ⦃ r => match r with
      | some n => n.val ≤ 30 ∧ word.val = 0xd53b0020 + n.val
      | none => ∀ n ≤ 30, word.val ≠ 0xd53b0020 + n ⦄ := by
  unfold cache_type_read
  simp only [arm64.CACHES]
  step*

/-- `foreign` never panics. It names exactly the instructions `msr TPIDR_EL0, xN`, `svc #n`, and
`mrs xN, TPIDR_EL0` and `mrs xN, CTR_EL0` for the registers 0 to 30, and lets every other one stay. -/
theorem foreign_spec (word : U32) :
    foreign word ⦃ r => match r with
      | some .Write => ∃ n < 32, word.val = 0xd51bd040 + n
      | some .Call => ∃ n < 2 ^ 16, word.val = 0xd4000001 + 32 * n
      | some (.Read n) => n.val ≤ 30 ∧ word.val = 0xd53bd040 + n.val
      | some (.Caches n) => n.val ≤ 30 ∧ word.val = 0xd53b0020 + n.val
      | none => (∀ n < 32, word.val ≠ 0xd51bd040 + n) ∧ (∀ n < 2 ^ 16, word.val ≠ 0xd4000001 + 32 * n) ∧
          (∀ n ≤ 30, word.val ≠ 0xd53bd040 + n) ∧ ∀ n ≤ 30, word.val ≠ 0xd53b0020 + n ⦄ := by
  obtain ⟨o, ho, hm⟩ := run_ok (thread_pointer_read_spec word)
  obtain ⟨o1, ho1, hm1⟩ := run_ok (cache_type_read_spec word)
  -- What is left once the word is neither a write nor a call.
  have rest : (∀ n < 32, word.val ≠ 0xd51bd040 + n) → (∀ n < 2 ^ 16, word.val ≠ 0xd4000001 + 32 * n) →
      (do
        let o ← arm64.thread_pointer_read word
        match o with
        | none =>
          let o1 ← arm64.cache_type_read word
          match o1 with
          | none => ok none
          | some n => ok (some (arm64.Foreign.Caches n))
        | some n => ok (some (arm64.Foreign.Read n))) ⦃ r => match r with
      | some .Write => ∃ n < 32, word.val = 0xd51bd040 + n
      | some .Call => ∃ n < 2 ^ 16, word.val = 0xd4000001 + 32 * n
      | some (.Read n) => n.val ≤ 30 ∧ word.val = 0xd53bd040 + n.val
      | some (.Caches n) => n.val ≤ 30 ∧ word.val = 0xd53b0020 + n.val
      | none => (∀ n < 32, word.val ≠ 0xd51bd040 + n) ∧ (∀ n < 2 ^ 16, word.val ≠ 0xd4000001 + 32 * n) ∧
          (∀ n ≤ 30, word.val ≠ 0xd53bd040 + n) ∧ ∀ n ≤ 30, word.val ≠ 0xd53b0020 + n ⦄ := by
    intro h1 h2
    rw [ho, Aeneas.Std.bind_ok]
    cases o with
    | none =>
      simp only [ho1, Aeneas.Std.bind_ok]
      cases o1 with
      | none => simpa using ⟨h1, h2, hm, hm1⟩
      | some n => simpa using hm1
    | some n => simpa using hm
  unfold foreign
  simp only [arm64.WRITE, arm64.CALL]
  obtain ⟨q, hq, hqv⟩ := run_ok (U32.div_spec word (y := 2097152#u32) (by simp))
  obtain ⟨c, hc, hcv⟩ := run_ok (U32.div_spec 3556769793#u32 (y := 2097152#u32) (by simp))
  obtain ⟨m, hm', hmv⟩ := run_ok (U32.rem_spec word (y := 32#u32) (by simp))
  have hqv' : q.val = word.val / 2097152 := by simpa using hqv
  have hcv' : c.val = 1696 := by simpa using hcv
  have hmv' : m.val = word.val % 32 := by simpa using hmv
  simp only [hq, hc, hm', Aeneas.Std.bind_ok]
  by_cases hw : word ≥ 3575369792#u32
  · have hw' : 3575369792 ≤ word.val := by scalar_tac
    obtain ⟨d, hd, hdv⟩ := run_ok (U32.sub_spec (x := word) (y := 3575369792#u32) (by scalar_tac))
    have hdv' : d.val = word.val - 3575369792 := by scalar_tac
    simp only [hw, ite_true, hd, Aeneas.Std.bind_ok]
    by_cases h32 : d < 32#u32
    · simp only [h32, ite_true, spec_ok]
      exact ⟨d.val, by scalar_tac, by omega⟩
    · have h32' : 32 ≤ d.val := by scalar_tac
      have hne : ¬ q = c := fun h => by have : q.val = c.val := by rw [h]
                                        omega
      simp only [h32, hne, ite_false]
      exact rest (fun n hn => by omega) (fun n hn => by omega)
  · have hw' : word.val < 3575369792 := by scalar_tac
    simp only [hw, ite_false]
    by_cases hqc : q = c
    · have h5 : word.val / 2097152 = 1696 := by rw [← hqv', hqc, hcv']
      simp only [hqc, ite_true]
      by_cases h1 : m = 1#u32
      · have h1' : word.val % 32 = 1 := by rw [← hmv', h1]; rfl
        simp only [h1, ite_true, spec_ok]
        exact ⟨(word.val - 0xd4000001) / 32, by omega, by omega⟩
      · have h1' : word.val % 32 ≠ 1 := by rw [← hmv']; scalar_tac
        simp only [h1, ite_false]
        exact rest (fun n hn => by omega) (fun n hn => by omega)
    · have h5 : word.val / 2097152 ≠ 1696 := by
        rw [← hqv', ← hcv']; intro h; exact hqc (UScalar.eq_of_val_eq h)
      simp only [hqc, ite_false]
      exact rest (fun n hn => by omega) (fun n hn => by omega)

end simee.elfmath
