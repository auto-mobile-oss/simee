/-
Proofs about `crates/emu-a64math`'s `tlb.rs`, the software TLB's slots and check (docs/verification.md).

The guest picks every address and size.
-/
import Aeneas
import Simee.A64math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.a64math

theorem pages_val : tlb.PAGES.val = 256 := by
  unfold tlb.PAGES
  rfl

theorem usize64 : UScalar.size UScalarTy.U64 = 18446744073709551616 := by simp [U64.size, U64.numBits]

theorem one64 : (1#u64).val = 1 := by simp

theorem p64 : (2 : Nat) ^ UScalarTy.U64.numBits = 18446744073709551616 := by simp

theorem u64_numBits : (2 : Nat) ^ U64.numBits = 18446744073709551616 := by simp [U64.numBits]

/-- `page_index` never panics, and is the address's page number modulo the table's 256 slots. -/
theorem page_index_spec (address : U64) :
    tlb.page_index address ⦃ r => r.val = address.val / 4096 % 256 ⦄ := by
  unfold tlb.page_index
  step*
  all_goals simp only [pages_val] at *
  · omega
  · have h : i.val = address.val / 4096 := by
      simp [i_post, Nat.shiftRight_eq_div_pow]
    have h1 : i1.val = i.val % 4294967296 := by
      simp [i1_post, UScalar.cast_val_eq, UScalarTy.U32_numBits_eq]
    omega

/-- `empty_page` never panics. What it holds is a page of another slot than the slot's own, and not
the slot whose number is the complement of its own either. -/
theorem empty_page_spec (slot : U32) :
    tlb.empty_page slot ⦃ r =>
      ∃ o : Nat, o < 256 ∧ o ≠ slot.val % 256 ∧ o ≠ 255 - slot.val % 256 ∧ r.val = o * 4096 ⦄ := by
  unfold tlb.empty_page
  step*
  all_goals simp only [pages_val] at *
  · scalar_tac
  · scalar_tac
  · scalar_tac
  · scalar_tac
  · split
    · rename_i hn
      have hn' : next.val = i2.val := by rw [hn]
      step*
      all_goals simp only [pages_val] at *
      · scalar_tac
      · have h3 : i3.val = other.val := by
          simp [i3_post, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
          omega
        refine ⟨other.val, by omega, by omega, by omega, ?_⟩
        simp only [Nat.shiftLeft_eq, U64.size, u64_numBits, h3] at r_post
        omega
    · rename_i hn
      have hn' : next.val ≠ i2.val := fun e => hn (UScalar.eq_of_val_eq e)
      step*
      have h3 : i3.val = next.val := by
        simp [i3_post, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
        omega
      refine ⟨next.val, by omega, by omega, by omega, ?_⟩
      simp only [Nat.shiftLeft_eq, U64.size, u64_numBits, h3] at r_post
      omega

/-- The page of an exclusive or is the exclusive or of the pages. -/
theorem xor_div (a b : Nat) : (a ^^^ b) / 4096 = a / 4096 ^^^ b / 4096 := by
  rw [show (4096 : Nat) = 2 ^ 12 from rfl, ← Nat.shiftRight_eq_div_pow, ← Nat.shiftRight_eq_div_pow,
    ← Nat.shiftRight_eq_div_pow, Nat.shiftRight_xor_distrib]

theorem xor_offset (a b : Nat) (hb : b % 4096 = 0) : (a ^^^ b) % 4096 = a % 4096 := by
  have := @Nat.xor_mod_two_pow a b 12
  simp only [show (2 : Nat) ^ 12 = 4096 from rfl, hb, Nat.xor_zero] at this
  exact this

/-- `passes` never panics, for any tag and address: it passes exactly when the sum of their exclusive
or and the access's last byte, modulo 2^64, is within a page. -/
theorem passes_val (tag address : U64) (size : U32) (h1 : 1 ≤ size.val) :
    tlb.passes tag address size ⦃ r =>
      (r = true ↔ ((tag.val ^^^ address.val) + (size.val - 1)) % 18446744073709551616 < 4096) ⦄ := by
  unfold tlb.passes
  step*
  have hsz : size.val < 4294967296 := by scalar_tac
  have hx : i.val = tag.val ^^^ address.val := by rw [i_post, UScalar.val_xor]
  have h1v : i1.val = size.val := by
    simp [i1_post, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
    omega
  have h2v : i2.val = size.val - 1 := by
    simp only [i2_post, core.num.U64.wrapping_sub_val_eq, h1v, usize64, one64]
    omega
  have h3v : i3.val = (i.val + i2.val) % 18446744073709551616 := by
    simp only [i3_post, core.num.U64.wrapping_add_val_eq, usize64]
  have h4v : i4.val = i3.val / 4096 := by rw [i4_post, Nat.shiftRight_eq_div_pow]
  have hz : (i4 = 0#u64) ↔ i4.val = 0 := by
    constructor
    · intro h; rw [h]; rfl
    · intro h; exact UScalar.eq_of_val_eq (by simpa using h)
  rw [decide_eq_true_iff, hz, h4v, h3v, h2v, hx]
  omega

/-- The exclusive or of two pages' numbers in one slot has none of the slot's bits. -/
theorem xor_slot (a b : Nat) (h : a % 256 = b % 256) : (a ^^^ b) % 256 = 0 := by
  have := @Nat.xor_mod_two_pow a b 8
  simp only [show (2 : Nat) ^ 8 = 256 from rfl, h, Nat.xor_self] at this
  exact this

/-- `passes` never panics. For a tag that is a page's address, and an address in the same slot, it
passes exactly when the address is in that page and the `size` bytes end in it. -/
theorem passes_spec (tag address : U64) (size : U32) (ht : tag.val % 4096 = 0)
    (hs : tag.val / 4096 % 256 = address.val / 4096 % 256) (h1 : 1 ≤ size.val) (h2 : size.val ≤ 4096) :
    tlb.passes tag address size ⦃ r =>
      (r = true ↔ (tag.val / 4096 = address.val / 4096 ∧ address.val % 4096 + size.val ≤ 4096)) ⦄ := by
  apply spec_mono (passes_val tag address size h1)
  intro r hr
  rw [hr]
  have hlt : tag.val ^^^ address.val < 18446744073709551616 := by
    have := Nat.xor_lt_two_pow (n := 64) (x := tag.val) (y := address.val) (by have := tag.hBounds; simpa using this)
      (by have := address.hBounds; simpa using this)
    simpa using this
  have hdiv := xor_div tag.val address.val
  have hoff : (tag.val ^^^ address.val) % 4096 = address.val % 4096 := by
    rw [Nat.xor_comm]; exact xor_offset address.val tag.val ht
  generalize tag.val ^^^ address.val = x at hlt hdiv hoff
  by_cases hAB : tag.val / 4096 = address.val / 4096
  · rw [hAB, Nat.xor_self] at hdiv
    have : x = address.val % 4096 := by omega
    constructor
    · intro h; exact ⟨hAB, by omega⟩
    · intro h; omega
  · have hne : tag.val / 4096 ^^^ address.val / 4096 ≠ 0 := by
      intro h; exact hAB (Nat.xor_eq_zero_iff.mp h)
    have hm := xor_slot (tag.val / 4096) (address.val / 4096) hs
    generalize tag.val / 4096 ^^^ address.val / 4096 = h at hdiv hne hm
    constructor
    · intro h0; omega
    · intro h0; exact absurd h0.1 hAB

/-- In eight bits, two numbers whose exclusive or is all ones add up to 255. -/
theorem xor_255 : ∀ o < 256, ∀ s < 256, o ^^^ s = 255 → o + s = 255 := by
  decide +kernel

/-- `empty_page`'s page is passed by no access of an address that uses the slot, whatever its size
up to a page: the empty slot sends every access to the slow path. -/
theorem empty_never_passes (slot : U32) (address : U64) (size : U32)
    (hs : address.val / 4096 % 256 = slot.val % 256) (h1 : 1 ≤ size.val) (h2 : size.val ≤ 4096) :
    (do let t ← tlb.empty_page slot
        tlb.passes t address size) ⦃ r => r = false ⦄ := by
  apply spec_bind (empty_page_spec slot)
  intro t ⟨o, ho1, ho2, ho3, hto⟩
  apply spec_mono (passes_val t address size h1)
  intro r hr
  have hlt : t.val ^^^ address.val < 18446744073709551616 := by
    have := Nat.xor_lt_two_pow (n := 64) (x := t.val) (y := address.val) (by have := t.hBounds; simpa using this)
      (by have := address.hBounds; simpa using this)
    simpa using this
  have hdiv := xor_div t.val address.val
  have ht : t.val / 4096 = o := by omega
  have hmod : t.val % 4096 = 0 := by omega
  have hslot : (o ^^^ (address.val / 4096)) % 256 = o ^^^ (slot.val % 256) := by
    have := @Nat.xor_mod_two_pow o (address.val / 4096) 8
    simp only [show (2 : Nat) ^ 8 = 256 from rfl, Nat.mod_eq_of_lt ho1, hs] at this
    exact this
  have hne : o ^^^ (slot.val % 256) ≠ 0 := fun h => ho2 (Nat.xor_eq_zero_iff.mp h)
  have hne' : o ^^^ (slot.val % 256) ≠ 255 := fun h => ho3 (by have := xor_255 o ho1 (slot.val % 256) (by omega) h; omega)
  rw [ht] at hdiv
  generalize t.val ^^^ address.val = x at hlt hdiv hr
  generalize o ^^^ address.val / 4096 = h at hdiv hslot
  have hb : (slot.val % 256) < 256 := by omega
  have hh : o ^^^ (slot.val % 256) < 256 := by
    have := Nat.xor_lt_two_pow (n := 8) (x := o) (y := slot.val % 256) (by omega) (by omega)
    simpa using this
  generalize o ^^^ (slot.val % 256) = m at hslot hne hne' hh
  cases hr' : r
  · rfl
  · exfalso
    have := hr.mp hr'
    omega

end simee.a64math
