/-
Proofs about `crates/emu-pciaddr`, what a guest's PCI access names (docs/verification.md).
`Simee/Pciaddr/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-vmm`'s
`devices::pci`, `virtio::pci` and `x86::layout` run.

The guest picks every address, offset and width, so no theorem assumes anything of them. A theorem
of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what it
returns.
-/
import Aeneas
import Simee.Pciaddr.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.pciaddr

/-! ## Config space -/

/-- `config_target` never panics. It selects a function exactly when the address has its enable bit
set and names bus 0, and then the device, function and dword are the address's own fields: below 32,
below 8, and a multiple of 4 below 256. -/
theorem config_target_spec (a : U32) :
    config_target a ⦃ r =>
      (r = none ↔ (a.val < 2 ^ 31 ∨ a.val / 2 ^ 16 % 256 ≠ 0)) ∧
      ∀ t, r = some t →
        t.dev.val = a.val / 2 ^ 11 % 32 ∧ t.func.val = a.val / 2 ^ 8 % 8 ∧
        t.reg.val = a.val % 256 / 4 * 4 ⦄ := by
  have h255 (x : U32) : (x &&& 255#u32).val = x.val % 256 := by
    rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 8
  have h31 (x : U32) : (x &&& 31#u32).val = x.val % 32 := by
    rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 5
  have h7 (x : U32) : (x &&& 7#u32).val = x.val % 8 := by
    rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod x.val 3
  have h252 (x : U32) : (x &&& 252#u32).val = x.val % 256 / 4 * 4 := by
    rw [UScalar.val_and]
    have e : x.val &&& 252 = ((x.val &&& 255) >>> 2) <<< 2 := by
      apply Nat.eq_of_testBit_eq
      intro i
      have hc : Nat.testBit 252 i = (decide (2 ≤ i) && Nat.testBit 255 i) := by
        by_cases hi : i < 8
        · revert i; decide
        · have h1 : Nat.testBit 252 i = false := Nat.testBit_lt_two_pow (Nat.lt_of_lt_of_le (by decide : 252 < 2 ^ 8) (Nat.pow_le_pow_right (by decide) (by omega)))
          have h2 : Nat.testBit 255 i = false := Nat.testBit_lt_two_pow (Nat.lt_of_lt_of_le (by decide : 255 < 2 ^ 8) (Nat.pow_le_pow_right (by decide) (by omega)))
          simp [h1, h2]
      by_cases h2 : 2 ≤ i
      · simp [Nat.testBit_shiftLeft, Nat.testBit_shiftRight, Nat.testBit_and, hc, h2, Nat.add_sub_cancel' h2]
      · simp [Nat.testBit_shiftLeft, Nat.testBit_and, hc, h2]
    show x.val &&& 252 = _
    rw [e, show x.val &&& 255 = x.val % 256 from Nat.and_two_pow_sub_one_eq_mod x.val 8,
      Nat.shiftRight_eq_div_pow, Nat.shiftLeft_eq]
  unfold config_target
  simp only [lift]
  step as ⟨i, hi⟩
  have hb := a.hBounds
  simp only [UScalarTy.U32_numBits_eq, Nat.shiftRight_eq_div_pow] at *
  split
  · simp_all
  step as ⟨i1, hi1⟩
  have e1 := h255 i1
  split
  · simp_all; scalar_tac
  step as ⟨i3, hi3⟩
  step as ⟨i6, hi6⟩
  have e3 := h31 i3
  have e6 := h7 i6
  have e9 := h252 a
  simp only [Nat.shiftRight_eq_div_pow] at *
  refine ⟨?_, ?_⟩
  · simp_all
  · rintro t ⟨rfl⟩
    simp only [UScalar.cast_val_eq, UScalarTy.U8_numBits_eq, e3, e6, e9, hi3, hi6]
    omega

/-- `config_byte` never panics. It answers exactly for a byte inside the space, with the aligned
dword that holds it (so all 4 bytes of the dword are inside too) and a shift below 32. -/
theorem config_byte_spec (offset i : Usize) :
    config_byte offset i ⦃ r =>
      (r = none ↔ 256 ≤ offset.val + i.val) ∧
      ∀ b, r = some b → b.word.val % 4 = 0 ∧ b.word.val + 4 ≤ 256 ∧ b.shift.val < 32 ∧
        b.shift.val % 8 = 0 ∧ b.word.val + b.shift.val / 8 = offset.val + i.val ⦄ := by
  unfold config_byte
  step*
  all_goals simp_all [CONFIG_LEN, UScalar.cast_val_eq]
  all_goals omega

/-- `device_byte` never panics, and answers exactly for a byte past the header and inside the space:
an index below 192, the length of the registers it indexes. -/
theorem device_byte_spec (offset i : Usize) :
    device_byte offset i ⦃ r =>
      (r = none ↔ offset.val + i.val < 64 ∨ 256 ≤ offset.val + i.val) ∧
      ∀ at', r = some at' → at'.val < 192 ∧ at'.val + 64 = offset.val + i.val ⦄ := by
  unfold device_byte
  step*
  all_goals simp_all [CONFIG_LEN, HEADER_LEN]
  all_goals omega

/-- `merge` never panics, and changes the bytes the access names and no other: bit `i` of the result
is the written value's where the access covers it, else the old one's. -/
theorem merge_spec (old : U32) (at' len : Usize) (v : U32) :
    merge old at' len v ⦃ r => ∀ i < 32,
      r.bv.getLsbD i =
        if 8 * (at'.val % 4) ≤ i ∧ i < 8 * (at'.val % 4 + len.val) then v.bv.getLsbD (i - 8 * (at'.val % 4))
        else old.bv.getLsbD i ⦄ := by
  have bytes_spec :
      (if len = 0#usize then ok 0#u32
        else if len = 1#usize then ok 255#u32
        else if len = 2#usize then ok 65535#u32
        else if len = 3#usize then ok 16777215#u32
        else ok 4294967295#u32 : Result U32)
        ⦃ b => ∀ j < 32, b.bv.getLsbD j = decide (j < 8 * len.val) ⦄ := by
    have full : ∀ j < 32, (4294967295#u32).bv.getLsbD j = true := by decide
    have k (n : Nat) (h : len.val = n) (b : U32) (hd : ∀ j < 32, b.bv.getLsbD j = decide (j < 8 * n)) :
        ∀ j < 32, b.bv.getLsbD j = decide (j < 8 * len.val) := by rw [h]; exact hd
    split
    · rename_i h; simp only [spec_ok]; exact k 0 (by simp [h]) 0#u32 (by decide)
    split
    · rename_i h; simp only [spec_ok]; exact k 1 (by simp [h]) 255#u32 (by decide)
    split
    · rename_i h; simp only [spec_ok]; exact k 2 (by simp [h]) 65535#u32 (by decide)
    split
    · rename_i h; simp only [spec_ok]; exact k 3 (by simp [h]) 16777215#u32 (by decide)
    · have h4 : 4 ≤ len.val := by scalar_tac
      simp only [spec_ok]
      intro j hj
      rw [full j hj]; symm; simp; omega
  unfold merge
  simp only [lift]
  step as ⟨i, hi⟩
  have hc : (UScalar.cast .U32 i).val = at'.val % 4 := by
    rw [UScalar.cast_val_eq, hi, UScalarTy.U32_numBits_eq]; omega
  step as ⟨shift, hshift⟩
  have hs : shift.val = 8 * (at'.val % 4) := by simp_all; omega
  step with bytes_spec as ⟨bytes, hbytes⟩
  step as ⟨mask, hm, hmask⟩
  step as ⟨i4, h4, hi4⟩
  intro j hj
  have hm2 (k : Nat) : mask.bv.getLsbD k = (bytes.bv <<< shift.val).getLsbD k :=
    congrArg (BitVec.getLsbD · k) hmask
  have hms : mask.bv.getLsbD j = (decide (8 * (at'.val % 4) ≤ j) && decide (j < 8 * (at'.val % 4 + len.val))) := by
    rw [hm2, hs, BitVec.getLsbD_shiftLeft]
    by_cases h1 : 8 * (at'.val % 4) ≤ j
    · rw [hbytes _ (by omega)]
      have : (j - 8 * (at'.val % 4) < 8 * len.val) ↔ (j < 8 * (at'.val % 4 + len.val)) := by omega
      simp [h1, hj, this, Nat.not_lt.2 h1]
    · simp [h1, Nat.lt_of_not_le h1]
  simp only [U32.bv] at hms hi4 ⊢
  simp only [UScalar.bv_or, UScalar.bv_and, UScalar.bv_not, BitVec.getLsbD_or, BitVec.getLsbD_and,
    BitVec.getLsbD_not, hms, hi4, hs, BitVec.getLsbD_shiftLeft]
  by_cases h1 : 8 * (at'.val % 4) ≤ j <;> by_cases h2 : j < 8 * (at'.val % 4 + len.val) <;>
    simp [h1, h2, hj, Nat.not_lt.2, Nat.lt_of_not_le]

/-! ## The MSI-X BAR and doorbells -/

/-- `msix_byte` never panics, even where `offset + i` wraps. It names an entry exactly for a byte of
one the table has, so the lookup is in bounds, a pending bit byte exactly for the 8 bytes from 0x800
on, so the shift is below 64, and otherwise nothing. -/
theorem msix_byte_spec (offset : U64) (i vectors : Usize) :
    msix_byte offset i vectors ⦃ r =>
      (∀ entry byte, r = MsixByte.Entry entry byte ↔
        entry.val < vectors.val ∧ byte.val < 16 ∧ offset.val + i.val = 16 * entry.val + byte.val ∧
          offset.val + i.val < 2048) ∧
      (∀ shift, r = MsixByte.Pending shift ↔
        shift.val < 64 ∧ shift.val % 8 = 0 ∧ offset.val + i.val = 2048 + shift.val / 8) ⦄ := by
  have hw : 2 ^ 16 ≤ 2 ^ System.Platform.numBits := by
    rcases System.Platform.numBits_eq with h | h <;> simp [h]
  have hiw : i.val < 2 ^ 64 := by
    have := i.hBounds
    rcases System.Platform.numBits_eq with h | h <;> simp [h] at this <;> omega
  have hc : (UScalar.cast .U64 i).val = i.val := by
    rw [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq, Nat.mod_eq_of_lt hiw]
  have hw : 2 ^ 16 ≤ 2 ^ UScalarTy.Usize.numBits := hw
  unfold msix_byte PENDING PENDING_LEN
  simp only [lift]
  have ha := U64.checked_add_bv_spec offset (UScalar.cast .U64 i)
  have hnone (h : U64.checked_add offset (UScalar.cast .U64 i) = none) : 2 ^ 64 ≤ offset.val + i.val := by
    rw [h] at ha
    simp only [hc, U64.max, U64.numBits_def, UScalarTy.U64_numBits_eq] at ha
    omega
  have hsome (z : U64) (h : U64.checked_add offset (UScalar.cast .U64 i) = some z) :
      z.val = offset.val + i.val := by
    rw [h] at ha
    rw [ha.2.1, hc]
  step*
  · rename_i h
    have := hnone h
    refine ⟨fun entry byte => ⟨fun h => (by cases h), fun h => ?_⟩, fun shift => ⟨fun h => (by cases h), fun h => ?_⟩⟩
    · exfalso; omega
    · exfalso; have := h.1; omega
  · have hat := hsome «at» (by assumption)
    have hp : «at».val < 2048 := by scalar_tac
    have ce : (UScalar.cast .Usize i2).val = «at».val / 16 := by
      rw [UScalar.cast_val_eq, i2_post]; exact Nat.mod_eq_of_lt (by omega)
    have cb : (UScalar.cast .Usize i3).val = «at».val % 16 := by
      rw [UScalar.cast_val_eq, i3_post]; exact Nat.mod_eq_of_lt (by omega)
    have hv : «at».val / 16 < vectors.val := by
      rw [← ce]; exact ‹UScalar.cast .Usize i2 < vectors›
    refine ⟨fun entry byte => ⟨?_, fun ⟨_, _, h3, _⟩ => ?_⟩, fun shift => ⟨fun h => (by cases h), fun h => ?_⟩⟩
    · rintro ⟨rfl, rfl⟩
      rw [ce, cb]; omega
    · congr 1 <;> apply UScalar.eq_of_val_eq
      · rw [ce]; omega
      · rw [cb]; omega
    · exfalso; omega
  · have hat := hsome «at» (by assumption)
    have hp : «at».val < 2048 := by scalar_tac
    have ce : (UScalar.cast .Usize i2).val = «at».val / 16 := by
      rw [UScalar.cast_val_eq, i2_post]; exact Nat.mod_eq_of_lt (by omega)
    have hv : ¬ «at».val / 16 < vectors.val := by
      rw [← ce]; exact ‹¬ UScalar.cast .Usize i2 < vectors›
    refine ⟨fun entry byte => ⟨fun h => (by cases h), fun h => ?_⟩, fun shift => ⟨fun h => (by cases h), fun h => ?_⟩⟩ <;>
      (exfalso; omega)
  · have hat := hsome «at» (by assumption)
    have hl : i2.val < 8 := by scalar_tac
    have cs : (UScalar.cast .U32 i2).val = i2.val := by
      rw [UScalar.cast_val_eq, UScalarTy.U32_numBits_eq]; exact Nat.mod_eq_of_lt (by omega)
    rw [cs] at i4_post
    refine ⟨fun entry byte => ⟨fun h => (by cases h), fun h => ?_⟩, fun shift => ⟨?_, fun h => ?_⟩⟩
    · exfalso; omega
    · rintro ⟨rfl⟩; omega
    · congr 1; apply UScalar.eq_of_val_eq; omega
  · have hat := hsome «at» (by assumption)
    have hl : ¬ i2.val < 8 := by scalar_tac
    refine ⟨fun entry byte => ⟨fun h => (by cases h), fun h => ?_⟩, fun shift => ⟨fun h => (by cases h), fun h => ?_⟩⟩ <;>
      (exfalso; omega)


/-- `doorbell` never panics. It names a queue exactly when the store is to that queue's doorbell and
the device has the queue. -/
theorem doorbell_spec (offset : U64) (multiplier : U32) (queues : U16) :
    doorbell offset multiplier queues ⦃ r => ∀ q,
      r = some q ↔ 0 < multiplier.val ∧ q.val < queues.val ∧ offset.val = q.val * multiplier.val ⦄ := by
  unfold doorbell
  simp only [lift]
  have hq := queues.hBounds
  have hm := multiplier.hBounds
  simp only [UScalarTy.U16_numBits_eq, UScalarTy.U32_numBits_eq] at hq hm
  split
  · rename_i h; simp [h]
  have cm : (UScalar.cast .U64 multiplier).val = multiplier.val := by
    rw [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]; exact Nat.mod_eq_of_lt (by omega)
  have cq : (UScalar.cast .U64 queues).val = queues.val := by
    rw [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]; exact Nat.mod_eq_of_lt (by omega)
  have pos : 0 < multiplier.val := by scalar_tac
  step*
  · rename_i hne
    rw [cm] at i1_post
    intro q
    refine ⟨fun h => (by cases h), fun ⟨_, _, h⟩ => ?_⟩
    exfalso
    have : i1.val = 0 := by rw [i1_post, h]; exact Nat.mul_mod_left _ _
    have : i1 = 0#u64 := UScalar.eq_of_val_eq (by simpa using this)
    simp [this] at hne
  · rename_i hne hlt
    rw [cm] at i1_post queue_post
    have h0 : offset.val % multiplier.val = 0 := by
      rw [← i1_post]; simpa using hne
    have hql : queue.val < queues.val := by rw [← cq]; exact hlt
    have hoff : offset.val = queue.val * multiplier.val := by
      rw [queue_post]; exact (Nat.div_mul_cancel (Nat.dvd_of_mod_eq_zero h0)).symm
    have c16 : (UScalar.cast .U16 queue).val = queue.val := by
      rw [UScalar.cast_val_eq, UScalarTy.U16_numBits_eq]; exact Nat.mod_eq_of_lt (by omega)
    intro q
    constructor
    · rintro ⟨rfl⟩
      exact ⟨pos, by rw [c16]; exact hql, by rw [c16]; exact hoff⟩
    · rintro ⟨_, _, h⟩
      congr 1
      apply UScalar.eq_of_val_eq
      rw [c16]
      exact Nat.eq_of_mul_eq_mul_right pos (hoff.symm.trans h)
  · rename_i hne hlt
    rw [cm] at queue_post
    intro q
    refine ⟨fun h => (by cases h), fun ⟨_, hq2, h⟩ => ?_⟩
    exfalso
    apply hlt
    show queue.val < (UScalar.cast .U64 queues).val
    rw [cq, queue_post, h, Nat.mul_div_cancel _ pos]; exact hq2

/-! ## Where slots' BARs go -/

/-- The addresses a slot's BARs take: 4 KiB of MSI-X, 16 KiB of virtio structures. -/
def SlotBars.has (b : SlotBars) (x : Nat) : Prop :=
  (b.msix.val ≤ x ∧ x < b.msix.val + 4096) ∨ (b.cfg.val ≤ x ∧ x < b.cfg.val + 16384)

/-- `slot_bars` never panics. It places every slot below 32 of a window that fits the address space,
and the slot's two BARs do not overlap, are aligned to their sizes when the window is, and lie in the
slot's own 64 KiB of the window. -/
theorem slot_bars_spec (start : U64) (slot : U8) :
    slot_bars start slot ⦃ r =>
      (r = none ↔ 32 ≤ slot.val ∨ 2 ^ 64 ≤ start.val + 32 * 65536) ∧
      ∀ b, r = some b →
        b.msix.val + 4096 ≤ b.cfg.val ∧
        (start.val % 16384 = 0 → b.msix.val % 4096 = 0 ∧ b.cfg.val % 16384 = 0) ∧
        ∀ x, b.has x → start.val + slot.val * 65536 ≤ x ∧ x < start.val + (slot.val + 1) * 65536 ⦄ := by
  unfold slot_bars SLOT_WINDOW SLOT_CFG
  step*
  all_goals simp_all [SlotBars.has, UScalar.cast_val_eq]
  all_goals have hr : U64.rMax = 2 ^ 64 - 1 := by simp [U64.rMax]
  all_goals have hr2 : U64.max = 2 ^ 64 - 1 := by simp [U64.max, U64.numBits_def]
  all_goals try omega
  refine ⟨by omega, fun _ => by omega, fun x _ => by omega⟩

/-- No address belongs to the BARs of two slots, and none lies outside the window's 32 slots: in a
window that starts at the end of RAM and ends below the APIC's registers, no BAR reaches either. -/
theorem slots_disjoint (start : U64) (s t : U8) (b c : SlotBars) (x : Nat)
    (hb : slot_bars start s = ok (some b)) (hc : slot_bars start t = ok (some c)) (hx : b.has x) :
    (c.has x → s = t) ∧ start.val ≤ x ∧ x < start.val + 32 * 65536 := by
  have h1 := slot_bars_spec start s
  have h2 := slot_bars_spec start t
  rw [hb] at h1
  rw [hc] at h2
  simp only [spec_ok] at h1 h2
  have b1 := (h1.2 b rfl).2.2 x hx
  have hs : s.val < 32 := by
    by_contra hn
    exact absurd (h1.1.2 (Or.inl (by omega))) (by simp)
  refine ⟨fun hcx => ?_, by omega, by omega⟩
  have c1 := (h2.2 c rfl).2.2 x hcx
  apply UScalar.eq_of_val_eq
  omega

end simee.pciaddr
