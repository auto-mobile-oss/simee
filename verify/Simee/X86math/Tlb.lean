/-
Proofs about `crates/emu-x86math`'s `tlb.rs`, the software TLB's check (docs/verification.md).

The guest picks every address and size, and a table has any of the sizes `tlb_mask` allows.
-/
import Aeneas
import Simee.X86math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.x86math

/-! ## Finding a slot -/

/-- `tlb_mask` never panics, and has a mask for exactly the powers of two from 256 to 2,048. -/
theorem tlb_mask_spec (slots : U32) :
    tlb.tlb_mask slots ⦃ r =>
      match r with
      | some m => (∃ k, 8 ≤ k ∧ k ≤ 11 ∧ slots.val = 2 ^ k) ∧ m.val = (slots.val - 1) * 32
      | none => ¬ ∃ k, 8 ≤ k ∧ k ≤ 11 ∧ slots.val = 2 ^ k ⦄ := by
  unfold tlb.tlb_mask
  simp only [tlb.ENTRY]
  have no (h8 : slots.val ≠ 256) (h9 : slots.val ≠ 512) (h10 : slots.val ≠ 1024) (h11 : slots.val ≠ 2048) :
      ¬ ∃ k, 8 ≤ k ∧ k ≤ 11 ∧ slots.val = 2 ^ k := by
    rintro ⟨k, h1, h2, h⟩
    have : k = 8 ∨ k = 9 ∨ k = 10 ∨ k = 11 := by omega
    rcases this with rfl | rfl | rfl | rfl <;> simp at h <;> omega
  split
  · step*
    exact ⟨⟨8, by decide, by decide, by scalar_tac⟩, by scalar_tac⟩
  split
  · step*
    exact ⟨⟨9, by decide, by decide, by scalar_tac⟩, by scalar_tac⟩
  split
  · step*
    exact ⟨⟨10, by decide, by decide, by scalar_tac⟩, by scalar_tac⟩
  split
  · step*
    exact ⟨⟨11, by decide, by decide, by scalar_tac⟩, by scalar_tac⟩
  · simp only [spec_ok]
    apply no <;> scalar_tac

/-- Masking with a table's mask keeps the slot number, times 32. -/
theorem and_mask (x k : Nat) : x &&& ((2 ^ k - 1) * 32) = (x / 32 % 2 ^ k) * 32 := by
  rw [← Nat.and_two_pow_sub_one_eq_mod, show (32 : Nat) = 2 ^ 5 from rfl, ← Nat.shiftLeft_eq,
    ← Nat.shiftLeft_eq, ← Nat.shiftRight_eq_div_pow]
  apply Nat.eq_of_testBit_eq
  intro i
  by_cases h : 5 ≤ i
  · simp [Nat.testBit_shiftLeft, Nat.testBit_shiftRight, Nat.testBit_and, h, Nat.add_sub_cancel' h, Bool.and_comm]
  · simp [Nat.testBit_shiftLeft, Nat.testBit_and, h]

/-- `tlb_offset` never panics. For every table size it is the offset of the 32-byte slot whose
number is the page's, modulo the number of slots, so the slot is inside the table. -/
theorem tlb_offset_spec (va : U64) (slots m : U32) (hm : tlb.tlb_mask slots = ok (some m)) :
    tlb.tlb_offset va m ⦃ r => r.val = va.val / 4096 % slots.val * 32 ∧ r.val + 32 ≤ slots.val * 32 ⦄ := by
  have h := tlb_mask_spec slots
  rw [hm] at h
  simp only [spec_ok] at h
  obtain ⟨⟨k, hk1, hk2, hs⟩, hm⟩ := h
  unfold tlb.tlb_offset
  step as ⟨i, hi⟩
  · simp [tlb.INDEX_SHIFT]
  step as ⟨i1, hi1⟩
  simp only [UScalar.val_and, hm, hs, and_mask]
  have e : i1.val / 32 % 2 ^ k = va.val / 4096 % 2 ^ k := by
    have : i1.val = va.val / 128 % 2 ^ 32 := by
      simp [hi1, hi, tlb.INDEX_SHIFT, UScalar.cast_val_eq, Nat.shiftRight_eq_div_pow]
    rw [this]
    have : k = 8 ∨ k = 9 ∨ k = 10 ∨ k = 11 := by omega
    rcases this with rfl | rfl | rfl | rfl <;> omega
  have : va.val / 4096 % 2 ^ k < 2 ^ k := Nat.mod_lt _ (Nat.two_pow_pos k)
  rw [e]
  omega

/-! ## The check -/

/-- `page_tag` never panics, and is the address of `va`'s page. -/
theorem page_tag_spec (va : U64) : tlb.page_tag va ⦃ t => t.val = va.val / 4096 * 4096 ⦄ := by
  unfold tlb.page_tag
  have := Nat.mod_le va.val 4096
  step*
  all_goals simp only [tlb.PAGE, UScalar.ofNatCore_val_eq] at *
  all_goals omega

/-- `check_limit` never panics, and refuses exactly the sizes that aren't 1 to 4,096 bytes. -/
theorem check_limit_spec (size : U32) :
    tlb.check_limit size ⦃ r =>
      match r with
      | some l => 1 ≤ size.val ∧ l.val + size.val = 4096
      | none => size.val = 0 ∨ 4096 < size.val ⦄ := by
  unfold tlb.check_limit
  step*
  scalar_tac

/-- An exclusive or is less than a page exactly when both are in one page. -/
theorem xor_page (a b : Nat) : (a ^^^ b) / 4096 = 0 ↔ a / 4096 = b / 4096 := by
  rw [show (4096 : Nat) = 2 ^ 12 from rfl, ← Nat.shiftRight_eq_div_pow, ← Nat.shiftRight_eq_div_pow,
    ← Nat.shiftRight_eq_div_pow, Nat.shiftRight_xor_distrib, Nat.xor_eq_zero_iff]

theorem xor_offset (a b : Nat) (hb : b % 4096 = 0) : (a ^^^ b) % 4096 = a % 4096 := by
  have := @Nat.xor_mod_two_pow a b 12
  simp only [show (2 : Nat) ^ 12 = 4096 from rfl, hb, Nat.xor_zero] at this
  exact this

/-- With any tag at all, a check that passes is for an address in the page the tag is in. -/
theorem check_page (tag va : U64) (limit : U32) (hl : limit.val < 4096) :
    tlb.check tag va limit ⦃ r => ∀ o, r = some o → va.val / 4096 = tag.val / 4096 ⦄ := by
  unfold tlb.check
  step as ⟨x, hx⟩
  step as ⟨i, hi⟩
  split
  · step*
    rw [← xor_page, ← UScalar.val_xor, ← hx]
    have : x.val ≤ i.val := by scalar_tac
    simp [hi] at this
    omega
  · simp

/-- The check never panics. With the tag of `page`'s page, it passes exactly when the `size` bytes
from `va` all lie in that page, and then gives `va`'s offset in it. -/
theorem check_spec (page tag va : U64) (size limit : U32) (ht : tlb.page_tag page = ok tag)
    (hl : tlb.check_limit size = ok (some limit)) :
    tlb.check tag va limit ⦃ r =>
      match r with
      | some o => va.val / 4096 = page.val / 4096 ∧ va.val % 4096 + size.val ≤ 4096 ∧ o.val = va.val % 4096
      | none => ¬ (va.val / 4096 = page.val / 4096 ∧ va.val % 4096 + size.val ≤ 4096) ⦄ := by
  have h1 := page_tag_spec page
  have h2 := check_limit_spec size
  rw [ht] at h1
  rw [hl] at h2
  simp only [spec_ok] at h1 h2
  unfold tlb.check
  step as ⟨x, hx⟩
  step as ⟨i, hi⟩
  have hp := xor_page va.val tag.val
  have ho := xor_offset va.val tag.val (by omega)
  rw [← UScalar.val_xor, ← hx] at hp ho
  have hi' : i.val = limit.val := by simp [hi]
  split
  · rename_i h
    have : x.val ≤ i.val := by scalar_tac
    step as ⟨o, hoo⟩
    have : o.val = x.val := by
      simp only [hoo, UScalar.cast_val_eq, UScalarTy.U32_numBits_eq]
      omega
    refine ⟨?_, ?_, ?_⟩ <;> omega
  · rename_i h
    have : ¬ x.val ≤ i.val := by scalar_tac
    simp only [spec_ok]
    rintro ⟨h3, h4⟩
    omega

/-- `empty_tag` never panics. -/
theorem empty_tag_spec (slot : U32) :
    tlb.empty_tag slot ⦃ t => t.val = if slot.val = 0 then 18446744073709551615 else 0 ⦄ := by
  unfold tlb.empty_tag
  split
  · simp_all [core.num.U64.MAX, U64.rMax]
  · have : slot.val ≠ 0 := by scalar_tac
    simp [this]

/-- An empty slot refuses every access that looks in it, for every table size: no address whose
slot is `slot` passes the check with `empty_tag slot`. -/
theorem empty_slot_refuses (tag va : U64) (slots m slot offset size limit : U32)
    (hm : tlb.tlb_mask slots = ok (some m)) (ho : tlb.tlb_offset va m = ok offset)
    (hs : offset.val = slot.val * 32) (ht : tlb.empty_tag slot = ok tag)
    (hl : tlb.check_limit size = ok (some limit)) :
    tlb.check tag va limit ⦃ r => r = none ⦄ := by
  have h1 := tlb_offset_spec va slots m hm
  have h2 := check_limit_spec size
  have h3 := tlb_mask_spec slots
  have h4 := empty_tag_spec slot
  rw [ho] at h1
  rw [hl] at h2
  rw [hm] at h3
  rw [ht] at h4
  simp only [spec_ok] at h1 h2 h3 h4
  obtain ⟨⟨k, hk1, hk2, hk⟩, _⟩ := h3
  have hk' : k = 8 ∨ k = 9 ∨ k = 10 ∨ k = 11 := by omega
  apply spec_mono (check_page tag va limit (by omega))
  intro r hr
  cases r with
  | none => rfl
  | some o =>
    exfalso
    have := hr o rfl
    split at h4 <;> rcases hk' with rfl | rfl | rfl | rfl <;> simp only [hk, h4] at * <;> omega

/-- Why an empty tag depends on its slot: whatever the tag, some access passes it (the byte at that
address), so no value marks an entry empty by itself. -/
theorem every_tag_passes (tag : U64) (limit : U32) : tlb.check tag tag limit ⦃ r => r ≠ none ⦄ := by
  unfold tlb.check
  step as ⟨x, hx⟩
  step as ⟨i, hi⟩
  have : x.val = 0 := by simp [hx]
  split
  · step*
  · scalar_tac

theorem xor_ones (a : Nat) (h : a < 2 ^ 64) : a ^^^ (2 ^ 64 - 1) = 2 ^ 64 - 1 - a := by
  have h1 := congrArg BitVec.toNat (BitVec.xor_allOnes (x := BitVec.ofNat 64 a))
  rw [BitVec.toNat_xor, BitVec.toNat_not, BitVec.toNat_allOnes, BitVec.toNat_ofNat, Nat.mod_eq_of_lt h] at h1
  exact h1

/-- What a tag of all ones does pass: exactly the accesses in the last page that start at least
`size - 1` bytes into it. -/
theorem all_ones_passes (va : U64) (size limit : U32) (hl : tlb.check_limit size = ok (some limit)) :
    tlb.check core.num.U64.MAX va limit ⦃ r =>
      r ≠ none ↔ va.val / 4096 = 2 ^ 52 - 1 ∧ size.val ≤ va.val % 4096 + 1 ⦄ := by
  have h2 := check_limit_spec size
  rw [hl] at h2
  simp only [spec_ok] at h2
  unfold tlb.check
  step as ⟨x, hx⟩
  step as ⟨i, hi⟩
  have hi' : i.val = limit.val := by simp [hi]
  have hv := va.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hv
  have e : x.val = 18446744073709551615 - va.val := by
    rw [hx, UScalar.val_xor, show (core.num.U64.MAX).val = 2 ^ 64 - 1 by simp [core.num.U64.MAX, U64.rMax]]
    exact xor_ones _ hv
  split
  · have : x.val ≤ i.val := by scalar_tac
    step as ⟨o, ho⟩
    simp only [ne_eq, reduceCtorEq, not_false_eq_true, true_iff]
    omega
  · have : ¬ x.val ≤ i.val := by scalar_tac
    simp only [spec_ok, ne_eq, not_true_eq_false, false_iff]
    omega

end simee.x86math
