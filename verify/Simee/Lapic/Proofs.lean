/-
Proofs about `crates/emu-lapic`, the x86 local APIC (docs/verification.md). `Simee/Lapic/Code/` is
Aeneas's translation of that crate: scripts/verify.sh regenerates it and fails when the committed
copy is stale.

The guest writes the registers, so no theorem assumes anything of a state, a value or a time. A
theorem of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what
it returns.
-/
import Aeneas
import Simee.Lapic.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.lapic

/-! ## The 256-bit registers, by vector -/

/-- Bit `i` of a word. -/
def bit (w : U32) (i : Nat) : Bool := w.bv.getLsbD i

theorem bit_or (a b : U32) (i : Nat) : bit (a ||| b) i = (bit a i || bit b i) := by simp [bit]
theorem bit_and (a b : U32) (i : Nat) : bit (a &&& b) i = (bit a i && bit b i) := by simp [bit]
theorem bit_not (a : U32) (i : Nat) (h : i < 32) : bit (~~~a) i = !bit a i := by simp [bit, h]
theorem bit_testBit (a : U32) (i : Nat) : bit a i = a.val.testBit i := rfl

/-- A word is 0 exactly when no bit of it is set. -/
theorem zero_iff (w : U32) : w = 0#u32 ↔ ∀ i < 32, bit w i = false := by
  constructor
  · rintro rfl i -; simp [bit_testBit]
  · intro h
    apply UScalar.eq_of_val_eq
    apply Nat.eq_of_testBit_eq
    intro i
    by_cases hi : i < 32
    · simpa [bit_testBit] using h i hi
    · have : w.val < 2 ^ i := Nat.lt_of_lt_of_le (by scalar_tac : w.val < 2 ^ 32) (Nat.pow_le_pow_right (by decide) (by omega))
      simp [Nat.testBit_lt_two_pow this]

/-- Whether vector `v` is set in a 256-bit register. -/
def has (b : Array U32 8#usize) (v : Nat) : Bool := bit (b.val[v / 32]!) (v % 32)

theorem u8_lt (v : U8) : v.val < 256 := by scalar_tac

theorem len8 (b : Array U32 8#usize) : b.val.length = 8 := by simp

/-- `v`'s bit alone, as `set`, `clear` and `test` make it. -/
theorem one_bit (s : U8) (h : s.val < 32) :
    (1#u32 <<< s : Result U32) ⦃ m => ∀ i < 32, bit m i = decide (i = s.val) ⦄ := by
  step as ⟨m, hm, hb⟩
  rename_i i hi
  rw [bit_testBit, hm, U32.size_eq, show (4294967296 : Nat) = 2 ^ 32 by rfl, Nat.testBit_mod_two_pow,
    Nat.one_shiftLeft, Nat.testBit_two_pow]
  simp [hi, eq_comm]

theorem has_set (b : Array U32 8#usize) (w : Usize) (y : U32) (i : Nat) (hw : w.val < 8) :
    has (b.set w y) i = if i / 32 = w.val then bit y (i % 32) else has b i := by
  have hl := len8 b
  unfold has
  rw [Array.set_val_eq]
  by_cases h : i / 32 = w.val
  · simp [h, hl, hw]
  · simp [h, List.getElem!_eq_getElem?_getD]

/-- `set` never panics, and sets exactly `v`. -/
@[step]
theorem set_spec (b : Array U32 8#usize) (v : U8) :
    bits.set b v ⦃ r => ∀ i < 256, has r i = (has b i || decide (i = v.val)) ⦄ := by
  unfold bits.set
  step as ⟨q, hq⟩
  step as ⟨w, hw⟩
  step as ⟨s, hs⟩
  have hwv : w.val = v.val / 32 := by simp [hw, hq]
  have hl := len8 b
  step with one_bit as ⟨m, hm⟩
  step as ⟨x, hx⟩
  step as ⟨y, hy, hyb⟩
  step as ⟨r, hr⟩
  rename_i i hi
  have hx' : x = b.val[w.val]! := by rw [hx]; simp [hl, show w.val < 8 by scalar_tac]
  have hy' : y = x ||| m := UScalar.eq_of_val_eq hy
  rw [hr, has_set _ _ _ _ (by scalar_tac), hy', bit_or, hm _ (Nat.mod_lt _ (by decide)), hx']
  by_cases h : i / 32 = w.val
  · rw [ite_eq_left h, has, h]
    congr 1
    simp only [decide_eq_decide]
    omega
  · have : ¬ i = v.val := by rintro rfl; exact h hwv.symm
    simp [h, this]

/-- `clear` never panics, and clears exactly `v`. -/
@[step]
theorem clear_spec (b : Array U32 8#usize) (v : U8) :
    bits.clear b v ⦃ r => ∀ i < 256, has r i = (has b i && !decide (i = v.val)) ⦄ := by
  unfold bits.clear
  step as ⟨q, hq⟩
  step as ⟨w, hw⟩
  step as ⟨s, hs⟩
  have hwv : w.val = v.val / 32 := by simp [hw, hq]
  have hl := len8 b
  step with one_bit as ⟨m, hm⟩
  step as ⟨n, hn⟩
  step as ⟨x, hx⟩
  step as ⟨y, hy, hyb⟩
  step as ⟨r, hr⟩
  rename_i i hi
  have hx' : x = b.val[w.val]! := by rw [hx]; simp [hl, show w.val < 8 by scalar_tac]
  have hy' : y = x &&& n := UScalar.eq_of_val_eq hy
  have hlt : i % 32 < 32 := Nat.mod_lt _ (by decide)
  rw [hr, has_set _ _ _ _ (by scalar_tac), hy', bit_and, hn, bit_not _ _ hlt, hm _ hlt, hx']
  by_cases h : i / 32 = w.val
  · rw [ite_eq_left h, has, h]
    congr 2
    simp only [decide_eq_decide]
    omega
  · have : ¬ i = v.val := by rintro rfl; exact h hwv.symm
    simp [h, this]

/-- `test` never panics: whether `v` is set. -/
@[step]
theorem test_spec (b : Array U32 8#usize) (v : U8) :
    bits.test b v ⦃ r => r = has b v.val ⦄ := by
  unfold bits.test
  step as ⟨q, hq⟩
  step as ⟨w, hw⟩
  have hwv : w.val = v.val / 32 := by simp [hw, hq]
  have hl := len8 b
  step as ⟨x, hx⟩
  step as ⟨s, hs⟩
  step with one_bit as ⟨m, hm⟩
  step as ⟨y, hy, hyb⟩
  have hx' : x = b.val[v.val / 32]! := by rw [hx]; simp [hl, hwv, show v.val / 32 < 8 by scalar_tac]
  have hy' : y = x &&& m := UScalar.eq_of_val_eq hy
  have key : ∀ i < 32, bit y i = (has b v.val && decide (i = v.val % 32)) := by
    intro i hi
    rw [hy', bit_and, hm i hi, hx', hs, has]
    by_cases h : i = v.val % 32
    · rw [h]
    · simp [h]
  cases hg : has b v.val
  · have : y = 0#u32 := (zero_iff y).mpr (by intro i hi; simp [key i hi, hg])
    simp [this]
  · have : ¬ y = 0#u32 := fun h => by
      have := (zero_iff y).mp h (v.val % 32) (Nat.mod_lt _ (by decide))
      rw [key _ (Nat.mod_lt _ (by decide)), hg] at this
      simp at this
    simp [this]

/-- One step of `top_bit`: `w` is the word from bit `n` up and fits `2 * k` bits; after it, `k`. -/
def Narrowed (word : U32) (k : Nat) (p : U32 × U8) : Prop :=
  p.1.val = word.val / 2 ^ p.2.val ∧ p.1.val < 2 ^ k ∧ p.2.val + k ≤ 32 ∧ (0 < word.val → 0 < p.1.val)

theorem narrow (word w : U32) (n : U8) (i : U32) (k : Nat) (ks : I32) (kn : U8)
    (hk : ks.val = k) (hkn : kn.val = k) (hi : i.val = 2 ^ k) (h : Narrowed word (2 * k) (w, n))
    (h32 : k < 32) :
    (if w ≥ i then do
        let a ← w >>> ks
        let b ← n + kn
        ok (a, b)
      else ok (w, n)) ⦃ p => Narrowed word k p ⦄ := by
  obtain ⟨h1, h2, h3, h4⟩ := h
  dsimp only at h1 h2 h3 h4
  have hks : ks.val.toNat = k := by omega
  split
  · rename_i hgeq
    have hgeq : i.val ≤ w.val := hgeq
    rw [hi] at hgeq
    step as ⟨a, ha⟩
    step as ⟨b, hb⟩
    have ha' : a.val = w.val / 2 ^ k := by rw [ha, hks, Nat.shiftRight_eq_div_pow]
    refine ⟨?_, ?_, ?_, fun _ => ?_⟩
    · dsimp only; rw [ha', hb, hkn, h1, Nat.div_div_eq_div_mul, ← Nat.pow_add]
    · dsimp only
      rw [ha']
      apply Nat.div_lt_of_lt_mul
      rwa [← Nat.pow_add, ← Nat.two_mul]
    · dsimp only; omega
    · dsimp only; rw [ha']; exact Nat.div_pos hgeq (by positivity)
  · rename_i hlt
    have : w.val < i.val := Nat.lt_of_not_le hlt
    rw [hi] at this
    simp only [spec_ok]
    exact ⟨h1, this, by dsimp only; omega, h4⟩

/-- `top_bit` never panics; for a word that isn't 0, it names the highest bit set. -/
@[step]
theorem top_bit_spec (w : U32) :
    bits.top_bit w ⦃ n => n.val < 32 ∧ (w ≠ 0#u32 →
      bit w n.val = true ∧ ∀ j < 32, n.val < j → bit w j = false) ⦄ := by
  have key : bits.top_bit w ⦃ n => n.val < 32 ∧ (0 < w.val → w.val / 2 ^ n.val = 1) ⦄ := by
    unfold bits.top_bit
    step as ⟨i, hi⟩
    apply spec_bind (Pₘ := fun p => Narrowed w 16 p)
    · split
      · step as ⟨a, ha⟩
        have ha' : a.val = w.val / 65536 := by rw [ha]; simp [Nat.shiftRight_eq_div_pow]
        have hgeq : 65536 ≤ w.val := by simp at hi; scalar_tac
        refine ⟨by simp [ha'], by simp only [ha']; scalar_tac, by simp, fun _ => by simp only [ha']; omega⟩
      · have hgeq : w.val < 65536 := by simp at hi; scalar_tac
        simp only [spec_ok]
        exact ⟨by simp, by simpa using hgeq, by simp, by simp⟩
    rintro ⟨w1, n1⟩ h1
    step as ⟨i1, hi1⟩
    refine spec_bind (narrow w w1 n1 i1 8 _ _ (by simp) (by simp) (by rw [hi1]; simp [U32.size_eq]) h1 (by decide)) ?_
    rintro ⟨w2, n2⟩ h2
    step as ⟨i2, hi2⟩
    refine spec_bind (narrow w w2 n2 i2 4 _ _ (by simp) (by simp) (by rw [hi2]; simp [U32.size_eq]) h2 (by decide)) ?_
    rintro ⟨w3, n3⟩ h3
    step as ⟨i3, hi3⟩
    refine spec_bind (narrow w w3 n3 i3 2 _ _ (by simp) (by simp) (by rw [hi3]; simp [U32.size_eq]) h3 (by decide)) ?_
    rintro ⟨w4, n4⟩ ⟨g1, g2, g3, g4⟩
    dsimp only at g1 g2 g3 g4 ⊢
    step as ⟨i4, hi4⟩
    have hi4' : i4.val = 2 := by rw [hi4]; simp [U32.size_eq]
    split
    · step as ⟨r, hr⟩
      refine ⟨by omega, fun _ => ?_⟩
      rw [hr, Nat.pow_succ, ← Nat.div_div_eq_div_mul, ← g1]
      scalar_tac
    · simp only [spec_ok]
      refine ⟨by omega, fun h0 => ?_⟩
      have := g4 h0
      rw [← g1]
      scalar_tac
  refine spec_mono key ?_
  rintro n ⟨h1, h2⟩
  refine ⟨h1, fun h0 => ?_⟩
  have h3 := h2 (Nat.pos_of_ne_zero fun h => h0 (UScalar.eq_of_val_eq h))
  constructor
  · rw [bit_testBit, Nat.testBit_eq_decide_div_mod_eq, h3]; rfl
  · intro j hj hlt
    rw [bit_testBit]
    apply Nat.testBit_lt_two_pow
    have : w.val < 2 ^ (n.val + 1) := by
      have := (Nat.div_lt_iff_lt_mul (Nat.two_pow_pos n.val)).mp (show w.val / 2 ^ n.val < 2 by omega)
      rw [Nat.pow_succ]; omega
    exact Nat.lt_of_lt_of_le this (Nat.pow_le_pow_right (by decide) hlt)

/-- What `highest` returns for a register. -/
def Highest (b : Array U32 8#usize) : Option U8 → Prop
  | none => ∀ i < 256, has b i = false
  | some v => has b v.val = true ∧ ∀ i < 256, v.val < i → has b i = false

theorem highest_unique {b : Array U32 8#usize} {r s : Option U8} (h : Highest b r) (h' : Highest b s) :
    r = s := by
  cases r with
  | none =>
    cases s with
    | none => rfl
    | some w => simp [Highest] at h h'; have := h w.val (by scalar_tac); simp [this] at h'
  | some v =>
    cases s with
    | none => simp [Highest] at h h'; have := h' v.val (by scalar_tac); simp [this] at h
    | some w =>
      obtain ⟨h1, h2⟩ := h
      obtain ⟨h3, h4⟩ := h'
      have a := h2 w.val (by scalar_tac)
      have c := h4 v.val (by scalar_tac)
      have : v.val = w.val := by
        by_contra hne
        rcases Nat.lt_or_gt_of_ne hne with hl | hl
        · simp [a hl] at h3
        · simp [c hl] at h1
      rw [UScalar.eq_of_val_eq this]

/-- `highest` never panics and always ends, with the highest vector set. -/
@[step]
theorem highest_spec (b : Array U32 8#usize) : bits.highest b ⦃ r => Highest b r ⦄ := by
  unfold bits.highest bits.highest_loop
  apply loop.spec_decr_nat (measure := fun i : Usize => i.val)
    (inv := fun i => i.val ≤ 8 ∧ ∀ j < 256, 32 * i.val ≤ j → has b j = false)
  · rintro i ⟨hi, hz⟩
    unfold bits.highest_loop.body
    have hl := len8 b
    split
    · step as ⟨k, hk⟩
      step as ⟨w, hw⟩
      have hw' : w = b.val[k.val]! := by rw [hw]; simp [hl, show k.val < 8 by scalar_tac]
      split
      · rename_i hne
        have hne : w ≠ 0#u32 := by simpa using hne
        step as ⟨c, hc⟩
        have hc' : c.val = k.val := by rw [hc]; simp [UScalar.cast_val_eq]; scalar_tac
        step as ⟨d, hd⟩
        step as ⟨t, ht, htop⟩
        step as ⟨r, hr⟩
        obtain ⟨g1, g2⟩ := htop hne
        have hq : r.val / 32 = k.val := by omega
        have hm : r.val % 32 = t.val := by omega
        refine ⟨by rw [has, hq, hm, ← hw']; exact g1, fun j hj hlt => ?_⟩
        by_cases h8 : 32 * i.val ≤ j
        · exact hz j hj h8
        · have : j / 32 = k.val := by omega
          rw [has, this, ← hw']
          exact g2 _ (Nat.mod_lt _ (by decide)) (by omega)
      · rename_i he
        have he : w = 0#u32 := by by_contra h0; exact he (by simp [h0])
        simp only [spec_ok]
        refine ⟨by scalar_tac, fun j hj hle => ?_, by scalar_tac⟩
        by_cases h8 : 32 * i.val ≤ j
        · exact hz j hj h8
        · have : j / 32 = k.val := by omega
          rw [has, this, ← hw']
          exact (zero_iff w).mp he _ (Nat.mod_lt _ (by decide))
    · simp only [spec_ok, Highest]
      intro j hj
      exact hz j hj (by scalar_tac)
  · exact ⟨by simp, fun j hj h => by simp at h; omega⟩

/-! ## Priorities and delivery -/

/-- `IA32_APIC_BASE` turns the APIC on. -/
def on (a : Lapic) : Bool := a.base.bv.getLsbD 11
/-- The guest enabled the APIC in both places. -/
def enabled (a : Lapic) : Bool := on a && bit a.svr 8
/-- The guest suppressed the broadcast of EOIs. -/
def suppresses (a : Lapic) : Bool := bit a.svr 12

theorem test_bit (e m : U32) (n : Nat) (h : ∀ i < 32, bit m i = decide (i = n)) (hn : n < 32) :
    ((e &&& m) != 0#u32) = bit e n := by
  have key : ∀ i < 32, bit (e &&& m) i = (bit e n && decide (i = n)) := by
    intro i hi
    rw [bit_and, h i hi]
    by_cases hin : i = n
    · rw [hin]
    · simp [hin]
  cases hg : bit e n
  · have : (e &&& m) = 0#u32 := (zero_iff _).mpr (by intro i hi; simp [key i hi, hg])
    simp [this]
  · have : ¬ (e &&& m) = 0#u32 := fun h0 => by
      have := (zero_iff _).mp h0 n hn
      simp [key n hn, hg] at this
    simp [this]

/-- Testing one bit of a 64-bit word with a mask. -/
theorem test_bit64 (e m : U64) (n : Nat) (h : m.bv = BitVec.twoPow 64 n) :
    ((e &&& m) = 0#u64) ↔ e.bv.getLsbD n = false := by
  have hz : ((e &&& m) = 0#u64) ↔ e.bv &&& m.bv = 0#64 := by
    constructor
    · intro hc; have := congrArg UScalar.bv hc; simpa using this
    · intro h0; apply UScalar.eq_of_val_eq; simp only [UScalar.val, UScalar.bv_and, h0]; rfl
  rw [h, BitVec.and_twoPow] at hz
  rw [hz]
  cases hg : e.bv.getLsbD n
  · simp
  · have hn : n < 64 := BitVec.lt_of_getLsbD hg
    have h2 : BitVec.twoPow 64 n ≠ 0#64 := fun h0 => by
      have h1 := congrArg (fun x : BitVec 64 => x.getLsbD n) h0
      simp only [BitVec.getLsbD_twoPow, BitVec.getLsbD_zero] at h1
      simp [hn] at h1
    exact iff_of_false h2 (by simp)

@[simp] theorem base_enable_eq : BASE_ENABLE = ok 2048#u64 := by unfold BASE_ENABLE; rfl
@[simp] theorem base_x2apic_eq : BASE_X2APIC = ok 1024#u64 := by unfold BASE_X2APIC; rfl
@[simp] theorem base_bsp_eq : BASE_BSP = ok 256#u64 := by unfold BASE_BSP; rfl
@[simp] theorem svr_enable_eq : SVR_ENABLE = ok 256#u32 := by unfold SVR_ENABLE; rfl
@[simp] theorem svr_suppress_eq : SVR_SUPPRESS_EOI = ok 4096#u32 := by unfold SVR_SUPPRESS_EOI; rfl
@[simp] theorem lvt_masked_eq : LVT_MASKED = ok 65536#u32 := by unfold LVT_MASKED; rfl
@[simp] theorem lvt_level_eq : LVT_LEVEL = ok 32768#u32 := by unfold LVT_LEVEL; rfl
@[simp] theorem lvt_delivery_eq : LVT_DELIVERY = ok 1792#u32 := by unfold LVT_DELIVERY; rfl
@[simp] theorem esr_send_eq : ESR_SEND_VECTOR = ok 32#u32 := by unfold ESR_SEND_VECTOR; rfl
@[simp] theorem esr_receive_eq : ESR_RECEIVE_VECTOR = ok 64#u32 := by unfold ESR_RECEIVE_VECTOR; rfl
@[simp] theorem esr_register_eq : ESR_REGISTER = ok 128#u32 := by unfold ESR_REGISTER; rfl
@[simp] theorem ipi_logical_eq : ipi.LOGICAL = ok 2048#u64 := by unfold ipi.LOGICAL; rfl
@[simp] theorem ipi_assert_eq : ipi.ASSERT = ok 16384#u64 := by unfold ipi.ASSERT; rfl
@[simp] theorem ipi_level_eq : ipi.LEVEL = ok 32768#u64 := by unfold ipi.LEVEL; rfl
@[simp] theorem delivery_status_eq : regs.DELIVERY_STATUS = ok 4096#u32 := by unfold regs.DELIVERY_STATUS; rfl
@[simp] theorem remote_irr_eq : regs.REMOTE_IRR = ok 16384#u32 := by unfold regs.REMOTE_IRR; rfl

@[simp] theorem is_off_eq (a : Lapic) : Lapic.is_off a = ok (!on a) := by
  have h := test_bit64 a.base 2048#u64 11 (by decide)
  simp only [Lapic.is_off, base_enable_eq, Aeneas.Std.bind_ok, lift]
  cases hb : a.base.bv.getLsbD 11 <;> simp [on, h]

@[simp] theorem is_enabled_eq (a : Lapic) : Lapic.is_enabled a = ok (enabled a) := by
  have h := test_bit a.svr 256#u32 8 (by decide) (by decide)
  simp only [Lapic.is_enabled, is_off_eq, svr_enable_eq, Aeneas.Std.bind_ok, lift, h, enabled]
  cases on a <;> simp

/-- The class of the highest vector in service; 0 for none. -/
def classOf : Option U8 → Nat
  | none => 0
  | some v => v.val / 16

/-- `processor_priority` never panics: its class is the higher of the task's and the one in
service, and its subclass the task's unless the one in service is higher. -/
@[step]
theorem processor_priority_spec (t : U8) (o : Option U8) :
    processor_priority t o ⦃ p => p.val / 16 = max (t.val / 16) (classOf o) ∧
      p.val % 16 = if classOf o ≤ t.val / 16 then t.val % 16 else 0 ⦄ := by
  unfold processor_priority
  cases o with
  | none => simp [classOf]
  | some v =>
    simp only [classOf]
    step*
    · have h : ¬ v.val / 16 ≤ t.val / 16 := by scalar_tac
      simp only [h, ite_false]
      omega
    · have h : v.val / 16 ≤ t.val / 16 := by scalar_tac
      exact ⟨by omega, by simp [h]⟩

/-- `ppr` never panics. A class is above the processor priority's exactly when it is above the
task priority's and that of every vector in service. -/
@[step]
theorem ppr_spec (a : Lapic) :
    Lapic.ppr a ⦃ p => ∀ c, p.val / 16 < c ↔
      a.tpr.val / 16 < c ∧ 0 < c ∧ ∀ i < 256, has a.isr i = true → i / 16 < c ⦄ := by
  unfold Lapic.ppr
  step as ⟨o, ho⟩
  step as ⟨p, hp⟩
  rename_i c
  rw [hp]
  cases o with
  | none =>
    simp only [classOf]
    refine ⟨fun h => ⟨by omega, by omega, fun i hi hs => ?_⟩, fun ⟨h, _, _⟩ => by omega⟩
    simp [ho i hi] at hs
  | some v =>
    simp only [classOf]
    obtain ⟨h1, h2⟩ := ho
    refine ⟨fun h => ⟨by omega, by omega, fun i hi hs => ?_⟩, fun ⟨h, _, h3⟩ => ?_⟩
    · have : i ≤ v.val := by
        by_contra hlt
        simp [h2 i hi (by omega)] at hs
      omega
    · have := h3 v.val (by scalar_tac) h1
      omega

/-- The rule for the vector to deliver: the highest requested, while the APIC is enabled, when its
class is above the task priority's and that of everything in service. -/
def Deliverable (a : Lapic) (v : U8) : Prop :=
  enabled a = true ∧ Highest a.irr (some v) ∧ a.tpr.val / 16 < v.val / 16 ∧
    ∀ i < 256, has a.isr i = true → i / 16 < v.val / 16

/-- `pending` never panics, and gives exactly the vector the rule names. -/
@[step]
theorem pending_spec (a : Lapic) :
    Lapic.pending a ⦃ r => ∀ v, r = some v ↔ Deliverable a v ⦄ := by
  unfold Lapic.pending Deliverable
  simp only [is_enabled_eq, Aeneas.Std.bind_ok]
  split
  · rename_i he
    step as ⟨p, hp⟩
    step as ⟨o, ho⟩
    cases o with
    | none =>
      simp only [spec_ok]
      intro v
      refine ⟨by simp, fun ⟨_, h, _⟩ => ?_⟩
      exact highest_unique ho h
    | some w =>
      simp only
      step as ⟨c, hc⟩
      step as ⟨d, hd⟩
      have hcmp : c > d ↔ p.val / 16 < w.val / 16 := by rw [← hc, ← hd]; exact Iff.rfl
      split
      · rename_i hg
        have := (hp _).mp (hcmp.mp hg)
        simp only [spec_ok, Option.some.injEq]
        intro v
        constructor
        · rintro rfl; exact ⟨he, ho, this.1, this.2.2⟩
        · rintro ⟨_, h, _⟩; simpa using highest_unique ho h
      · rename_i hg
        simp only [spec_ok]
        intro v
        refine ⟨by simp, fun ⟨_, h, h1, h2⟩ => ?_⟩
        have hv : w = v := by simpa using highest_unique ho h
        subst hv
        exact absurd (hcmp.mpr ((hp _).mpr ⟨h1, by omega, h2⟩)) hg
  · rename_i he
    simp only [spec_ok]
    intro v
    exact ⟨by simp, fun h => absurd h.1 he⟩

/-- `acknowledge` never panics. It moves exactly the vector `pending` names from requested to in
service, and changes nothing when there is none. -/
@[step]
theorem acknowledge_spec (a : Lapic) :
    Lapic.acknowledge a ⦃ r b => (∀ v, r = some v ↔ Deliverable a v) ∧ match r with
      | none => b = a
      | some v => b = { a with irr := b.irr, isr := b.isr } ∧
        (∀ i < 256, has b.irr i = (has a.irr i && !decide (i = v.val))) ∧
        ∀ i < 256, has b.isr i = (has a.isr i || decide (i = v.val)) ⦄ := by
  unfold Lapic.acknowledge
  step as ⟨o, ho⟩
  cases o with
  | none => simp only [spec_ok]; exact ⟨ho, rfl⟩
  | some v =>
    simp only
    step as ⟨x, hx⟩
    step as ⟨y, hy⟩
    exact ⟨ho, hx, hy⟩

/-- `end_lint0` never panics. LINT0's remote IRR is cleared exactly when it waits for `v`'s EOI. -/
@[step]
theorem end_lint0_spec (a : Lapic) (v : U8) :
    Lapic.end_lint0 a v ⦃ r b => (r = true ↔ a.lint0_vector = some v) ∧
      b = { a with lint0_vector := if r then none else a.lint0_vector } ⦄ := by
  unfold Lapic.end_lint0
  cases h : a.lint0_vector with
  | none => simp only [spec_ok]; exact ⟨by simp, by simp [← h]⟩
  | some w =>
    simp only
    split
    · rename_i he; simp [he]
    · rename_i he; simp only [spec_ok]; exact ⟨by simp [he], by simp [← h]⟩

/-- `eoi` never panics. It ends exactly the highest vector in service, which it names; it is for the
I/O APICs exactly when it was level-triggered and the guest didn't suppress the broadcast. Whether or
not it is, LINT0's remote IRR is cleared exactly when it waits for that vector, and the caller told. -/
@[step]
theorem eoi_spec (a : Lapic) :
    Lapic.eoi a ⦃ r b => ∃ o, Highest a.isr o ∧
      b = { a with isr := b.isr, lint0_vector := b.lint0_vector } ∧ match o with
      | none => r = none ∧ b = a
      | some v => (∃ e, r = some e ∧ e.vector = v ∧ e.broadcast = (has a.tmr v.val && !suppresses a) ∧
          (e.lint0 = true ↔ a.lint0_vector = some v) ∧
          b.lint0_vector = if e.lint0 then none else a.lint0_vector) ∧
        ∀ i < 256, has b.isr i = (has a.isr i && !decide (i = v.val)) ⦄ := by
  unfold Lapic.eoi
  step as ⟨o, ho⟩
  cases o with
  | none => simp only [spec_ok]; exact ⟨none, ho, rfl, rfl, rfl⟩
  | some v =>
    have ht := test_bit a.svr 4096#u32 12 (by decide) (by decide)
    have hz : (a.svr &&& 4096#u32) = 0#u32 ↔ suppresses a = false := by
      rw [suppresses, ← ht]; simp
    simp only
    step as ⟨x, hx⟩
    step as ⟨l, b, hl, hb⟩
    rw [hb]
    dsimp only
    step as ⟨t, ht'⟩
    simp only [svr_suppress_eq, lift, Aeneas.Std.bind_ok, hz]
    rw [ht']
    cases hlv : has a.tmr v.val <;>
      simp only [Bool.false_eq_true, ite_true, ite_false, spec_ok] <;>
      refine ⟨some v, ho, rfl, ⟨_, rfl, rfl, ?_, hl, rfl⟩, hx⟩
    · simp [hlv]
    · cases suppresses a <;> simp [hlv]

/-- An interrupt and its end: after `acknowledge` takes `v`, `eoi` ends `v` and nothing else, so what
was in service before is again, and the I/O APICs hear of `v` exactly when it was level-triggered and
the broadcast isn't suppressed. LINT0 may interrupt again exactly when `v` was its. -/
theorem acknowledge_eoi (a : Lapic) :
    Lapic.acknowledge a ⦃ r b => ∀ v, r = some v → Lapic.eoi b ⦃ r c =>
      (∃ e, r = some e ∧ e.vector = v ∧ e.broadcast = (has a.tmr v.val && !suppresses a) ∧
        (e.lint0 = true ↔ a.lint0_vector = some v)) ∧
      ∀ i < 256, has c.isr i = has a.isr i ⦄ ⦄ := by
  refine spec_mono (acknowledge_spec a) ?_
  rintro ⟨r, b⟩ ⟨hr, hb⟩ v rfl
  obtain ⟨hb1, hb2, hb3⟩ := hb
  obtain ⟨-, -, -, hd⟩ := (hr v).mp rfl
  refine spec_mono (eoi_spec b) ?_
  rintro ⟨e, c⟩ ⟨o, ho, -, he⟩
  have hv : Highest b.isr (some v) := by
    refine ⟨by rw [hb3 v.val (u8_lt v)]; simp, fun i hi hlt => ?_⟩
    rw [hb3 i hi]
    have : ¬ i = v.val := by omega
    cases hs : has a.isr i
    · simp [this]
    · have := hd i hi hs; omega
  obtain rfl := highest_unique ho hv
  simp only at he
  have ht : b.tmr = a.tmr := by rw [hb1]
  have hs : suppresses b = suppresses a := by rw [hb1]; rfl
  have hl : b.lint0_vector = a.lint0_vector := by rw [hb1]
  rw [ht, hs, hl] at he
  obtain ⟨⟨x, h1, h2, h3, h4, -⟩, he2⟩ := he
  refine ⟨⟨x, h1, h2, h3, h4⟩, fun i hi => ?_⟩
  rw [he2 i hi, hb3 i hi]
  by_cases h : i = v.val
  · subst h
    cases hs : has a.isr v.val
    · simp
    · have := hd v.val hi hs; omega
  · simp [h]

/-! ## Interrupts coming in -/

/-- While LINT0's remote IRR is set, the vector whose EOI clears it is requested or in service: that
EOI is still to come, so LINT0 can't be shut out for good. -/
def Waiting (a : Lapic) : Prop :=
  ∀ v, a.lint0_vector = some v → has a.irr v.val = true ∨ has a.isr v.val = true

/-- What every register access, timer tick, interrupt and EOI does to the requests and what is in
service: no request is lost, none is made for the vectors below 16, none goes into service (only
`acknowledge` does that), and LINT0 waits for nothing but an EOI still to come. -/
structure Keeps (a b : Lapic) : Prop where
  irr : ∀ i < 256, has a.irr i = true → has b.irr i = true
  new : ∀ i < 256, has b.irr i = true → has a.irr i = true ∨ 16 ≤ i
  isr : ∀ i < 256, has b.isr i = true → has a.isr i = true
  waiting : Waiting a → Waiting b

theorem Keeps.refl (a : Lapic) : Keeps a a :=
  ⟨fun _ _ h => h, fun _ _ h => .inl h, fun _ _ h => h, id⟩

theorem Keeps.trans {a b c : Lapic} (h : Keeps a b) (g : Keeps b c) : Keeps a c :=
  ⟨fun i hi ha => g.irr i hi (h.irr i hi ha),
    fun i hi hc => (g.new i hi hc).elim (h.new i hi) .inr,
    fun i hi hc => h.isr i hi (g.isr i hi hc), fun hw => g.waiting (h.waiting hw)⟩

/-- What everything but an EOI and LINT0's own interrupt does: at most, it adds requests. What is in
service and LINT0's remote IRR stay as they are. -/
structure Adds (a b : Lapic) : Prop where
  irr : ∀ i < 256, has a.irr i = true → has b.irr i = true
  new : ∀ i < 256, has b.irr i = true → has a.irr i = true ∨ 16 ≤ i
  isr : b.isr = a.isr
  lint0 : b.lint0_vector = a.lint0_vector

theorem Adds.keeps {a b : Lapic} (h : Adds a b) : Keeps a b :=
  ⟨h.irr, h.new, fun _ _ hs => by rw [← h.isr]; exact hs, fun hw v hv =>
    (hw v (by rw [← h.lint0]; exact hv)).imp (h.irr _ (u8_lt v)) fun hs => by rw [h.isr]; exact hs⟩

theorem Adds.same {a b : Lapic} (h1 : b.irr = a.irr) (h2 : b.isr = a.isr)
    (h3 : b.lint0_vector = a.lint0_vector) : Adds a b :=
  ⟨fun _ _ h => by rw [h1]; exact h, fun _ _ h => .inl (by rw [← h1]; exact h), h2, h3⟩

theorem Adds.refl (a : Lapic) : Adds a a := .same rfl rfl rfl

theorem Adds.trans {a b c : Lapic} (h : Adds a b) (g : Adds b c) : Adds a c :=
  ⟨fun i hi ha => g.irr i hi (h.irr i hi ha),
    fun i hi hc => (g.new i hi hc).elim (h.new i hi) .inr, g.isr.trans h.isr, g.lint0.trans h.lint0⟩

/-- No vector below 16 is requested or in service. -/
def Legal (a : Lapic) : Prop := ∀ i < 16, has a.irr i = false ∧ has a.isr i = false

theorem Keeps.legal {a b : Lapic} (h : Keeps a b) (ha : Legal a) : Legal b := by
  intro i hi
  obtain ⟨h1, h2⟩ := ha i hi
  constructor
  · by_contra hc
    rcases h.new i (by omega) (by simpa using hc) with h' | h'
    · simp [h1] at h'
    · omega
  · by_contra hc
    have := h.isr i (by omega) (by simpa using hc)
    simp [h2] at this

/-- `v` requested, as level- or edge-triggered, and nothing else changed but what is outside the
three 256-bit registers. -/
def Requested (a b : Lapic) (v : U8) (level : Bool) : Prop :=
  (∀ i < 256, has b.irr i = (has a.irr i || decide (i = v.val))) ∧
  (∀ i < 256, has b.tmr i = if i = v.val then level else has a.tmr i) ∧ b.isr = a.isr ∧
  b.lint0_vector = a.lint0_vector

theorem Requested.adds {a b : Lapic} {v : U8} {l : Bool} (h : Requested a b v l) (hv : 16 ≤ v.val) :
    Adds a b := by
  obtain ⟨h1, -, h3, h4⟩ := h
  refine ⟨fun i hi ha => by simp [h1 i hi, ha], fun i hi hb => ?_, h3, h4⟩
  rw [h1 i hi] at hb
  by_cases he : i = v.val
  · right; omega
  · left; simpa [he] using hb

@[step]
theorem latch_spec (a : Lapic) (v : U8) (l : Bool) :
    Lapic.latch a v l ⦃ b => Requested a b v l ⦄ := by
  unfold Lapic.latch
  step as ⟨x, hx⟩
  split
  · rename_i hl
    step as ⟨y, hy⟩
    refine ⟨hx, fun i hi => ?_, rfl, rfl⟩
    simp only [hy i hi, hl]
    by_cases h : i = v.val <;> simp [h]
  · rename_i hl
    step as ⟨y, hy⟩
    refine ⟨hx, fun i hi => ?_, rfl, rfl⟩
    simp only [hy i hi]
    by_cases h : i = v.val <;> simp [h, hl]

/-- `log_error` never panics, even for an error vector that is itself illegal. -/
@[step]
theorem log_error_spec (a : Lapic) (e : U32) : Lapic.log_error a e ⦃ b => Adds a b ⦄ := by
  unfold Lapic.log_error
  simp only [is_enabled_eq, lvt_masked_eq, esr_receive_eq, lift, Aeneas.Std.bind_ok]
  repeat' split
  all_goals first
    | (simp only [spec_ok]; exact .same rfl rfl rfl)
    | (refine spec_mono (latch_spec _ _ _) fun b hb => ?_
       have h := hb.adds (by scalar_tac)
       exact ⟨h.irr, h.new, h.isr, h.lint0⟩)

/-- `request` never panics. While the APIC is enabled a legal vector is always requested, with its
trigger mode; an illegal one never is; and a disabled APIC changes nothing. -/
@[step]
theorem request_spec (a : Lapic) (v : U8) (l : Bool) :
    Lapic.request a v l ⦃ b => Adds a b ∧ (enabled a = true → 16 ≤ v.val → Requested a b v l) ∧
      (enabled a = false → b = a) ⦄ := by
  unfold Lapic.request
  simp only [is_enabled_eq, esr_receive_eq, Aeneas.Std.bind_ok]
  split
  · rename_i he
    split
    · rename_i hlt
      have hlt : v.val < 16 := hlt
      step as ⟨b, hb⟩
      exact ⟨hb, fun _ h => by omega, fun h => by simp [he] at h⟩
    · rename_i hgeq
      have hgeq : 16 ≤ v.val := Nat.le_of_not_lt hgeq
      step as ⟨b, hb⟩
      exact ⟨hb.adds hgeq, fun _ _ => hb, fun h => by simp [he] at h⟩
  · rename_i he
    simp only [spec_ok]
    exact ⟨.refl a, fun h => absurd h he, fun _ => trivial⟩

/-- `accept` never panics. A fixed or lowest-priority interrupt with a legal vector is always
requested while the APIC is enabled, and asks nothing else of the CPU. Only INIT resets it, and only
ExtINT asks for the 8259's vector. -/
@[step]
theorem accept_spec (a : Lapic) (d : ipi.Delivery) (v : U8) (l : Bool) :
    Lapic.accept a d v l ⦃ e b => Adds a b ∧
      (d = .Fixed ∨ d = .LowestPriority → e = .None ∧
        (enabled a = true → 16 ≤ v.val → Requested a b v l)) ∧
      (e = .Init → d = .Init) ∧ (e = .ExtInt → d = .ExtInt) ⦄ := by
  unfold Lapic.accept
  simp only [is_off_eq, is_enabled_eq, Aeneas.Std.bind_ok]
  split
  · rename_i h
    simp only [spec_ok]
    refine ⟨.refl a, fun _ => ⟨rfl, fun he => ?_⟩, by simp, by simp⟩
    simp [enabled] at he
    simp [he.1] at h
  · cases d <;> simp only
    case Fixed =>
      step as ⟨b, h1, h2, h3⟩
      exact ⟨h1, fun _ => h2, by simp, by simp⟩
    case LowestPriority =>
      step as ⟨b, h1, h2, h3⟩
      exact ⟨h1, fun _ => h2, by simp, by simp⟩
    case ExtInt => split <;> simp [Adds.refl]
    all_goals simp [Adds.refl]

/-- A fixed interrupt for an enabled APIC is never lost: if nothing else is requested or in service
and the task priority is below its class, the CPU gets it. -/
theorem accept_pending (a : Lapic) (v : U8) (l : Bool) (he : enabled a = true) (hv : 16 ≤ v.val)
    (hq : ∀ i < 256, has a.irr i = false) (hs : ∀ i < 256, has a.isr i = false)
    (ht : a.tpr.val / 16 < v.val / 16) :
    Lapic.accept a .Fixed v l ⦃ _ b => enabled b = true → b.tpr = a.tpr →
      Lapic.pending b ⦃ r => r = some v ⦄ ⦄ := by
  refine spec_mono (accept_spec a .Fixed v l) ?_
  rintro ⟨e, b⟩ ⟨-, h, -⟩ hb hp
  obtain ⟨-, h⟩ := h (.inl rfl)
  obtain ⟨h1, -, h3, -⟩ := h he hv
  refine spec_mono (pending_spec b) fun r hr => (hr v).mpr ⟨hb, ⟨?_, ?_⟩, ?_, ?_⟩
  · rw [h1 _ (by scalar_tac)]; simp
  · intro i hi hlt
    rw [h1 i hi, hq i hi]
    simp; omega
  · rw [hp]; exact ht
  · intro i hi h; rw [h3, hs i hi] at h; cases h

/-- `lvt_delivery` never panics. INIT and ExtINT are for the two pins only. -/
@[step]
theorem lvt_delivery_spec (e : U32) (pin : Bool) :
    lvt_delivery e pin ⦃ o => o = some .Init ∨ o = some .ExtInt → pin = true ⦄ := by
  unfold lvt_delivery
  step* <;> simp_all

/-- A LINT entry is level-triggered: bit 15 is set, and the delivery mode, bits 10:8, is fixed. -/
def level (e : U32) : Bool := decide ((e &&& 34560#u32) = 32768#u32)

@[simp] theorem lint0_is_level_eq (a : Lapic) : Lapic.lint0_is_level a = ok (level a.lvt.lint0) := by
  simp only [Lapic.lint0_is_level, lvt_level_eq, lvt_delivery_eq, lift, Aeneas.Std.bind_ok]
  rw [show (32768#u32 ||| 1792#u32) = 34560#u32 by decide]
  rfl

/-- LINT0 may request its level-triggered interrupt: the APIC is enabled, the entry unmasked and
level-triggered, and no earlier one waits for its EOI. -/
def Open (a : Lapic) : Prop :=
  a.lint0_vector = none ∧ enabled a = true ∧ bit a.lvt.lint0 16 = false ∧ level a.lvt.lint0 = true

/-- `lint0_is_open` never panics, and is `Open`. -/
@[step]
theorem lint0_is_open_spec (a : Lapic) : Lapic.lint0_is_open a ⦃ r => r = true ↔ Open a ⦄ := by
  have h := test_bit a.lvt.lint0 65536#u32 16 (by decide) (by decide)
  have hz : (a.lvt.lint0 &&& 65536#u32) = 0#u32 ↔ bit a.lvt.lint0 16 = false := by rw [← h]; simp
  unfold Lapic.lint0_is_open Open
  cases hl : a.lint0_vector with
  | some v => simp
  | none =>
    simp only [is_enabled_eq, lint0_is_level_eq, lvt_masked_eq, lift, Aeneas.Std.bind_ok, hz]
    cases enabled a <;> cases bit a.lvt.lint0 16 <;> simp

/-- The vector of LINT0's entry. -/
def lint0Vector (a : Lapic) : Nat := a.lvt.lint0.val % 256

/-- `raise_level` never panics. When LINT0 is open and its vector legal, the vector is requested as
level-triggered and the remote IRR set for it; when it isn't open, nothing changes. -/
@[step]
theorem raise_level_spec (a : Lapic) :
    Lapic.raise_level a ⦃ b => Keeps a b ∧ (¬ Open a → b = a) ∧
      (Open a → 16 ≤ lint0Vector a → ∃ v : U8, v.val = lint0Vector a ∧ b.lint0_vector = some v ∧
        has b.irr v.val = true ∧ has b.tmr v.val = true ∧ b.isr = a.isr) ⦄ := by
  unfold Lapic.raise_level
  step as ⟨r, hr⟩
  split
  · rename_i ho
    have ho := hr.mp ho
    simp only [lift, Aeneas.Std.bind_ok]
    have hv : (UScalar.cast .U8 (a.lvt.lint0 &&& 255#u32) : U8).val = lint0Vector a := by
      have : (a.lvt.lint0 &&& 255#u32).val = a.lvt.lint0.val % 256 := by
        rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod a.lvt.lint0.val 8
      rw [UScalar.cast_val_eq, this, lint0Vector]
      simp
    generalize (UScalar.cast .U8 (a.lvt.lint0 &&& 255#u32) : U8) = v at hv
    step as ⟨b, h1, h2, h3⟩
    split
    · rename_i hgeq
      have hgeq : 16 ≤ v.val := hgeq
      obtain ⟨g1, g2, g3, -⟩ := h2 ho.2.1 hgeq
      have hi : has b.irr v.val = true := by rw [g1 _ (u8_lt v)]; simp
      simp only [spec_ok]
      refine ⟨⟨h1.irr, h1.new, h1.keeps.isr, fun _ w hw => .inl ?_⟩, fun h => absurd ho h, fun _ _ =>
        ⟨v, hv, rfl, hi, by rw [g2 _ (u8_lt v)]; simp, g3⟩⟩
      cases hw
      exact hi
    · rename_i hlt
      have hlt : ¬ 16 ≤ v.val := hlt
      simp only [spec_ok]
      exact ⟨h1.keeps, fun h => absurd ho h, fun _ h => absurd h (by omega)⟩
  · rename_i ho
    simp only [spec_ok]
    exact ⟨.refl a, fun _ => trivial, fun h => absurd (hr.mpr h) ho⟩

/-- `raise_edge` never panics, whatever the entry holds. The thermal and performance entries never ask
the CPU for an INIT or the 8259's vector. -/
@[step]
theorem raise_edge_spec (a : Lapic) (s : Source) :
    Lapic.raise_edge a s ⦃ e b => Adds a b ∧
      (s = .Thermal ∨ s = .Performance → e ≠ .Init ∧ e ≠ .ExtInt) ⦄ := by
  have same : ∀ p, Adds a { a with lvt := { a.lvt with performance := p } } := fun _ => .same rfl rfl rfl
  unfold Lapic.raise_edge
  refine spec_bind (Pₘ := fun p : U32 × Bool => s = .Thermal ∨ s = .Performance → p.2 = false)
    (by cases s <;> simp) ?_
  rintro ⟨entry, pin⟩ hp
  dsimp only at hp
  simp only [lvt_masked_eq, lift, Aeneas.Std.bind_ok]
  change (if (entry &&& 65536#u32 != 0#u32) = true then _ else _) ⦃ _ ⦄
  by_cases hm : (entry &&& 65536#u32 != 0#u32) = true
  · simp only [hm, ite_true, spec_ok]; exact ⟨.refl a, by simp⟩
  · simp only [hm]
    refine spec_bind (Pₘ := fun _ => True) (by cases s <;> simp) ?_
    rintro b -
    refine spec_bind (Pₘ := fun _ => True) (by cases b <;> simp) ?_
    rintro p -
    step as ⟨o, ho⟩
    cases o with
    | none => simp only [spec_ok]; exact ⟨same _, by simp⟩
    | some d =>
      dsimp only
      refine spec_mono (accept_spec _ d _ false) ?_
      rintro ⟨e, b⟩ ⟨h, -, h1, h2⟩
      refine ⟨⟨h.irr, h.new, h.isr, h.lint0⟩, fun hs => ?_⟩
      have hf := hp hs
      constructor
      · intro he; have := ho (.inl (by rw [h1 he])); simp [hf] at this
      · intro he; have := ho (.inr (by rw [h2 he])); simp [hf] at this

/-- `raise` never panics, whatever the LVT entry holds. While LINT0 is level-triggered:

- one that is open and has a legal vector is never lost: the vector is requested, as
  level-triggered, and the remote IRR set for it;
- one that isn't open, as while its last interrupt has no EOI, makes no second request and changes
  nothing.

The thermal and performance entries never ask for an INIT or the 8259's vector. -/
@[step]
theorem raise_spec (a : Lapic) (s : Source) : Lapic.raise a s ⦃ e b => Keeps a b ∧
    (s = .Lint0 → on a = true → level a.lvt.lint0 = true → e = .None ∧ (¬ Open a → b = a) ∧
      (Open a → 16 ≤ lint0Vector a → ∃ v : U8, v.val = lint0Vector a ∧ b.lint0_vector = some v ∧
        has b.irr v.val = true ∧ has b.tmr v.val = true ∧ b.isr = a.isr)) ∧
    (s = .Thermal ∨ s = .Performance → e ≠ .Init ∧ e ≠ .ExtInt) ⦄ := by
  unfold Lapic.raise
  simp only [is_off_eq, Aeneas.Std.bind_ok]
  cases hon : on a
  · cases s <;> simp [Keeps.refl]
  · cases s <;>
      simp only [Bool.not_true, Bool.false_eq_true, ite_true, ite_false, Aeneas.Std.bind_ok, lint0_is_level_eq]
    case Lint0 =>
      cases hl : level a.lvt.lint0 <;> simp only [Bool.false_eq_true, ite_true, ite_false]
      · step as ⟨e, b, h, h'⟩
        exact ⟨h.keeps, by simp, by simp⟩
      · step as ⟨b, h1, h2, h3⟩
        exact ⟨h1, h2, h3, by simp⟩
    case Lint1 =>
      step as ⟨e, b, h, h'⟩
      exact ⟨h.keeps, by simp, by simp⟩
    all_goals
      step as ⟨e, b, h, hi⟩
      exact ⟨h.keeps, by simp, by simpa using hi⟩

/-- No LINT0 interrupt is lost: one raised while an earlier one waits changes nothing, and the EOI of
the earlier one's vector says to raise it again, whether or not the I/O APICs hear of that EOI; then
LINT0 waits for nothing. -/
theorem lint0_again (a : Lapic) (v : U8) (hw : a.lint0_vector = some v) (hs : Highest a.isr (some v)) :
    Lapic.raise_level a ⦃ b => b = a ⦄ ∧
    Lapic.eoi a ⦃ r b => (∃ e, r = some e ∧ e.lint0 = true) ∧ b.lint0_vector = none ⦄ := by
  constructor
  · refine spec_mono (raise_level_spec a) fun b hb => hb.2.1 fun h => ?_
    rw [h.1] at hw; cases hw
  · refine spec_mono (eoi_spec a) ?_
    rintro ⟨r, b⟩ ⟨o, ho, -, h⟩
    obtain rfl := highest_unique ho hs
    obtain ⟨⟨e, h1, -, -, h2, h3⟩, -⟩ := h
    have he := h2.mpr hw
    exact ⟨⟨e, h1, he⟩, by rw [h3, he]; rfl⟩

/-! ## The timer -/

/-- What the divide configuration divides by: bits 3, 1 and 0 as a number count 2, 4, up to 128, and
then 1. -/
def div (x : U32) : Nat := 2 ^ ((4 * (x.val / 8 % 2) + x.val % 4 + 1) % 8)

theorem div_table : div 0#u32 = 2 ∧ div 1#u32 = 4 ∧ div 2#u32 = 8 ∧ div 3#u32 = 16 ∧
    div 8#u32 = 32 ∧ div 9#u32 = 64 ∧ div 10#u32 = 128 ∧ div 11#u32 = 1 := by decide

theorem div_pos (x : U32) : 0 < div x := Nat.two_pow_pos _
theorem div_le (x : U32) : div x ≤ 128 := by
  have : (4 * (x.val / 8 % 2) + x.val % 4 + 1) % 8 ≤ 7 := by omega
  exact Nat.pow_le_pow_right (by decide) this

/-- `divisor` never panics, and is `div`. -/
@[step]
theorem divisor_spec (x : U32) : timer.divisor x ⦃ d => d.val = div x ⦄ := by
  unfold timer.divisor
  step as ⟨i, hi, hib⟩
  step as ⟨i1, h1, h1b⟩
  step as ⟨i2, h2, h2b⟩
  step as ⟨n, hn, hnb⟩
  have key : n.val = 4 * (x.val / 8 % 2) + x.val % 4 := by
    have e1 : i1.val = 4 * (x.val / 8 % 2) := by
      rw [h1, UScalar.val_and, hi]
      show x.val >>> 1 &&& 2 ^ 2 = _
      rw [Nat.and_two_pow, Nat.testBit_shiftRight, Nat.testBit_eq_decide_div_mod_eq]
      rcases Nat.mod_two_eq_zero_or_one (x.val / 8) with h | h <;> simp [h]
    have e2 : i2.val = x.val % 4 := by
      rw [h2, UScalar.val_and]
      exact Nat.and_two_pow_sub_one_eq_mod x.val 2
    have e3 : n.val = i1.val ||| i2.val := by rw [hn, UScalar.val_or]
    rw [e3, e1, e2]
    exact (Nat.two_pow_add_eq_or_of_lt (i := 2) (Nat.mod_lt _ (by decide)) _).symm
  have hlt : n.val < 8 := by omega
  unfold div
  rw [← key]
  repeat' split
  all_goals simp only [spec_ok]
  case isFalse.isFalse.isFalse.isFalse.isFalse.isFalse.isFalse =>
    have : n.val = 7 := by scalar_tac
    rw [this]; rfl
  all_goals rename_i h; rw [h]; rfl

/-- `saturating_sub` is `Nat` subtraction. -/
theorem saturating_sub_val (x y : U64) :
    (core.num.U64.saturating_sub x y).val = x.val - y.val := by
  have := x.hBounds
  simp only [core.num.U64.saturating_sub, UScalar.saturating_sub]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp [UScalarTy.U64_numBits_eq] at *
  omega

/-- `saturating_add` stops at `u64::MAX`. -/
theorem saturating_add_val (x y : U64) :
    (core.num.U64.saturating_add x y).val = min (x.val + y.val) (2 ^ 64 - 1) := by
  have := x.hBounds; have := y.hBounds
  have hmax : UScalar.max UScalarTy.U64 = 2 ^ 64 - 1 := by
    simp [U64.max, U64.numBits_def]
  simp only [core.num.U64.saturating_add, UScalar.saturating_add, hmax]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp only [UScalarTy.U64_numBits_eq] at *
  omega

/-- `elapsed` never panics: whole counts since `start`, none for a time before it. -/
@[step]
theorem elapsed_spec (t : timer.Timer) (k : U64) :
    timer.Timer.elapsed t k ⦃ g => g.val = (k.val - t.start.val) / div t.divide ⦄ := by
  unfold timer.Timer.elapsed
  have hs := saturating_sub_val k t.start
  simp only [lift, Aeneas.Std.bind_ok]
  step as ⟨d, hd⟩
  have := div_pos t.divide
  step as ⟨g, hg⟩
  rw [hg, hs, hd]

@[step]
theorem mode_spec (l : U32) : timer.mode l ⦃ _ => True ⦄ := by
  unfold timer.mode
  step*

/-- Whether a mode counts the initial count down. -/
def counting : timer.Mode → Bool
  | .OneShot | .Periodic => true
  | _ => false

def periodic : timer.Mode → Bool
  | .Periodic => true
  | _ => false

@[simp] theorem counts_eq (m : timer.Mode) : timer.counts m = ok (counting m) := by
  cases m <;> rfl

/-- A periodic timer's count `past` counts after it reached 0. -/
def reload (t : timer.Timer) (past : Nat) : Nat :=
  if t.initial.val = 0 then 0 else t.initial.val - past % t.initial.val

@[step]
theorem reloaded_spec (t : timer.Timer) (p : U64) :
    timer.Timer.reloaded t p ⦃ c => c.val = reload t p.val ⦄ := by
  unfold timer.Timer.reloaded reload
  split
  · rename_i h; simp [h]
  · rename_i h
    have h0 : t.initial.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
    step as ⟨i, hi⟩
    have hi' : i.val = t.initial.val := by rw [hi]; simp
    step as ⟨r, hr⟩
    have hlt : r.val < t.initial.val := by rw [hr, hi']; exact Nat.mod_lt _ (by omega)
    step as ⟨q, hq⟩
    have hq' : q.val = r.val := by rw [hq]; simp [UScalar.cast_val_eq]; scalar_tac
    step as ⟨c, hc⟩
    simp only [h0, ite_false]
    rw [hc, hq', hr, hi']

/-- The current count: `count` less the counts gone, then 0, or for a periodic timer the reloaded
count. 0 when stopped or in a mode that doesn't count. -/
def currentOf (t : timer.Timer) (m : timer.Mode) (ticks : Nat) : Nat :=
  let gone := (ticks - t.start.val) / div t.divide
  if t.count.val = 0 ∨ counting m = false then 0
  else if gone < t.count.val then t.count.val - gone
  else if periodic m = true then reload t (gone - t.count.val)
  else 0

/-- `current` never panics, for any time, before `start` or long after. -/
@[step]
theorem current_spec (t : timer.Timer) (m : timer.Mode) (k : U64) :
    timer.Timer.current t m k ⦃ c => c.val = currentOf t m k.val ⦄ := by
  unfold timer.Timer.current currentOf
  simp only [counts_eq, Aeneas.Std.bind_ok, lift]
  split
  · rename_i h; simp [h]
  · rename_i h
    have h0 : t.count.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
    split
    · rename_i hm
      step as ⟨g, hg⟩
      simp only [h0, hm, Bool.true_eq_false, or_self, ite_false, ← hg]
      have hc : (UScalar.cast .U64 t.count : U64).val = t.count.val := by simp
      split
      · rename_i hlt
        have hlt : g.val < t.count.val := by rw [← hc]; exact hlt
        have hq : (UScalar.cast .U32 g : U32).val = g.val := by
          simp [UScalar.cast_val_eq]; scalar_tac
        step as ⟨c, hc'⟩
        simp only [hlt, ite_true]
        rw [hc', hq]
      · rename_i hgeq
        have hgeq : ¬ g.val < t.count.val := by rw [← hc]; exact hgeq
        simp only [hgeq, ite_false]
        cases m
        case Periodic =>
          step as ⟨p, hp⟩
          step as ⟨c, hc'⟩
          rw [hc', hp, hc]
          simp [periodic]
        all_goals simp [periodic]
    · rename_i hm
      simp [hm]

/-- A counting timer reached 0 by `ticks`. -/
def Due (t : timer.Timer) (ticks : Nat) : Prop :=
  t.count.val ≠ 0 ∧ t.count.val * div t.divide ≤ ticks - t.start.val

/-- What `advance` leaves of a counting timer that expired: the count it has at `now`, as of the last
whole count, so the timer keeps its phase. -/
def Advanced (t u : timer.Timer) (m : timer.Mode) (ticks : Nat) : Prop :=
  u = { t with count := u.count, start := u.start } ∧ u.count.val = currentOf t m ticks ∧
    u.start.val ≤ ticks ∧ ticks - u.start.val < div t.divide ∧
    ∃ n, u.start.val = t.start.val + n * div t.divide

theorem advance_counting (t : timer.Timer) (m : timer.Mode) (now : timer.Time) (hm : counting m = true) :
    timer.Timer.advance t m now ⦃ r u => (r = true ↔ Due t now.ticks.val) ∧
      (r = false → u = t) ∧ (r = true → Advanced t u m now.ticks.val) ⦄ := by
  have hd := div_pos t.divide
  have run : ∀ m, (do
      let gone ← timer.Timer.elapsed t now.ticks
      if t.count = 0#u32 then ok (false, t)
      else do
        let i ← lift (UScalar.cast .U64 t.count)
        if gone < i then ok (false, t)
        else do
          let i1 ← timer.Timer.current t m now.ticks
          let i2 ← timer.divisor t.divide
          let i3 ← gone * i2
          let i4 ← t.start + i3
          ok (true, { t with count := i1, start := i4 })) ⦃ r u => (r = true ↔ Due t now.ticks.val) ∧
      (r = false → u = t) ∧ (r = true → Advanced t u m now.ticks.val) ⦄ := by
    intro m
    step as ⟨g, hg⟩
    have hc : (UScalar.cast .U64 t.count : U64).val = t.count.val := by simp
    split
    · rename_i h
      simp [Due, h]
    · rename_i h
      have h0 : t.count.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
      simp only [lift, Aeneas.Std.bind_ok]
      have hdue : Due t now.ticks.val ↔ t.count.val ≤ g.val := by
        unfold Due
        rw [hg, Nat.le_div_iff_mul_le hd]
        exact ⟨fun h => h.2, fun h => ⟨h0, h⟩⟩
      split
      · rename_i hlt
        have hlt : g.val < t.count.val := by rw [← hc]; exact hlt
        simp only [spec_ok, hdue]
        exact ⟨by simp; omega, by simp, by simp⟩
      · rename_i hgeq
        have hgeq : t.count.val ≤ g.val := by rw [← hc]; exact Nat.le_of_not_lt hgeq
        have hgd : g.val * div t.divide ≤ now.ticks.val - t.start.val := by
          rw [hg]; exact Nat.div_mul_le_self _ _
        have hpos : t.count.val * div t.divide ≤ g.val * div t.divide := Nat.mul_le_mul_right _ hgeq
        have hrem : (now.ticks.val - t.start.val) - g.val * div t.divide < div t.divide := by
          have := Nat.mod_lt (now.ticks.val - t.start.val) hd
          have := Nat.div_add_mod' (now.ticks.val - t.start.val) (div t.divide)
          rw [← hg] at this
          omega
        have hone : 0 < g.val * div t.divide := Nat.mul_pos (by omega) hd
        have hmax := now.ticks.hBounds
        step as ⟨c, hc'⟩
        step as ⟨d, hd'⟩
        rw [← hd'] at hgd hrem hone
        step as ⟨x, hx⟩
        · have : now.ticks.val ≤ U64.max := by scalar_tac
          omega
        have hs : t.start.val + x.val ≤ U64.max := by
          have : now.ticks.val ≤ U64.max := by scalar_tac
          omega
        step as ⟨y, hy⟩
        rw [hx] at hy
        refine ⟨by simp [hdue, hgeq], fun h => (by cases h),
          fun _ => ⟨rfl, hc', ?_, ?_, g.val, by rw [hy, hd']⟩⟩
        · show y.val ≤ _; omega
        · show _ - y.val < _; omega
  cases m <;> simp [counting] at hm
  · exact run _
  · exact run _

/-- `advance` never panics, for any state and time, and says exactly whether the timer expired: a
counting timer when its count reached 0 by `now`, a TSC deadline when the TSC reached it, and in the
reserved mode never. Expiring disarms the deadline; a counting timer goes on in phase. -/
@[step]
theorem timer_advance_spec (t : timer.Timer) (m : timer.Mode) (now : timer.Time) :
    timer.Timer.advance t m now ⦃ r u => (r = false → u = t) ∧ match m with
      | .TscDeadline => (r = true ↔ t.deadline.val ≠ 0 ∧ t.deadline.val ≤ now.tsc.val) ∧
          (r = true → u = { t with deadline := 0#u64 })
      | .Reserved => r = false
      | m => (r = true ↔ Due t now.ticks.val) ∧ (r = true → Advanced t u m now.ticks.val) ⦄ := by
  cases m
  case OneShot =>
    refine spec_mono (advance_counting t _ now rfl) ?_
    rintro ⟨r, u⟩ ⟨h1, h2, h3⟩; exact ⟨h2, h1, h3⟩
  case Periodic =>
    refine spec_mono (advance_counting t _ now rfl) ?_
    rintro ⟨r, u⟩ ⟨h1, h2, h3⟩; exact ⟨h2, h1, h3⟩
  case Reserved => simp [timer.Timer.advance]
  case TscDeadline =>
    unfold timer.Timer.advance
    simp only
    split
    · rename_i h; simp [h]
    · rename_i h
      have h0 : t.deadline.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
      split
      · rename_i hlt
        have hlt : now.tsc.val < t.deadline.val := hlt
        simp only [spec_ok]
        exact ⟨fun _ => rfl, by simp; omega, by simp⟩
      · rename_i hgeq
        have hgeq : t.deadline.val ≤ now.tsc.val := Nat.le_of_not_lt hgeq
        simp only [spec_ok]
        exact ⟨by simp, by simp [h0, hgeq], fun _ => rfl⟩

/-- When a counting timer reaches 0. -/
def expiry (t : timer.Timer) : Nat := t.start.val + t.count.val * div t.divide

/-- `next_expiry` never panics: the TSC deadline, or the tick the count reaches 0 at, `u64::MAX` if
that is past it. -/
@[step]
theorem next_expiry_spec (t : timer.Timer) (m : timer.Mode) :
    timer.Timer.next_expiry t m ⦃ w => match m with
      | .TscDeadline => w = if t.deadline.val = 0 then none else some (.Tsc t.deadline)
      | .Reserved => w = none
      | _ => if t.count.val = 0 then w = none
          else ∃ k, w = some (.Ticks k) ∧ k.val = min (expiry t) (2 ^ 64 - 1) ⦄ := by
  have run : (if t.count = 0#u32 then ok none
      else do
        let i ← lift (UScalar.cast .U64 t.count)
        let i1 ← timer.divisor t.divide
        let span ← i * i1
        let i2 ← lift (core.num.U64.saturating_add t.start span)
        ok (some (timer.Wake.Ticks i2))) ⦃ w => if t.count.val = 0 then w = none
          else ∃ k, w = some (.Ticks k) ∧ k.val = min (expiry t) (2 ^ 64 - 1) ⦄ := by
    split
    · rename_i h; simp [h]
    · rename_i h
      have h0 : t.count.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
      have hc : (UScalar.cast .U64 t.count : U64).val = t.count.val := by simp
      simp only [lift, Aeneas.Std.bind_ok, h0, ite_false]
      step as ⟨d, hd⟩
      have hle := div_le t.divide
      have hb : t.count.val * d.val ≤ 2 ^ 32 * 128 :=
        Nat.mul_le_mul (by scalar_tac) (by omega)
      step as ⟨x, hx⟩
      refine ⟨_, rfl, ?_⟩
      rw [saturating_add_val, hx, hc, hd]; rfl
  cases m
  case OneShot => exact run
  case Periodic => exact run
  case Reserved => simp [timer.Timer.next_expiry]
  case TscDeadline =>
    unfold timer.Timer.next_expiry
    simp only
    split
    · rename_i h; simp [h]
    · rename_i h
      have h0 : t.deadline.val ≠ 0 := fun hz => h (UScalar.eq_of_val_eq hz)
      simp [h0]

/-- The wakeup is on time: a counting timer whose next expiry is `k`, below `u64::MAX`, has expired
at `now` exactly when `now` has reached `k`. -/
theorem wakes_on_time (t : timer.Timer) (m : timer.Mode) (hm : counting m = true) :
    timer.Timer.next_expiry t m ⦃ w => ∀ k, w = some (.Ticks k) → k.val < 2 ^ 64 - 1 → ∀ now,
      timer.Timer.advance t m now ⦃ r _ => r = true ↔ k.val ≤ now.ticks.val ⦄ ⦄ := by
  refine spec_mono (next_expiry_spec t m) ?_
  intro w hw k hk hlt now
  have hw : if t.count.val = 0 then w = none
      else ∃ k, w = some (.Ticks k) ∧ k.val = min (expiry t) (2 ^ 64 - 1) := by
    cases m <;> simp [counting] at hm <;> exact hw
  refine spec_mono (advance_counting t m now hm) ?_
  rintro ⟨r, u⟩ ⟨h1, -⟩
  show r = true ↔ _
  rw [h1]
  subst hk
  by_cases h0 : t.count.val = 0
  · simp [h0] at hw
  · simp only [h0, ite_false] at hw
    obtain ⟨k', hk', hv⟩ := hw
    obtain rfl : k = k' := by simpa using hk'
    have hpos : 0 < t.count.val * div t.divide := Nat.mul_pos (by omega) (div_pos _)
    unfold Due expiry at *
    constructor
    · rintro ⟨-, h⟩; omega
    · intro h; exact ⟨h0, by omega⟩

/-- A one-shot timer expires once: then it is stopped, whatever the time. -/
theorem one_shot_once (t : timer.Timer) (now later : timer.Time) :
    timer.Timer.advance t .OneShot now ⦃ r u => r = true →
      timer.Timer.advance u .OneShot later ⦃ q _ => q = false ⦄ ⦄ := by
  refine spec_mono (advance_counting t _ now rfl) ?_
  rintro ⟨r, u⟩ ⟨h1, -, h3⟩ hr
  obtain ⟨h0, hd⟩ := h1.mp hr
  obtain ⟨-, hc, -⟩ := h3 hr
  have hz : u.count.val = 0 := by
    rw [hc]
    have : ¬ (now.ticks.val - t.start.val) / div t.divide < t.count.val :=
      Nat.not_lt.mpr ((Nat.le_div_iff_mul_le (div_pos _)).mpr hd)
    simp [currentOf, h0, counting, periodic, this]
  refine spec_mono (advance_counting u _ later rfl) ?_
  rintro ⟨q, w⟩ ⟨g1, -⟩
  cases q
  · rfl
  · exact absurd hz (g1.mp rfl).1

/-- A periodic timer goes on: after it expires its count runs again, unless the initial count is 0,
and it is no higher than that. -/
theorem periodic_goes_on (t : timer.Timer) (now : timer.Time) (hi : t.initial.val ≠ 0) :
    timer.Timer.advance t .Periodic now ⦃ r u => r = true →
      0 < u.count.val ∧ u.count.val ≤ t.initial.val ⦄ := by
  refine spec_mono (advance_counting t _ now rfl) ?_
  rintro ⟨r, u⟩ ⟨h1, -, h3⟩ hr
  obtain ⟨h0, hd⟩ := h1.mp hr
  obtain ⟨-, hc, -⟩ := h3 hr
  have hgeq : ¬ (now.ticks.val - t.start.val) / div t.divide < t.count.val :=
    Nat.not_lt.mpr ((Nat.le_div_iff_mul_le (div_pos _)).mpr hd)
  have hlt := Nat.mod_lt ((now.ticks.val - t.start.val) / div t.divide - t.count.val) (Nat.pos_of_ne_zero hi)
  rw [hc]
  simp only [currentOf, h0, counting, periodic, hgeq, reload, hi, Bool.true_eq_false, or_self, ite_false, ite_true]
  omega

/-! ## Registers -/

@[step]
theorem set_initial_spec (t : timer.Timer) (m : timer.Mode) (v : U32) (k : U64) :
    timer.Timer.set_initial t m v k ⦃ _ => True ⦄ := by
  unfold timer.Timer.set_initial; cases m <;> simp [counting]

@[step]
theorem set_divide_spec (t : timer.Timer) (m : timer.Mode) (v : U32) (k : U64) :
    timer.Timer.set_divide t m v k ⦃ _ => True ⦄ := by
  unfold timer.Timer.set_divide; step*

@[step]
theorem change_mode_spec (t : timer.Timer) (m n : timer.Mode) :
    timer.Timer.change_mode t m n ⦃ _ => True ⦄ := by
  unfold timer.Timer.change_mode; cases m <;> cases n <;> simp [counting]

@[step]
theorem set_deadline_spec (t : timer.Timer) (m : timer.Mode) (v : U64) :
    timer.Timer.set_deadline t m v ⦃ _ => True ⦄ := by
  unfold timer.Timer.set_deadline; cases m <;> simp

/-- `Lapic.advance` never panics. -/
@[step]
theorem advance_spec (a : Lapic) (now : timer.Time) : Lapic.advance a now ⦃ b => Adds a b ⦄ := by
  unfold Lapic.advance
  step as ⟨m⟩
  step with (timer_advance_spec a.timer m now) as ⟨r, t⟩
  simp only [lvt_masked_eq, lift, Aeneas.Std.bind_ok]
  split
  · split
    · refine spec_mono (request_spec _ _ _) fun b hb => ?_
      have h := hb.1
      exact ⟨h.irr, h.new, h.isr, h.lint0⟩
    · simp only [spec_ok]; exact .same rfl rfl rfl
  · simp only [spec_ok]; exact .same rfl rfl rfl

@[step]
theorem next_timer_spec (a : Lapic) : Lapic.next_timer a ⦃ _ => True ⦄ := by
  unfold Lapic.next_timer
  simp only [lvt_masked_eq, lift, Aeneas.Std.bind_ok]
  split
  · simp
  · step as ⟨m⟩
    exact spec_mono (next_expiry_spec _ _) fun _ _ => trivial

@[step]
theorem tsc_deadline_spec (a : Lapic) (now : timer.Time) :
    Lapic.tsc_deadline a now ⦃ _ b => Adds a b ⦄ := by
  unfold Lapic.tsc_deadline
  step as ⟨b, hb⟩
  exact hb

@[step]
theorem set_tsc_deadline_spec (a : Lapic) (v : U64) (now : timer.Time) :
    Lapic.set_tsc_deadline a v now ⦃ b => Adds a b ⦄ := by
  unfold Lapic.set_tsc_deadline
  step as ⟨b, hb⟩
  step as ⟨m⟩
  step as ⟨t⟩
  step as ⟨c, hc⟩
  exact hb.trans ⟨hc.irr, hc.new, hc.isr, hc.lint0⟩

/-- How the guest reaches the registers: the APIC is on in x2APIC mode. -/
def x2 (a : Lapic) : Bool := a.base.bv.getLsbD 10

def accessOf (a : Lapic) : Access :=
  if on a then (if x2 a then .X2Apic else .XApic) else .Disabled

@[simp] theorem access_eq (a : Lapic) : Lapic.access a = ok (accessOf a) := by
  have h := test_bit64 a.base 2048#u64 11 (by decide)
  have g := test_bit64 a.base 1024#u64 10 (by decide)
  simp only [Lapic.access, access_of, base_enable_eq, base_x2apic_eq, Aeneas.Std.bind_ok, lift]
  by_cases h1 : (a.base &&& 2048#u64) = 0#u64
  · have ho : on a = false := h.mp h1
    simp only [h1, ite_true, accessOf, ho, Bool.false_eq_true, ite_false]
  · have ho : on a = true := by
      cases hc : on a
      · exact absurd (h.mpr hc) h1
      · rfl
    simp only [h1, ite_false, accessOf, ho, ite_true]
    by_cases h2 : (a.base &&& 1024#u64) = 0#u64
    · have hx : x2 a = false := g.mp h2
      simp only [h2, ite_true, hx, Bool.false_eq_true, ite_false]
    · have hx : x2 a = true := by
        cases hc : x2 a
        · exact absurd (g.mpr hc) h2
        · rfl
      simp only [h2, ite_false, hx, ite_true]

@[step]
theorem access_of_spec (b : U64) : access_of b ⦃ _ => True ⦄ := by
  simp only [access_of, base_enable_eq, base_x2apic_eq, Aeneas.Std.bind_ok, lift]
  split <;> [skip; split] <;> simp

@[step]
theorem logical_id_spec (a : Lapic) : Lapic.logical_id a ⦃ _ => True ⦄ := by
  unfold Lapic.logical_id
  simp only [access_eq, Aeneas.Std.bind_ok]
  cases accessOf a <;> simp only
  case X2Apic =>
    step as ⟨i⟩
    step as ⟨j⟩
    step as ⟨k, hk⟩
    have : k.val ≤ 15 := by rw [hk, UScalar.val_and]; exact Nat.and_le_right
    step as ⟨m⟩
  all_goals simp

/-- `is_destination` never panics. An APIC that is off is no interrupt's destination, and a broadcast
reaches every other. -/
@[step]
theorem is_destination_spec (a : Lapic) (d : U32) (l : Bool) :
    Lapic.is_destination a d l ⦃ r => (on a = false → r = false) ∧
      (on a = true → d.val = 2 ^ 32 - 1 → r = true) ⦄ := by
  unfold Lapic.is_destination
  simp only [access_eq, Aeneas.Std.bind_ok]
  have hb : ¬ d = ipi.BROADCAST → d.val ≠ 2 ^ 32 - 1 := fun h hv => h (by
    apply UScalar.eq_of_val_eq; rw [hv]; simp [ipi.BROADCAST])
  cases ho : on a
  · simp [accessOf, ho]
  · cases hx : x2 a <;> simp only [accessOf, ho, hx, Bool.false_eq_true, ite_true, ite_false]
    all_goals
      split
      · simp
      · rename_i h
        refine spec_mono (P₀ := fun _ => True) ?_ fun r _ => ⟨by simp, fun _ hv => absurd hv (hb h)⟩
        clear hb h
        step*

/-- `is_target` never panics. A shorthand names exactly who it says, of the APICs that are on. -/
@[step]
theorem is_target_spec (a : Lapic) (t : ipi.Target) (s : Bool) :
    Lapic.is_target a t s ⦃ r => (on a = false → r = false) ∧ (on a = true → match t with
      | .Myself => r = s
      | .All => r = true
      | .AllButSelf => r = !s
      | .Apic _ _ => True) ⦄ := by
  unfold Lapic.is_target
  simp only [is_off_eq, Aeneas.Std.bind_ok]
  cases ho : on a
  · simp
  · cases t
    case Apic d l =>
      simp only [Bool.not_true, Bool.false_eq_true, ite_false]
      refine spec_mono (is_destination_spec a d l) fun _ _ => by simp
    all_goals simp

@[step]
theorem arbitration_priority_spec (a : Lapic) :
    Lapic.arbitration_priority a ⦃ r => r.isSome = enabled a ⦄ := by
  unfold Lapic.arbitration_priority
  simp only [is_enabled_eq, Aeneas.Std.bind_ok]
  split
  · rename_i h
    step as ⟨p⟩
    simp [h]
  · rename_i h
    simp [h]

/-- `delivery` never panics. Lowest priority is reserved in x2APIC mode. -/
@[step]
theorem delivery_spec (i : U64) (x : Bool) :
    ipi.delivery i x ⦃ o => o = some .LowestPriority → x = false ⦄ := by
  unfold ipi.delivery; step*

@[step]
theorem message_destination_spec (d : U8) :
    ipi.message_destination d ⦃ r => r.val = if d.val = 255 then 2 ^ 32 - 1 else d.val ⦄ := by
  unfold ipi.message_destination
  split
  · rename_i h; simp [h, ipi.BROADCAST]
  · rename_i h
    have : d.val ≠ 255 := fun hv => h (UScalar.eq_of_val_eq hv)
    simp [this]

@[step]
theorem target_spec (i : U64) (x : Bool) : ipi.target i x ⦃ _ => True ⦄ := by
  unfold ipi.target
  simp only [ipi_logical_eq, Aeneas.Std.bind_ok]
  step*

/-- `decode` never panics, and never sends a fixed or lowest-priority IPI with a vector below 16, nor
anything but a fixed one to a shorthand that includes the sender, nor a lowest-priority one in x2APIC
mode. -/
@[step]
theorem decode_spec (i : U64) (x : Bool) :
    ipi.decode i x ⦃ c => ∀ m, c = .Send m →
      (m.delivery = .Fixed ∨ m.delivery = .LowestPriority → 16 ≤ m.vector.val) ∧
      (m.target = .Myself ∨ m.target = .All → m.delivery = .Fixed) ∧
      (m.delivery = .LowestPriority → x = false) ⦄ := by
  have de : ∀ d, ipi.is_deassert i d ⦃ _ => True ⦄ := by
    intro d
    unfold ipi.is_deassert
    simp only [ipi_level_eq, ipi_assert_eq, lift, Aeneas.Std.bind_ok]
    cases d <;> simp
    split <;> simp
  have al : ∀ d t, ipi.allowed d t ⦃ r => r = true → (t = .Myself ∨ t = .All → d = .Fixed) ⦄ := by
    intro d t
    unfold ipi.allowed
    cases t <;> cases d <;> simp
  have fin : ∀ (d : ipi.Delivery) (v : U8) (t : ipi.Target),
      (d = .Fixed ∨ d = .LowestPriority → 16 ≤ v.val) → (d = .LowestPriority → x = false) → (do
        let b ← ipi.is_deassert i d
        if b then ok ipi.Command.Nothing
        else do
          let b1 ← ipi.allowed d t
          if b1 then ok (ipi.Command.Send { delivery := d, vector := v, target := t })
          else ok ipi.Command.Nothing) ⦃ c => ∀ m, c = .Send m →
      (m.delivery = .Fixed ∨ m.delivery = .LowestPriority → 16 ≤ m.vector.val) ∧
      (m.target = .Myself ∨ m.target = .All → m.delivery = .Fixed) ∧
      (m.delivery = .LowestPriority → x = false) ⦄ := by
    intro d v t hv hx
    refine spec_bind (de d) fun b _ => ?_
    cases b
    · simp only [Bool.false_eq_true, ite_false]
      refine spec_bind (al d t) fun b1 hb1 => ?_
      cases b1
      · simp
      · simp only [ite_true, spec_ok]
        rintro m hm
        cases hm
        exact ⟨hv, hb1 rfl, hx⟩
    · simp
  unfold ipi.decode
  simp only [lift, Aeneas.Std.bind_ok]
  generalize UScalar.cast .U8 (i &&& 255#u64) = v
  step as ⟨o, ho⟩
  cases o with
  | none => simp
  | some d =>
    have ho : d = .LowestPriority → x = false := fun h => ho (by rw [h])
    simp only
    step as ⟨t⟩
    split
    · cases d <;> simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_true, ite_false]
      case Fixed => simp
      case LowestPriority => simp
      all_goals exact fin _ _ _ (by simp) (by simp)
    · rename_i h
      exact fin _ _ _ (fun _ => Nat.le_of_not_lt h) ho

/-- `register` never panics, and names a word of the ISR, TMR or IRR exactly for its eight indices, so
the lookup is of a word that exists. -/
@[step]
theorem register_spec (i : U8) :
    regs.register i ⦃ r => ∀ w : U8, (r = .Isr w ↔ w.val < 8 ∧ i.val = 16 + w.val) ∧
      (r = .Tmr w ↔ w.val < 8 ∧ i.val = 24 + w.val) ∧ (r = .Irr w ↔ w.val < 8 ∧ i.val = 32 + w.val) ⦄ := by
  have hi := i.hBounds
  unfold regs.register
  split
  · split
    · step as ⟨j, hj⟩
      step as ⟨k, hk⟩
      split
      · simp only [spec_ok, regs.Reg.Isr.injEq, reduceCtorEq, false_iff]
        intro w
        refine ⟨⟨fun h => ?_, fun h => UScalar.eq_of_val_eq ?_⟩, ?_, ?_⟩ <;> try subst h
        all_goals scalar_tac
      · split
        · simp only [spec_ok, regs.Reg.Tmr.injEq, reduceCtorEq, false_iff]
          intro w
          refine ⟨?_, ⟨fun h => ?_, fun h => UScalar.eq_of_val_eq ?_⟩, ?_⟩ <;> try subst h
          all_goals scalar_tac
        · simp only [spec_ok, regs.Reg.Irr.injEq, reduceCtorEq, false_iff]
          intro w
          refine ⟨?_, ?_, ⟨fun h => ?_, fun h => UScalar.eq_of_val_eq ?_⟩⟩ <;> try subst h
          all_goals scalar_tac
    · split <;> simp only [spec_ok, reduceCtorEq, false_iff] <;> intro w <;>
        refine ⟨?_, ?_, ?_⟩ <;> scalar_tac
  · split <;> simp only [spec_ok, reduceCtorEq, false_iff] <;> intro w <;>
      refine ⟨?_, ?_, ?_⟩ <;> scalar_tac

@[step]
theorem lint0_value_spec (a : Lapic) :
    Lapic.lint0_value a ⦃ r => a.lint0_vector ≠ none → bit r 14 = true ⦄ := by
  unfold Lapic.lint0_value
  cases a.lint0_vector with
  | none => simp
  | some v =>
    simp only [remote_irr_eq, Aeneas.Std.bind_ok, spec_ok]
    intro _
    rw [bit_or, show bit 16384#u32 14 = true by decide, Bool.or_true]

/-- The registers that read the same in both modes: `register_value` never panics. -/
@[step]
theorem register_value_spec (a : Lapic) (r : regs.Reg) (now : timer.Time) :
    Lapic.register_value a r now ⦃ _ => True ⦄ := by
  have w : ∀ (b : Array U32 8#usize) (i : U8), (do
      let i1 ← i % 8#u8
      let i2 ← lift (UScalar.cast .Usize i1)
      Array.index_usize b i2) ⦃ _ => True ⦄ := by
    intro b i
    have := len8 b
    step*
  unfold Lapic.register_value
  cases r
  case Isr i => exact w _ i
  case Tmr i => exact w _ i
  case Irr i => exact w _ i
  all_goals simp only
  all_goals step*

@[step]
theorem x2apic_value_spec (a : Lapic) (r : regs.Reg) (now : timer.Time) :
    Lapic.x2apic_value a r now ⦃ _ => True ⦄ := by
  unfold Lapic.x2apic_value
  cases r <;> simp only <;> step*

/-- What the guest's write leaves in an LVT entry: masked, whatever it says, while the APIC is
disabled by software. -/
@[step]
theorem lvt_entry_spec (a : Lapic) (v w : U32) :
    Lapic.lvt_entry a v w ⦃ e => bit a.svr 8 = false → bit e 16 = true ⦄ := by
  have h := test_bit a.svr 256#u32 8 (by decide) (by decide)
  unfold Lapic.lvt_entry
  simp only [svr_enable_eq, lvt_masked_eq, lift, Aeneas.Std.bind_ok]
  split
  · rename_i hz
    simp only [spec_ok]
    intro _
    rw [bit_or, show bit 65536#u32 16 = true by decide, Bool.or_true]
  · rename_i hz
    simp only [spec_ok]
    intro h8
    rw [h8] at h
    exact absurd (by simpa using h) hz

/-- Every LVT entry is masked. -/
def Masked (a : Lapic) : Prop :=
  bit a.lvt.timer 16 = true ∧ bit a.lvt.thermal 16 = true ∧ bit a.lvt.performance 16 = true ∧
    bit a.lvt.lint0 16 = true ∧ bit a.lvt.lint1 16 = true ∧ bit a.lvt.error 16 = true

/-- Writing the spurious vector register never panics, and disabling the APIC masks every LVT
entry. -/
@[step]
theorem write_svr_spec (a : Lapic) (v : U32) :
    Lapic.write_svr a v ⦃ b => Adds a b ∧ (bit b.svr 8 = false → Masked b) ⦄ := by
  unfold Lapic.write_svr
  have h := test_bit (v &&& regs.SVR) 256#u32 8 (by decide) (by decide)
  have m : ∀ e : U32, bit (e ||| 65536#u32) 16 = true := by
    intro e; rw [bit_or, show bit 65536#u32 16 = true by decide, Bool.or_true]
  simp only [svr_enable_eq, lvt_masked_eq, lift, Aeneas.Std.bind_ok]
  split
  · simp only [spec_ok]
    exact ⟨.same rfl rfl rfl, fun _ => ⟨m _, m _, m _, m _, m _, m _⟩⟩
  · rename_i hz
    simp only [spec_ok]
    refine ⟨.same rfl rfl rfl, fun h8 => ?_⟩
    rw [h8] at h
    exact absurd (by simpa using h) hz

/-- `eoi` takes nothing back into service, leaves the requests, and never leaves LINT0 waiting for the
vector it ended. -/
theorem eoi_keeps (a : Lapic) : Lapic.eoi a ⦃ _ b => Keeps a b ⦄ := by
  refine spec_mono (eoi_spec a) ?_
  rintro ⟨r, b⟩ ⟨o, -, hb, h⟩
  cases o with
  | none => rw [show b = a from h.2]; exact .refl a
  | some v =>
    obtain ⟨⟨e, -, -, -, h1, h2⟩, h3⟩ := h
    have hi : b.irr = a.irr := by rw [hb]
    refine ⟨fun _ _ h => by rw [hi]; exact h, fun _ _ h => .inl (by rw [← hi]; exact h),
      fun i hi hs => ?_, fun hw w hl => ?_⟩
    · rw [h3 i hi] at hs
      simp only [Bool.and_eq_true] at hs
      exact hs.1
    · rw [h2] at hl
      cases he : e.lint0
      · simp only [he, Bool.false_eq_true, ite_false] at hl
        have hne : ¬ w.val = v.val := fun hc => by
          rw [UScalar.eq_of_val_eq hc] at hl
          rw [h1.mpr hl] at he; cases he
        rw [hi, h3 _ (u8_lt w)]
        simpa [hne] using hw w hl
      · simp [he] at hl

/-- LINT0's remote IRR stays as it is, or the effect says it is clear. -/
def Told (a : Lapic) (e : Effect) (b : Lapic) : Prop :=
  b.lint0_vector = a.lint0_vector ∨ ∃ x, e = .Eoi x ∧ x.lint0 = true ∧ b.lint0_vector = none

/-- A register write never panics, loses no request, and never clears LINT0's remote IRR without
telling the caller. -/
@[step]
theorem write_register_spec (a : Lapic) (r : regs.Reg) (v : U32) (now : timer.Time) :
    Lapic.write_register a r v now ⦃ e b => Keeps a b ∧ Told a e b ⦄ := by
  have adds : ∀ {e : Effect} {b : Lapic}, Adds a b → Keeps a b ∧ Told a e b := fun h => ⟨h.keeps, .inl h.lint0⟩
  unfold Lapic.write_register
  cases r <;> simp only
  case Eoi =>
    have h := spec_and (eoi_keeps a) (eoi_spec a)
    step with h as ⟨r, b, hb, o, ho, he, h⟩
    cases o with
    | none => obtain ⟨rfl, rfl⟩ := h; simp only [spec_ok]; exact ⟨hb, .inl rfl⟩
    | some w =>
      obtain ⟨⟨e, rfl, -, -, -, h2⟩, -⟩ := h
      simp only [spec_ok]
      refine ⟨hb, ?_⟩
      cases he : e.lint0
      · exact .inl (by rw [h2, he]; rfl)
      · exact .inr ⟨e, rfl, he, by rw [h2, he]; rfl⟩
  case Svr =>
    step as ⟨b, hb⟩
    exact adds hb
  case LvtTimer =>
    step as ⟨e⟩; step as ⟨m⟩; step as ⟨n⟩; step as ⟨t⟩; exact adds (.same rfl rfl rfl)
  case InitialCount => step as ⟨m⟩; step as ⟨t⟩; exact adds (.same rfl rfl rfl)
  case Divide => step as ⟨m⟩; step as ⟨t⟩; exact adds (.same rfl rfl rfl)
  case LvtThermal => step as ⟨e⟩; exact adds (.same rfl rfl rfl)
  case LvtPerformance => step as ⟨e⟩; exact adds (.same rfl rfl rfl)
  case LvtLint0 => step as ⟨e⟩; exact adds (.same rfl rfl rfl)
  case LvtLint1 => step as ⟨e⟩; exact adds (.same rfl rfl rfl)
  case LvtError => step as ⟨e⟩; exact adds (.same rfl rfl rfl)
  case Tpr => simp only [lift, Aeneas.Std.bind_ok, spec_ok]; exact adds (.same rfl rfl rfl)
  case Esr => simp only [spec_ok]; exact adds (.same rfl rfl rfl)
  all_goals simp only [spec_ok]; exact adds (.refl a)

/-- A write of the EOI register tells the caller exactly what `eoi` says. -/
theorem write_eoi (a : Lapic) (v : U32) (now : timer.Time) :
    Lapic.write_register a .Eoi v now ⦃ e _ => ∀ o, Highest a.isr o → match o with
      | none => e = .None
      | some v => ∃ x, e = .Eoi x ∧ x.vector = v ∧ x.broadcast = (has a.tmr v.val && !suppresses a) ∧
          (x.lint0 = true ↔ a.lint0_vector = some v) ⦄ := by
  unfold Lapic.write_register
  dsimp only
  step with (eoi_spec a) as ⟨r, b, o, ho, _, h⟩
  cases o with
  | none =>
    obtain ⟨rfl, -⟩ := h
    simp only [spec_ok]
    intro o' ho'
    rw [← highest_unique ho ho']
  | some w =>
    obtain ⟨⟨x, rfl, h1, h2, h3, -⟩, -⟩ := h
    simp only [spec_ok]
    intro o' ho'
    rw [← highest_unique ho ho']
    exact ⟨x, rfl, h1, h2, h3⟩

/-- What the guest reads of LINT0's entry has the remote IRR, bit 14, set while it waits for an EOI. -/
theorem lint0_reads_remote_irr (a : Lapic) (now : timer.Time) :
    Lapic.register_value a .LvtLint0 now ⦃ r => a.lint0_vector ≠ none → bit r 14 = true ⦄ := by
  unfold Lapic.register_value
  exact lint0_value_spec a

@[step]
theorem send_spec (a : Lapic) (i : U64) (x : Bool) : Lapic.send a i x ⦃ _ b => Adds a b ⦄ := by
  unfold Lapic.send
  simp only [esr_send_eq, Aeneas.Std.bind_ok]
  step as ⟨c⟩
  cases c <;> simp only
  case IllegalVector =>
    step as ⟨b, hb⟩
    exact ⟨hb.irr, hb.new, hb.isr, hb.lint0⟩
  all_goals simp only [spec_ok]; exact .same rfl rfl rfl

/-- A read of the xAPIC page never panics, for any offset. -/
@[step]
theorem mmio_read_spec (a : Lapic) (o : U16) (now : timer.Time) :
    Lapic.mmio_read a o now ⦃ _ b => Adds a b ⦄ := by
  unfold Lapic.mmio_read
  simp only [access_eq, esr_register_eq, Aeneas.Std.bind_ok]
  refine spec_bind (Pₘ := fun _ => True) (by cases accessOf a <;> simp) fun b _ => ?_
  cases b <;> simp only [Bool.false_eq_true, ite_true, ite_false]
  · simp only [spec_ok]; exact .refl a
  step as ⟨b, hb⟩
  step as ⟨i⟩
  split
  · simp only [spec_ok]; exact hb
  split
  · simp only [spec_ok]; exact hb
  step as ⟨i1⟩
  step as ⟨i2⟩
  step as ⟨r⟩
  have e : ∀ r, (do
      let i3 ← Lapic.register_value b r now
      ok (i3, b)) ⦃ _ c => Adds a c ⦄ := by
    intro r; step as ⟨v⟩; exact hb
  have g : (do
      let self2 ← Lapic.log_error b 128#u32
      ok (0#u32, self2)) ⦃ _ c => Adds a c ⦄ := by
    step as ⟨c, hc⟩; exact hb.trans hc
  cases r <;> simp only
  case Id => step as ⟨x⟩; step as ⟨y⟩; exact hb
  case Icr => step as ⟨x⟩; step as ⟨y⟩; exact hb
  case IcrHigh => step as ⟨x⟩; step as ⟨y⟩; exact hb
  case SelfIpi => exact g
  case Reserved => exact g
  all_goals exact e _

/-- A write to the xAPIC page never panics, for any offset and value: it loses no request, makes none
below vector 16, puts nothing into service, and never clears LINT0's remote IRR without telling the
caller. -/
@[step]
theorem mmio_write_spec (a : Lapic) (o : U16) (v : U32) (now : timer.Time) :
    Lapic.mmio_write a o v now ⦃ e b => Keeps a b ∧ Told a e b ⦄ := by
  have adds : ∀ {e : Effect} {b : Lapic}, Adds a b → Keeps a b ∧ Told a e b := fun h => ⟨h.keeps, .inl h.lint0⟩
  unfold Lapic.mmio_write
  simp only [access_eq, esr_register_eq, Aeneas.Std.bind_ok]
  refine spec_bind (Pₘ := fun _ => True) (by cases accessOf a <;> simp) fun b _ => ?_
  cases b <;> simp only [Bool.false_eq_true, ite_true, ite_false]
  · simp only [spec_ok]; exact adds (.refl a)
  step as ⟨b, hb⟩
  step as ⟨i⟩
  split
  · simp only [spec_ok]; exact adds hb
  split
  · simp only [spec_ok]; exact adds hb
  step as ⟨i1⟩
  step as ⟨i2⟩
  step as ⟨r⟩
  have e : ∀ r, Lapic.write_register b r v now ⦃ e c => Keeps a c ∧ Told a e c ⦄ := by
    intro r
    refine spec_mono (write_register_spec b r v now) ?_
    rintro ⟨e, c⟩ ⟨hc, ht⟩
    exact ⟨hb.keeps.trans hc, by unfold Told; rw [← hb.lint0]; exact ht⟩
  have g : (do
      let self2 ← Lapic.log_error b 128#u32
      ok (Effect.None, self2)) ⦃ e c => Keeps a c ∧ Told a e c ⦄ := by
    step as ⟨c, hc⟩; exact adds (hb.trans hc)
  cases r <;> simp only
  case Ldr => simp only [lift, Aeneas.Std.bind_ok, spec_ok]; exact adds ⟨hb.irr, hb.new, hb.isr, hb.lint0⟩
  case Dfr => simp only [lift, Aeneas.Std.bind_ok, spec_ok]; exact adds ⟨hb.irr, hb.new, hb.isr, hb.lint0⟩
  case Icr =>
    simp only [lift, Aeneas.Std.bind_ok]
    refine spec_mono (send_spec _ _ _) ?_
    rintro ⟨_, c⟩ hc; exact adds (hb.trans hc)
  case IcrHigh =>
    simp only [lift, Aeneas.Std.bind_ok]
    step as ⟨x⟩
    exact adds ⟨hb.irr, hb.new, hb.isr, hb.lint0⟩
  case SelfIpi => exact g
  case Reserved => exact g
  all_goals exact e _

@[step]
theorem x2apic_register_spec (a : Lapic) (m : U32) :
    Lapic.x2apic_register a m ⦃ r => r ≠ none → on a = true ∧ x2 a = true ∧ 2048 ≤ m.val ∧ m.val ≤ 2303 ⦄ := by
  unfold Lapic.x2apic_register
  simp only [access_eq, Aeneas.Std.bind_ok]
  cases ho : on a <;> cases hx : x2 a <;>
    simp only [accessOf, ho, hx, Bool.false_eq_true, ite_true, ite_false, Aeneas.Std.bind_ok, spec_ok]
  all_goals simp
  split
  · split
    · step as ⟨i⟩
      step as ⟨j⟩
      step as ⟨r⟩
      scalar_tac
    · simp
  · simp

@[step]
theorem x2apic_readable_spec (r : regs.Reg) : regs.x2apic_readable r ⦃ _ => True ⦄ := by
  unfold regs.x2apic_readable
  cases r <;> simp

/-- `RDMSR` never panics, for any MSR, and faults outside x2APIC mode and its 256 MSRs, changing
nothing. -/
@[step]
theorem msr_read_spec (a : Lapic) (m : U32) (now : timer.Time) :
    Lapic.msr_read a m now ⦃ r b => Adds a b ∧
      (on a = false ∨ x2 a = false ∨ m.val < 2048 ∨ 2303 < m.val → r = .Err () ∧ b = a) ⦄ := by
  unfold Lapic.msr_read
  step as ⟨o, ho⟩
  cases o with
  | none => simp only [spec_ok]; exact ⟨.refl a, fun _ => ⟨rfl, rfl⟩⟩
  | some r =>
    obtain ⟨h1, h2, h3, h4⟩ := ho (by simp)
    have no : ¬ (on a = false ∨ x2 a = false ∨ m.val < 2048 ∨ 2303 < m.val) := by
      simp [h1, h2]; omega
    simp only
    step as ⟨b⟩
    split
    · step as ⟨c, hc⟩
      step as ⟨v⟩
      exact ⟨hc, fun h => absurd h no⟩
    · simp only [spec_ok]; exact ⟨.refl a, fun h => absurd h no⟩

@[step]
theorem x2apic_accepts_spec (r : regs.Reg) (v : U64) : regs.x2apic_accepts r v ⦃ _ => True ⦄ := by
  have h : regs.x2apic_writable r ⦃ _ => True ⦄ := by
    unfold regs.x2apic_writable
    simp only [delivery_status_eq, remote_irr_eq, lift, Aeneas.Std.bind_ok]
    cases r <;> simp
  unfold regs.x2apic_accepts
  refine spec_bind h fun o _ => ?_
  cases o <;> simp [lift]

/-- `WRMSR` never panics, for any MSR and value; it faults outside x2APIC mode and its 256 MSRs,
changing nothing, and otherwise does what a write to the page does, telling of LINT0's remote IRR as
it does. -/
@[step]
theorem msr_write_spec (a : Lapic) (m : U32) (v : U64) (now : timer.Time) :
    Lapic.msr_write a m v now ⦃ r b => Keeps a b ∧ (∀ e, r = .Ok e → Told a e b) ∧
      (on a = false ∨ x2 a = false ∨ m.val < 2048 ∨ 2303 < m.val → r = .Err () ∧ b = a) ⦄ := by
  unfold Lapic.msr_write
  step as ⟨o, ho⟩
  cases o with
  | none => simp only [spec_ok]; exact ⟨Keeps.refl a, fun _ _ => .inl rfl, fun _ => ⟨rfl, rfl⟩⟩
  | some r =>
    obtain ⟨h1, h2, h3, h4⟩ := ho (by simp)
    have no : ¬ (on a = false ∨ x2 a = false ∨ m.val < 2048 ∨ 2303 < m.val) := by
      simp [h1, h2]; omega
    simp only
    step as ⟨b⟩
    split
    · step as ⟨c, hc⟩
      have e : ∀ r, (do
          let i ← lift (v &&& 4294967295#u64)
          let i1 ← lift (UScalar.cast .U32 i)
          let (e, self2) ← Lapic.write_register c r i1 now
          ok (core.result.Result.Ok e, self2)) ⦃ (r : core.result.Result Effect Fault) b => Keeps a b ∧ (∀ e, r = .Ok e → Told a e b) ∧
            (on a = false ∨ x2 a = false ∨ m.val < 2048 ∨ 2303 < m.val → r = .Err () ∧ b = a) ⦄ := by
        intro r
        simp only [lift, Aeneas.Std.bind_ok]
        step as ⟨x, d, hd, ht⟩
        refine ⟨hc.keeps.trans hd, fun e he => ?_, fun h => absurd h no⟩
        cases he
        unfold Told; rw [← hc.lint0]; exact ht
      cases r <;> simp only
      case Icr =>
        step as ⟨x, d, hd⟩
        exact ⟨(hc.trans hd).keeps, fun _ _ => .inl (hc.trans hd).lint0, fun h => absurd h no⟩
      case SelfIpi =>
        simp only [esr_send_eq, lift, Aeneas.Std.bind_ok]
        split
        · step as ⟨d, hd⟩
          exact ⟨(hc.trans hd).keeps, fun _ _ => .inl (hc.trans hd).lint0, fun h => absurd h no⟩
        · step as ⟨d, hd⟩
          exact ⟨(hc.trans hd).keeps, fun _ _ => .inl (hc.trans hd).lint0, fun h => absurd h no⟩
      all_goals exact e _
    · simp only [spec_ok]; exact ⟨Keeps.refl a, fun _ _ => .inl rfl, fun h => absurd h no⟩

/-! ## Reset, `IA32_APIC_BASE` and CR8 -/

/-- An APIC after power-up: nothing requested or in service, LINT0 waiting for nothing, every LVT entry
masked, disabled by software. -/
def Fresh (a : Lapic) : Prop :=
  (∀ i < 256, has a.irr i = false ∧ has a.isr i = false) ∧ a.lint0_vector = none ∧ Masked a ∧
    enabled a = false

@[step]
theorem new_spec (i : U32) (b : Bool) : Lapic.new i b ⦃ a => a.id = i ∧ Fresh a ∧ bit a.svr 8 = false ⦄ := by
  have z : ∀ i < 256, has (Array.repeat 8#usize 0#u32) i = false := by
    intro i hi
    have h : ∀ k < 8, (Array.repeat 8#usize 0#u32).val[k]! = 0#u32 := by decide
    rw [has, h _ (by omega)]
    exact (zero_iff 0#u32).mp rfl _ (Nat.mod_lt _ (by decide))
  have m : bit 65536#u32 16 = true := by decide
  have s : bit 255#u32 8 = false := by decide
  unfold Lapic.new
  simp only [base_enable_eq, base_bsp_eq, lvt_masked_eq, timer.Timer.reset, lift, Aeneas.Std.bind_ok]
  cases b <;> simp only [Bool.false_eq_true, ite_true, ite_false, Aeneas.Std.bind_ok, spec_ok] <;>
    exact ⟨trivial, ⟨fun i hi => ⟨z i hi, z i hi⟩, rfl, ⟨m, m, m, m, m, m⟩, by simp [enabled, s]⟩, s⟩

/-- `init` never panics: as after power-up, but for the ID and `IA32_APIC_BASE`. -/
@[step]
theorem init_spec (a : Lapic) :
    Lapic.init a ⦃ b => b.id = a.id ∧ b.base = a.base ∧ Fresh b ⦄ := by
  unfold Lapic.init
  step as ⟨b, h1, h2, h3⟩
  exact ⟨h1, h2.1, h2.2.1, h2.2.2.1, by simp [enabled, h3]⟩

/-- `set_base` never panics, for any value and address width. A write that faults changes nothing;
turning the APIC off resets it, and any other keeps every request and what is in service. -/
@[step]
theorem set_base_spec (a : Lapic) (v : U64) (p : U8) :
    Lapic.set_base a v p ⦃ r b => (r = .Err () → b = a) ∧ (r = .Ok () → b.base = v) ∧
      (Fresh b ∨ (b.irr = a.irr ∧ b.isr = a.isr ∧ b.lint0_vector = a.lint0_vector)) ⦄ := by
  have hv : is_valid_base v p ⦃ _ => True ⦄ := by
    unfold is_valid_base
    simp only [base_enable_eq, base_x2apic_eq, lift, Aeneas.Std.bind_ok]
    step*
  have reset : (do
      let self1 ← Lapic.new a.id false
      ok (core.result.Result.Ok (), { self1 with base := v })) ⦃ (r : core.result.Result Unit Fault) b =>
        (r = .Err () → b = a) ∧ (r = .Ok () → b.base = v) ∧ (Fresh b ∨ (b.irr = a.irr ∧ b.isr = a.isr ∧ b.lint0_vector = a.lint0_vector)) ⦄ := by
    step as ⟨b, h1, h2, h3⟩
    exact ⟨by simp, by simp, .inl ⟨h2.1, h2.2.1, h2.2.2.1, by simp [enabled, h3]⟩⟩
  unfold Lapic.set_base
  refine spec_bind hv fun b _ => ?_
  cases b <;> simp only [Bool.false_eq_true, ite_true, ite_false]
  · simp
  simp only [access_eq, Aeneas.Std.bind_ok]
  step as ⟨n⟩
  cases accessOf a <;> cases n <;> simp only
  case Disabled.Disabled => exact reset
  case XApic.Disabled => exact reset
  case X2Apic.Disabled => exact reset
  all_goals simp [lift]

/-- No register write, interrupt, tick, acknowledgement or EOI ever leaves a vector below 16 requested
or in service. Every other function's theorem gives `Keeps`, whose `legal` says this. -/
theorem acknowledge_legal (a : Lapic) (h : Legal a) : Lapic.acknowledge a ⦃ _ b => Legal b ⦄ := by
  refine spec_mono (acknowledge_spec a) ?_
  rintro ⟨r, b⟩ ⟨hr, hb⟩
  cases r with
  | none => rw [show b = a from hb]; exact h
  | some v =>
    obtain ⟨-, h1, h2⟩ := hb
    obtain ⟨-, hv, -⟩ := (hr v).mp rfl
    intro i hi
    have hne : ¬ i = v.val := fun he => by
      have := hv.1; rw [← he, (h i hi).1] at this; cases this
    simp [h1 i (by omega), h2 i (by omega), h i hi, hne]

/-- Taking an interrupt never leaves LINT0 waiting for an EOI that won't come: its vector goes from
requested to in service. Every other function's theorem gives `Keeps` or `Adds`, or a fresh APIC. -/
theorem acknowledge_waiting (a : Lapic) (h : Waiting a) : Lapic.acknowledge a ⦃ _ b => Waiting b ⦄ := by
  refine spec_mono (acknowledge_spec a) ?_
  rintro ⟨r, b⟩ ⟨-, hb⟩
  cases r with
  | none => rw [show b = a from hb]; exact h
  | some v =>
    obtain ⟨h0, h1, h2⟩ := hb
    intro w hw
    rw [show b.lint0_vector = a.lint0_vector by rw [h0]] at hw
    rw [h1 _ (u8_lt w), h2 _ (u8_lt w)]
    by_cases he : w.val = v.val
    · simp [he]
    · simpa [he] using h w hw

@[step]
theorem set_cr8_spec (a : Lapic) (v : U8) :
    Lapic.set_cr8 a v ⦃ b => Adds a b ∧ b.tpr.val = 16 * (v.val % 16) ⦄ := by
  unfold Lapic.set_cr8
  step as ⟨i, hi⟩
  step as ⟨j, hj⟩
  exact ⟨.same rfl rfl rfl, by omega⟩

@[step]
theorem cr8_spec (a : Lapic) : Lapic.cr8 a ⦃ r => r.val = a.tpr.val / 16 ⦄ := by
  unfold Lapic.cr8
  step as ⟨r, hr⟩
  exact hr

/-- `cr8` reads back what `set_cr8` wrote. -/
theorem cr8_round_trip (a : Lapic) (v : U8) (hv : v.val < 16) :
    Lapic.set_cr8 a v ⦃ b => Lapic.cr8 b ⦃ r => r = v ⦄ ⦄ := by
  refine spec_mono (set_cr8_spec a v) ?_
  rintro b ⟨-, hb⟩
  step as ⟨r, hr⟩
  apply UScalar.eq_of_val_eq
  omega

@[step]
theorem spurious_vector_spec (a : Lapic) :
    Lapic.spurious_vector a ⦃ v => v.val = a.svr.val % 256 ⦄ := by
  unfold Lapic.spurious_vector
  simp only [lift, Aeneas.Std.bind_ok, spec_ok]
  have : (a.svr &&& 255#u32).val = a.svr.val % 256 := by
    rw [UScalar.val_and]; exact Nat.and_two_pow_sub_one_eq_mod a.svr.val 8
  rw [UScalar.cast_val_eq, this]
  simp

end simee.lapic
