/-
Proofs about `crates/emu-a64walk`, a software AArch64 CPU's EL1&0 stage 1 walk and TLB invalidation
(docs/verification.md). `Simee/A64walk/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale.

The guest writes the tables and the registers, so no theorem assumes anything of them. A theorem of
the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows and ends, and `P` holds of what it
returns. "D8" is the Arm Architecture Reference Manual's chapter on the translation system.

Not proved: that the page or fault `walk` answers is the one the tables state.
-/
import Aeneas
import Simee.A64walk.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.a64walk

/-! ## Bits -/

/-- Bit `i` of a descriptor or an address. -/
def bit (e : U64) (i : Nat) : Bool := e.bv.getLsbD i
theorem run_ok {α : Type} {x : Result α} {P : α → Prop} (h : x ⦃ P ⦄) : ∃ y, x = ok y ∧ P y := by
  cases x with
  | ret r => exact ⟨r, rfl, by simpa using h⟩
  | vis i k => simp at h
  | div => simp at h

@[simp] theorem VALID_eq : VALID = ok 1#u64 := by unfold VALID; rfl
@[simp] theorem TABLE_OR_PAGE_eq : TABLE_OR_PAGE = ok 2#u64 := by unfold TABLE_OR_PAGE; rfl
@[simp] theorem AP_EL0_eq : AP_EL0 = ok 64#u64 := by unfold AP_EL0; rfl
@[simp] theorem AP_READ_ONLY_eq : AP_READ_ONLY = ok 128#u64 := by unfold AP_READ_ONLY; rfl
@[simp] theorem AF_eq : AF = ok 1024#u64 := by unfold AF; rfl
@[simp] theorem NOT_GLOBAL_eq : NOT_GLOBAL = ok 2048#u64 := by unfold NOT_GLOBAL; rfl
@[simp] theorem PXN_eq : PXN = ok 9007199254740992#u64 := by unfold PXN; rfl
@[simp] theorem UXN_eq : UXN = ok 18014398509481984#u64 := by unfold UXN; rfl
@[simp] theorem PXN_TABLE_eq : PXN_TABLE = ok 576460752303423488#u64 := by unfold PXN_TABLE; rfl
@[simp] theorem UXN_TABLE_eq : UXN_TABLE = ok 1152921504606846976#u64 := by unfold UXN_TABLE; rfl
@[simp] theorem AP_TABLE_NO_EL0_eq : AP_TABLE_NO_EL0 = ok 2305843009213693952#u64 := by unfold AP_TABLE_NO_EL0; rfl
@[simp] theorem AP_TABLE_READ_ONLY_eq : AP_TABLE_READ_ONLY = ok 4611686018427387904#u64 := by unfold AP_TABLE_READ_ONLY; rfl
@[simp] theorem TCR_EPD0_eq : TCR_EPD0 = ok 128#u64 := by unfold TCR_EPD0; rfl
@[simp] theorem TCR_A1_eq : TCR_A1 = ok 4194304#u64 := by unfold TCR_A1; rfl
@[simp] theorem TCR_EPD1_eq : TCR_EPD1 = ok 8388608#u64 := by unfold TCR_EPD1; rfl
@[simp] theorem TCR_AS_eq : TCR_AS = ok 68719476736#u64 := by unfold TCR_AS; rfl
@[simp] theorem TCR_E0PD0_eq : TCR_E0PD0 = ok 36028797018963968#u64 := by unfold TCR_E0PD0; rfl
@[simp] theorem TCR_E0PD1_eq : TCR_E0PD1 = ok 72057594037927936#u64 := by unfold TCR_E0PD1; rfl
@[simp] theorem TCR_TBI0_eq : TCR_TBI0 = ok 137438953472#u64 := by unfold TCR_TBI0; rfl
@[simp] theorem TCR_TBI1_eq : TCR_TBI1 = ok 274877906944#u64 := by unfold TCR_TBI1; rfl
@[simp] theorem SCTLR_WXN_eq : SCTLR_WXN = ok 524288#u64 := by unfold SCTLR_WXN; rfl

theorem bit_val (e : U64) (i : Nat) : bit e i = e.val.testBit i := rfl

theorem bit_ge (e : U64) (i : Nat) (h : 64 ≤ i) : bit e i = false :=
  BitVec.getLsbD_of_ge _ _ h

theorem bit_or (a b : U64) (i : Nat) : bit (a ||| b) i = (bit a i || bit b i) := by simp [bit]
theorem bit_and (a b : U64) (i : Nat) : bit (a &&& b) i = (bit a i && bit b i) := by simp [bit]
theorem bit_xor (a b : U64) (i : Nat) : bit (a ^^^ b) i = (bit a i ^^ bit b i) := by simp [bit]
theorem bit_not (a : U64) (i : Nat) (h : i < 64) : bit (~~~a) i = !bit a i := by simp [bit, h]

theorem bit_ext (a b : U64) (h : ∀ i < 64, bit a i = bit b i) : a = b := by
  apply UScalar.eq_of_val_eq
  apply Nat.eq_of_testBit_eq
  intro i
  by_cases hi : i < 64
  · exact h i hi
  · rw [← bit_val, ← bit_val, bit_ge a i (by omega), bit_ge b i (by omega)]

/-- A mask test, bit by bit. -/
theorem and_zero (e m : U64) :
    (e &&& m) = 0#u64 ↔ ∀ i < 64, bit m i = true → bit e i = false := by
  have z : ∀ i, bit 0#u64 i = false := fun i => by simp [bit]
  constructor
  · intro h i _ hm
    have h1 : bit (e &&& m) i = bit 0#u64 i := by rw [h]
    simpa [bit_and, hm, z] using h1
  · intro h
    apply bit_ext
    intro i hi
    rw [bit_and, z]
    cases hm : bit m i
    · simp
    · simp [h i hi hm]

theorem test_eq (e m : U64) (n : Nat) (hn : n < 64) (hm : ∀ i < 64, bit m i = decide (i = n)) :
    (e &&& m) = 0#u64 ↔ bit e n = false := by
  rw [and_zero]
  constructor
  · intro h; exact h n hn (by simp [hm n hn])
  · intro h i hi hb; rw [hm i hi] at hb; simp at hb; rw [hb]; exact h

theorem test_ne (e m : U64) (n : Nat) (hn : n < 64) (hm : ∀ i < 64, bit m i = decide (i = n)) :
    ((e &&& m) != 0#u64) = bit e n := by
  have h := test_eq e m n hn hm
  cases hb : bit e n
  · simp [h.mpr hb]
  · have : ¬ (e &&& m) = 0#u64 := fun h0 => by rw [h.mp h0] at hb; cases hb
    simp [this]

theorem run_div (x n k i : Nat) :
    (x % 2 ^ n / 2 ^ k * 2 ^ k).testBit i = (decide (k ≤ i) && decide (i < n) && x.testBit i) := by
  rw [Nat.testBit_mul_two_pow, Nat.testBit_div_two_pow, Nat.testBit_mod_two_pow]
  by_cases h : k ≤ i
  · simp [h, Nat.sub_add_cancel h]
  · simp [h]

theorem address_val : ADDRESS.val = 2 ^ 48 - 1 := by unfold ADDRESS; rfl

/-- A table is aligned to `2 ^ k` bytes. -/
theorem and_high (e m : U64) (k : Nat) (hm : ∀ i < 64, bit m i = decide (i < k)) :
    (e &&& ADDRESS &&& ~~~m).val % 2 ^ k = 0 := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [Nat.testBit_mod_two_pow, Nat.zero_testBit]
  by_cases h : i < k
  · by_cases h64 : i < 64
    · rw [← bit_val, bit_and, bit_not _ _ h64, hm i h64]
      simp [h]
    · rw [← bit_val, bit_ge _ i (by omega)]; simp
  · simp [h]

/-- A TTBR's or a descriptor's address: bits 47:`k`. -/
theorem aligned_val (e m : U64) (k : Nat) (hm : ∀ i < 64, bit m i = decide (i < k)) :
    (e &&& ADDRESS &&& ~~~m).val = e.val % 2 ^ 48 / 2 ^ k * 2 ^ k := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [run_div, ← bit_val, ← bit_val, bit_and, bit_and]
  by_cases h64 : i < 64
  · have ab : bit ADDRESS i = decide (i < 48) := by
      rw [bit_val, address_val, Nat.testBit_two_pow_sub_one]
    rw [ab, bit_not _ _ h64, hm i h64]
    by_cases h1 : i < k
    · have : ¬ k ≤ i := by omega
      simp [h1, this]
    · have : k ≤ i := by omega
      by_cases h2 : i < 48 <;> simp [h1, h2, this]
  · simp [bit_ge e i (by omega)]

/-! ## Sizes -/

/-- D8.2: the granule's page offset width. -/
def pageBits : Granule → Nat
  | .Small => 12
  | .Medium => 14

/-- D8.2: the lowest address bit that indexes a level's table: each level takes three bits fewer than
the granule's width. -/
def levelBits (g : Granule) (level : Nat) : Nat := pageBits g + (pageBits g - 3) * (3 - level)

theorem pageBits_bounds (g : Granule) : 12 ≤ pageBits g ∧ pageBits g ≤ 14 := by cases g <;> decide

theorem levelBits_bounds (g : Granule) (l : Nat) : 12 ≤ levelBits g l ∧ levelBits g l ≤ 47 := by
  have h : 3 - l = 0 ∨ 3 - l = 1 ∨ 3 - l = 2 ∨ 3 - l = 3 := by omega
  unfold levelBits
  rcases h with h | h | h | h <;> rw [h] <;> cases g <;> decide

theorem granule_shift_eq (g : Granule) : ∃ r, granule_shift g = ok r ∧ r.val = pageBits g := by
  cases g <;> exact ⟨_, rfl, rfl⟩

/-- `level_shift` never panics, for any level. -/
theorem level_shift_eq (g : Granule) (l : U8) :
    ∃ r, level_shift g l = ok r ∧ r.val = levelBits g l.val := by
  obtain ⟨page, hp, pv⟩ := granule_shift_eq g
  have pb := pageBits_bounds g
  obtain ⟨stride, hs, sv, -⟩ := run_ok (U32.sub_spec (x := page) (y := 3#u32) (by scalar_tac))
  have sv' : stride.val = pageBits g - 3 := by
    have : (3#u32).val = 3 := rfl
    omega
  -- The last two steps, for each number of levels above.
  have done : ∀ above : U32, above.val = 3 - l.val →
      ∃ r, (do
        let i ← stride * above
        page + i) = ok r ∧ r.val = levelBits g l.val := by
    intro above ha
    have hm : stride.val * above.val ≤ 33 := by
      have : stride.val ≤ 11 := by omega
      have : above.val ≤ 3 := by omega
      exact Nat.mul_le_mul ‹stride.val ≤ 11› ‹above.val ≤ 3›
    obtain ⟨i, hi, iv⟩ := run_ok (U32.mul_spec (x := stride) (y := above) (by scalar_tac))
    have iv' : i.val = stride.val * above.val := by simpa using iv
    obtain ⟨r, hr, rv⟩ := run_ok (U32.add_spec (x := page) (y := i) (by scalar_tac))
    have rv' : r.val = page.val + i.val := by simpa using rv
    refine ⟨r, by simp only [hi, Aeneas.Std.bind_ok, hr], ?_⟩
    unfold levelBits
    rw [rv', iv', sv', pv, ha]
  have h0 : (l = 0#u8) ↔ l.val = 0 := by constructor <;> intro h <;> scalar_tac
  have h1 : (l = 1#u8) ↔ l.val = 1 := by constructor <;> intro h <;> scalar_tac
  have h2 : (l = 2#u8) ↔ l.val = 2 := by constructor <;> intro h <;> scalar_tac
  unfold level_shift
  simp only [hp, hs, h0, h1, h2, Aeneas.Std.bind_ok]
  have four : l.val = 0 ∨ l.val = 1 ∨ l.val = 2 ∨ 3 ≤ l.val := by omega
  rcases four with h | h | h | h
  · have e : (3#u32).val = 3 - l.val := by rw [h]; rfl
    simpa [h] using done 3#u32 e
  · have e : (2#u32).val = 3 - l.val := by rw [h]; rfl
    simpa [h] using done 2#u32 e
  · have e : (1#u32).val = 3 - l.val := by rw [h]; rfl
    simpa [h] using done 1#u32 e
  · have a : ¬ l.val = 0 := by omega
    have b : ¬ l.val = 1 := by omega
    have c : ¬ l.val = 2 := by omega
    have e : (0#u32).val = 3 - l.val := by
      have : (0#u32).val = 0 := rfl
      omega
    simpa [a, b, c] using done 0#u32 e

/-- `offset_mask` never panics, for any shift: the bits below it. -/
theorem offset_mask_spec (s : U32) :
    ∃ r, offset_mask s = ok r ∧ (∀ i < 64, bit r i = decide (i < s.val)) := by
  unfold offset_mask
  by_cases h : s ≥ 64#u32
  · refine ⟨core.num.U64.MAX, by simp [h], fun i hi => ?_⟩
    have : i < s.val := by scalar_tac
    have m : core.num.U64.MAX.val = 2 ^ 64 - 1 := by
      simp [core.num.U64.MAX, U64.max, U64.numBits]
      try rfl
    rw [bit_val, m, Nat.testBit_two_pow_sub_one]
    simp [hi, this]
  · have hs : s.val < 64 := by scalar_tac
    obtain ⟨r, hr, hv⟩ : ∃ r : U64, (1#u64 <<< s : Result U64) = ok r ∧ r.val = 2 ^ s.val := by
      obtain ⟨r, h1, h2, -⟩ := run_ok (U64.ShiftLeft_spec 1#u64 s (by scalar_tac))
      refine ⟨r, h1, ?_⟩
      rw [h2]
      have : 2 ^ s.val < 2 ^ 64 := Nat.pow_lt_pow_right (by decide) hs
      simp [Nat.shiftLeft_eq, U64.size, U64.numBits]
      omega
    obtain ⟨q, hq, hw⟩ : ∃ q : U64, (r - 1#u64 : Result U64) = ok q ∧ q.val = 2 ^ s.val - 1 := by
      have : 0 < 2 ^ s.val := Nat.two_pow_pos _
      obtain ⟨q, h1, h2, -⟩ := run_ok (U64.sub_spec (x := r) (y := 1#u64) (by scalar_tac))
      exact ⟨q, h1, by simp at h2; omega⟩
    refine ⟨q, by simp [h, hr, hq], fun i _ => ?_⟩
    rw [bit_val, hw, Nat.testBit_two_pow_sub_one]

theorem mask_val (r : U64) (k : Nat) (hk : k ≤ 64) (h : ∀ i < 64, bit r i = decide (i < k)) :
    r.val = 2 ^ k - 1 := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [← bit_val, Nat.testBit_two_pow_sub_one]
  by_cases hi : i < 64
  · exact h i hi
  · rw [bit_ge r i (by omega)]; simp; omega

/-- `address_beyond` never panics. -/
theorem address_beyond_ok (n : U8) : ∃ r, address_beyond n = ok r := by
  unfold address_beyond
  split
  · exact ⟨_, rfl⟩
  · obtain ⟨m, hm, -⟩ := offset_mask_spec (UScalar.cast .U32 n)
    exact ⟨ADDRESS &&& ~~~m, by simp [lift, hm]⟩

/-! ## Registers -/

theorem bind_total {α β : Type} {x : Result α} {f : α → Result β} (hx : ∃ a, x = ok a)
    (hf : ∀ a, ∃ b, f a = ok b) : ∃ b, (do let a ← x; f a) = ok b := by
  obtain ⟨a, rfl⟩ := hx
  simpa using hf a

theorem shr_spec (va : U64) (k : I32) (n : Nat) (hk : k.val = n) (hn : n < 64) :
    ∃ r, va >>> k = ok r ∧ r.val = va.val / 2 ^ n := by
  obtain ⟨r, h1, h2, -⟩ := run_ok (U64.ShiftRight_IScalar_spec va k (by scalar_tac) (by scalar_tac))
  refine ⟨r, h1, ?_⟩
  have : IScalar.toNat k = n := by simp only [IScalar.toNat]; omega
  rw [h2, Nat.shiftRight_eq_div_pow, this]

/-- `region_size` never panics and is 16 to 39, whatever the field. -/
theorem region_size_spec (f : U64) : ∃ r, region_size f = ok r ∧ 16 ≤ r.val ∧ r.val ≤ 39 := by
  unfold region_size
  simp only [lift, Aeneas.Std.bind_ok]
  generalize (UScalar.cast .U8 (f &&& 63#u64)) = s
  by_cases h1 : s < 16#u8
  · exact ⟨16#u8, by simp [h1], by decide, by decide⟩
  by_cases h2 : s > 39#u8
  · exact ⟨39#u8, by simp [h1, h2], by decide, by decide⟩
  exact ⟨s, by simp [h1, h2], by scalar_tac, by scalar_tac⟩

theorem output_size_ok (f : U64) : ∃ r, output_size f = ok r := by
  unfold output_size
  simp only [lift, Aeneas.Std.bind_ok]
  repeat' split
  all_goals exact ⟨_, rfl⟩

theorem asid_of_ok (r : U64) (s : Bool) : ∃ a, asid_of r s = ok a := by
  obtain ⟨x, hx, -⟩ := shr_spec r 48#i32 48 rfl (by decide)
  unfold asid_of
  simp only [hx, lift, Aeneas.Std.bind_ok]
  cases s <;> exact ⟨_, rfl⟩

/-- `Translation::new` never panics, whatever the registers hold. -/
theorem new_ok (pa : U8) (tcr t0 t1 sctlr : U64) (pan : Bool) :
    ∃ t, Translation.new pa tcr t0 t1 sctlr pan = ok t := by
  obtain ⟨a, ha, -⟩ := shr_spec tcr 14#i32 14 rfl (by decide)
  obtain ⟨b, hb, -⟩ := shr_spec tcr 30#i32 30 rfl (by decide)
  obtain ⟨c, hc, -⟩ := shr_spec tcr 32#i32 32 rfl (by decide)
  obtain ⟨d, hd, -⟩ := shr_spec tcr 16#i32 16 rfl (by decide)
  obtain ⟨ips, hips⟩ := output_size_ok c
  obtain ⟨r0, h0, -⟩ := region_size_spec tcr
  obtain ⟨r1, h1, -⟩ := region_size_spec d
  unfold Translation.new
  simp only [ha, hb, hc, hd, hips, h0, h1, TCR_A1_eq, TCR_EPD0_eq, TCR_TBI0_eq, TCR_EPD1_eq,
    TCR_TBI1_eq, TCR_E0PD0_eq, TCR_E0PD1_eq, SCTLR_WXN_eq, TCR_AS_eq, lift, Aeneas.Std.bind_ok]
  repeat' refine bind_total ?_ (fun _ => ?_)
  all_goals first
    | exact ⟨_, rfl⟩
    | exact asid_of_ok _ _
    | (split <;> exact ⟨_, rfl⟩)

/-- `FEAT_E0PD`: the lower half's `unprivileged_faults` is TCR_EL1 bit 55 (E0PD0) and the upper
half's is bit 56 (E0PD1), and no other bit of TCR_EL1 sets either. -/
theorem new_e0pd (pa : U8) (tcr t0 t1 sctlr : U64) (pan : Bool) :
    ∃ t, Translation.new pa tcr t0 t1 sctlr pan = ok t ∧
      t.lower.unprivileged_faults = bit tcr 55 ∧ t.upper.unprivileged_faults = bit tcr 56 := by
  have e0 := test_ne tcr 36028797018963968#u64 55 (by decide) (by decide)
  have e1 := test_ne tcr 72057594037927936#u64 56 (by decide) (by decide)
  obtain ⟨a, ha, -⟩ := shr_spec tcr 14#i32 14 rfl (by decide)
  obtain ⟨b, hb, -⟩ := shr_spec tcr 30#i32 30 rfl (by decide)
  obtain ⟨c, hc, -⟩ := shr_spec tcr 32#i32 32 rfl (by decide)
  obtain ⟨d, hd, -⟩ := shr_spec tcr 16#i32 16 rfl (by decide)
  obtain ⟨ips, hips⟩ := output_size_ok c
  obtain ⟨r0, h0, -⟩ := region_size_spec tcr
  obtain ⟨r1, h1, -⟩ := region_size_spec d
  unfold Translation.new
  simp only [ha, hb, hc, hd, hips, h0, h1, TCR_A1_eq, TCR_EPD0_eq, TCR_TBI0_eq, TCR_EPD1_eq,
    TCR_TBI1_eq, TCR_E0PD0_eq, TCR_E0PD1_eq, SCTLR_WXN_eq, TCR_AS_eq, lift, Aeneas.Std.bind_ok, e0, e1]
  obtain ⟨x0, hx0⟩ := asid_of_ok t0 ((tcr &&& 68719476736#u64) != 0#u64)
  obtain ⟨x1, hx1⟩ := asid_of_ok t1 ((tcr &&& 68719476736#u64) != 0#u64)
  split <;> split <;> split <;> split <;> simp [hx0, hx1]

/-! ## Faults -/

theorem status_ok (c : Cause) (l : U8) : ∃ r, status c l = ok r := by
  unfold status
  simp only [lift, Aeneas.Std.bind_ok]
  cases c <;> refine bind_total ⟨_, rfl⟩ (fun _ => ⟨_, rfl⟩)

theorem external_status_ok (l : U8) : ∃ r, external_status l = ok r := by
  unfold external_status
  simp only [lift, Aeneas.Std.bind_ok]
  exact ⟨_, rfl⟩

theorem shl32_ok (x : U32) (k : I32) (h0 : 0 ≤ k.val) (h1 : k.val < 32) : ∃ r, x <<< k = ok r := by
  obtain ⟨r, h, -⟩ := run_ok (U32.ShiftLeft_IScalar_spec x k (by scalar_tac) (by scalar_tac))
  exact ⟨r, h⟩

theorem syndrome_ok (s : U8) (a : Access) (w el0 : Bool) : ∃ r, syndrome s a w el0 = ok r := by
  unfold syndrome
  simp only [lift, Aeneas.Std.bind_ok]
  repeat' refine bind_total ?_ (fun _ => ?_)
  all_goals first
    | exact ⟨_, rfl⟩
    | exact shl32_ok _ _ (by decide) (by decide)
    | (repeat' split) <;> first | exact ⟨_, rfl⟩ | exact shl32_ok _ _ (by decide) (by decide)

/-! ## Rights -/

/-- D8.4: what the permissions of a page permit. `el0` is EL0's data access, `ro` read-only. -/
def Permitted (t : Translation) (el0 ro uxn pxn : Bool) (a : Access) : Prop :=
  match a.unprivileged, a.reach with
  | true, .Read => el0 = true
  | true, .Write => el0 = true ∧ ro = false
  | true, .Atomic => el0 = true ∧ ro = false
  | true, .Fetch => uxn = false ∧ (t.write_never_execute = false ∨ el0 = false ∨ ro = true)
  | false, .Read => t.privileged_access_never = false ∨ el0 = false
  | false, .Write => ro = false ∧ (t.privileged_access_never = false ∨ el0 = false)
  | false, .Atomic => ro = false ∧ (t.privileged_access_never = false ∨ el0 = false)
  | false, .Fetch =>
    pxn = false ∧ (el0 = false ∨ ro = true) ∧ (t.write_never_execute = false ∨ ro = true)

set_option maxHeartbeats 4000000 in
/-- `allows` never panics, and is D8.4. -/
theorem allows_eq (t : Translation) (g : Page) (a : Access) :
    ∃ b, allows t g a = ok b ∧ (b = true ↔ Permitted t g.el0 g.read_only g.uxn g.pxn a) := by
  obtain ⟨k, y⟩ := a
  obtain ⟨lo, up, pa, wxn, pan, asid⟩ := t
  obtain ⟨f, s, l, el0, ro, uxn, pxn, gl, at', sh⟩ := g
  unfold allows Permitted
  cases y <;> cases k <;> cases el0 <;> cases ro <;> cases wxn <;> cases pan <;> cases uxn <;>
    cases pxn <;> simp

theorem missing_ok (c : Cause) (l : U8) (a : Access) : ∃ r, missing c l a = ok r := by
  obtain ⟨k, u⟩ := a
  cases k <;> exact ⟨_, rfl⟩

theorem refused_ok (t : Translation) (g : Page) (a : Access) : ∃ r, refused t g a = ok r := by
  obtain ⟨k, u⟩ := a
  unfold refused
  cases k
  · exact ⟨_, rfl⟩
  · exact ⟨_, rfl⟩
  · obtain ⟨b, hb, -⟩ := allows_eq t g { reach := Reach.Read, unprivileged := u }
    exact ⟨{ cause := .Permission, level := g.level, write := b }, by simp [hb]⟩
  · exact ⟨_, rfl⟩

/-! ## The start and the descriptors -/

theorem half_ok (t : Translation) (va : U64) : ∃ h, half t va = ok h := by
  have s55 : ∃ m : U64, (1#u64 <<< 55#i32 : Result U64) = ok m := ⟨_, rfl⟩
  obtain ⟨m, hm⟩ := s55
  unfold half
  simp only [hm, lift, Aeneas.Std.bind_ok]
  split <;> exact ⟨_, rfl⟩

/-- `FEAT_E0PD`: an access faults before any walk exactly when it is unprivileged and the half its
address is in has its E0PD bit set. It never panics. -/
theorem el0_blocked_eq (t : Translation) (va : U64) (a : Access) :
    ∃ b side, half t va = ok side ∧ el0_blocked t va a = ok b ∧
      (b = true ↔ a.unprivileged = true ∧ side.unprivileged_faults = true) := by
  obtain ⟨side, hs⟩ := half_ok t va
  cases hu : a.unprivileged
  · exact ⟨false, side, hs, by simp [el0_blocked, hu], by simp [hu]⟩
  · exact ⟨side.unprivileged_faults, side, hs, by simp [el0_blocked, hu, hs], by simp⟩

/-- `in_range` never panics. -/
theorem in_range_ok (t : Translation) (va : U64) : ∃ b, in_range t va = ok b := by
  obtain ⟨side, hs⟩ := half_ok t va
  obtain ⟨s, hsz, h16, h39⟩ := region_size_spec (UScalar.cast .U64 side.size)
  obtain ⟨m, hm⟩ : ∃ m : U64, (1#u64 <<< 55#i32 : Result U64) = ok m := ⟨_, rfl⟩
  have hc : (UScalar.cast .U32 s).val = s.val := U8.cast_U32_val_eq s
  obtain ⟨w, hw, hwv, -⟩ := run_ok (U32.sub_spec (x := 64#u32) (y := UScalar.cast .U32 s) (by scalar_tac))
  have hwb : 25 ≤ w.val ∧ w.val ≤ 48 := by
    have : (64#u32).val = 64 := rfl
    omega
  obtain ⟨d, hd, -⟩ := run_ok (U32.sub_spec (x := 56#u32) (y := w) (by scalar_tac))
  obtain ⟨o, ho, -⟩ := offset_mask_spec d
  obtain ⟨x, hx, -⟩ := run_ok (U64.ShiftRight_spec core.num.U64.MAX w (by scalar_tac))
  obtain ⟨y, hy, -⟩ := run_ok (U64.ShiftRight_spec va w (by scalar_tac))
  unfold in_range
  simp only [hs, hsz, hm, hw, lift, Aeneas.Std.bind_ok]
  cases side.top_byte_ignored <;>
    simp only [hd, ho, hx, hy, ite_true, ite_false, Bool.false_eq_true, Aeneas.Std.bind_ok] <;>
    split <;> exact bind_total ⟨_, rfl⟩ (fun _ => ⟨_, rfl⟩)

/-- A table a walk reads: its level, index width and alignment. -/
def Fits (c : Cursor) : Prop :=
  c.level.val ≤ 3 ∧ c.width.val ≤ 11 ∧ c.table.val % 2 ^ (c.width.val + 3) = 0

/-- The table `c` is the one the TTBR of `va`'s half names: its bits 47 down to the table's size. -/
def Rooted (t : Translation) (va : U64) (c : Cursor) : Prop :=
  ∃ side, half t va = ok side ∧ c.granule = side.granule ∧
    c.table.val = side.ttbr.val % 2 ^ 48 / 2 ^ (c.width.val + 3) * 2 ^ (c.width.val + 3)

/-- `start` never panics, whatever the registers and the address, and its table fits and is the
TTBR's. -/
theorem start_spec (t : Translation) (va : U64) :
    start t va ⦃ r => match r with
      | .Ok c => Fits c ∧ Rooted t va c
      | .Err _ => True ⦄ := by
  obtain ⟨side, hs⟩ := half_ok t va
  obtain ⟨b, hb⟩ := in_range_ok t va
  obtain ⟨ab, hab⟩ := address_beyond_ok t.physical_bits
  obtain ⟨s, hsz, h16, h39⟩ := region_size_spec (UScalar.cast .U64 side.size)
  have hc : (UScalar.cast .U32 s).val = s.val := U8.cast_U32_val_eq s
  obtain ⟨inp, hi, hiv, -⟩ := run_ok (U32.sub_spec (x := 64#u32) (y := UScalar.cast .U32 s) (by scalar_tac))
  have hib : 25 ≤ inp.val ∧ inp.val ≤ 48 := by
    have : (64#u32).val = 64 := rfl
    omega
  obtain ⟨l0, h0, v0⟩ := level_shift_eq side.granule 0#u8
  obtain ⟨l1, h1, v1⟩ := level_shift_eq side.granule 1#u8
  obtain ⟨l2, h2, v2⟩ := level_shift_eq side.granule 2#u8
  -- The first level's table: its width is what the region leaves above the level.
  have finish : ∀ level : U8, level.val ≤ 3 → levelBits side.granule level.val < inp.val →
      inp.val ≤ levelBits side.granule level.val + 11 →
      (do
        let i6 ← level_shift side.granule level
        let width ← inp - i6
        let i7 ← lift (side.ttbr &&& ADDRESS)
        let i8 ← width + 3#u32
        let i9 ← offset_mask i8
        let i10 ← lift (~~~ i9)
        let table ← lift (i7 &&& i10)
        ok (core.result.Result.Ok (E := Cause)
          { table, level, width, granule := side.granule, el0 := true, read_only := false,
            uxn := false, pxn := false : Cursor })) ⦃ r => match r with
          | .Ok c => Fits c ∧ Rooted t va c
          | .Err _ => True ⦄ := by
    intro level hl hlo hhi
    obtain ⟨ls, hls, lsv⟩ := level_shift_eq side.granule level
    obtain ⟨w, hw, hwv, -⟩ := run_ok (U32.sub_spec (x := inp) (y := ls) (by omega))
    obtain ⟨w3, hw3, hw3v⟩ := run_ok (U32.add_spec (x := w) (y := 3#u32) (by scalar_tac))
    obtain ⟨m, hm, hmb⟩ := offset_mask_spec w3
    simp only [hls, hw, hw3, hm, lift, Aeneas.Std.bind_ok, spec_ok]
    have e3 : w3.val = w.val + 3 := by simpa using hw3v
    refine ⟨⟨hl, by simp only; omega, ?_⟩, side, hs, rfl, ?_⟩
    · simp only
      rw [← e3]
      exact and_high _ _ _ hmb
    · simp only
      rw [← e3]
      exact aligned_val _ _ _ hmb
  have step0 : levelBits side.granule 0 + 11 ≥ 48 := by cases side.granule <;> decide
  have gap : ∀ n, n < 3 → levelBits side.granule n ≤ levelBits side.granule (n + 1) + 11 := by
    intro n hn
    have : n = 0 ∨ n = 1 ∨ n = 2 := by omega
    rcases this with h | h | h <;> subst h <;> cases side.granule <;> decide
  have low : levelBits side.granule 3 < 25 := by cases side.granule <;> decide
  unfold start
  simp only [hs, hb, Aeneas.Std.bind_ok]
  cases b
  · simp
  simp only [ite_true]
  cases side.disabled
  swap
  · simp
  simp only [Bool.false_eq_true, ite_false, hab, lift, Aeneas.Std.bind_ok]
  split
  · simp
  simp only [hsz, hi, h0, Aeneas.Std.bind_ok]
  simp only [lift, Aeneas.Std.bind_ok] at finish
  have e0 : (0#u8).val = 0 := rfl
  have e1 : (1#u8).val = 1 := rfl
  have e2 : (2#u8).val = 2 := rfl
  have e3 : (3#u8).val = 3 := rfl
  rw [e0] at v0; rw [e1] at v1; rw [e2] at v2
  by_cases c0 : inp > l0
  · simp only [c0, ite_true, Aeneas.Std.bind_ok]
    have : l0.val < inp.val := by scalar_tac
    exact finish 0#u8 (by decide) (by rw [e0]; omega) (by rw [e0]; omega)
  simp only [c0, ite_false, h1, Aeneas.Std.bind_ok]
  have n0 : inp.val ≤ l0.val := by scalar_tac
  by_cases c1 : inp > l1
  · simp only [c1, ite_true, Aeneas.Std.bind_ok]
    have : l1.val < inp.val := by scalar_tac
    have := gap 0 (by decide)
    exact finish 1#u8 (by decide) (by rw [e1]; omega) (by rw [e1]; simp only [Nat.zero_add] at this; omega)
  simp only [c1, ite_false, h2, Aeneas.Std.bind_ok]
  have n1 : inp.val ≤ l1.val := by scalar_tac
  by_cases c2 : inp > l2
  · simp only [c2, ite_true, Aeneas.Std.bind_ok]
    have : l2.val < inp.val := by scalar_tac
    have := gap 1 (by decide)
    exact finish 2#u8 (by decide) (by rw [e2]; omega) (by rw [e2]; simp only [Nat.reduceAdd] at this; omega)
  simp only [c2, ite_false, Aeneas.Std.bind_ok]
  have n2 : inp.val ≤ l2.val := by scalar_tac
  have := gap 2 (by decide)
  exact finish 3#u8 (by decide) (by rw [e3]; omega) (by rw [e3]; simp only [Nat.reduceAdd] at this; omega)

/-- D8.2: which of a table's descriptors translates `va`, in a table of `2 ^ width` of them. -/
def index (va : Nat) (g : Granule) (level width : Nat) : Nat := va / 2 ^ levelBits g level % 2 ^ width

/-- `entry_address` never panics, and is the descriptor's address. -/
theorem entry_address_eq (c : Cursor) (va : U64) (h : Fits c) :
    ∃ a, entry_address c va = ok a ∧
      a.val = c.table.val + 8 * index va.val c.granule c.level.val c.width.val := by
  obtain ⟨-, hw, ht⟩ := h
  obtain ⟨s, hs, sv⟩ := level_shift_eq c.granule c.level
  have hsb := levelBits_bounds c.granule c.level.val
  obtain ⟨x, hx, xv, -⟩ := run_ok (U64.ShiftRight_spec va s (by scalar_tac))
  obtain ⟨m, hm, hmb⟩ := offset_mask_spec c.width
  have mv := mask_val m c.width.val (by omega) hmb
  have iv : (x &&& m).val = index va.val c.granule c.level.val c.width.val := by
    rw [UScalar.val_and, mv, Nat.and_two_pow_sub_one_eq_mod, xv, Nat.shiftRight_eq_div_pow, sv]
    rfl
  have hlt : (x &&& m).val < 2 ^ c.width.val := by rw [iv]; exact Nat.mod_lt _ (Nat.two_pow_pos _)
  have hb : 2 ^ c.width.val ≤ 2 ^ 11 := Nat.pow_le_pow_right (by decide) hw
  obtain ⟨r, h1, h2, -⟩ :=
    run_ok (U64.ShiftLeft_IScalar_spec (x &&& m) 3#i32 (by decide) (by decide))
  have hr : r.val = 8 * (x &&& m).val := by
    have e : IScalar.toNat 3#i32 = 3 := rfl
    rw [h2, e]
    simp [Nat.shiftLeft_eq, U64.size, U64.numBits]
    have : (x &&& m).val < 2048 := by omega
    simp only [UScalar.val_and] at this ⊢
    omega
  refine ⟨c.table ||| r, by simp only [entry_address, hs, hx, hm, h1, lift, Aeneas.Std.bind_ok], ?_⟩
  have h8 : 8 * (x &&& m).val < 2 ^ (c.width.val + 3) := by
    rw [Nat.pow_add]; omega
  have := Nat.two_pow_add_eq_or_of_lt h8 (c.table.val / 2 ^ (c.width.val + 3))
  rw [Nat.mul_div_cancel' (Nat.dvd_of_mod_eq_zero ht)] at this
  rw [UScalar.val_or, hr, ← this, iv]

theorem has_blocks_ok (g : Granule) (l : U8) : ∃ b, has_blocks g l = ok b := by
  unfold has_blocks
  cases g
  · simp only; split <;> exact ⟨_, rfl⟩
  · exact ⟨_, rfl⟩

theorem valid_spec (c : Cursor) (e : U64) :
    ∃ b, valid c e = ok b ∧ (b = true → bit e 0 = true) := by
  obtain ⟨h, hh⟩ := has_blocks_ok c.granule c.level
  have b0 := test_ne e 1#u64 0 (by decide) (by decide)
  have b1 := test_ne e 2#u64 1 (by decide) (by decide)
  unfold valid
  simp only [VALID_eq, TABLE_OR_PAGE_eq, lift, Aeneas.Std.bind_ok, b0, b1, hh]
  cases bit e 0
  · exact ⟨false, by simp, by simp⟩
  cases bit e 1
  swap
  · exact ⟨true, by simp, by simp⟩
  by_cases hc : c.level < 3#u8
  · exact ⟨h, by simp [hc], by simp⟩
  · exact ⟨false, by simp [hc], by simp⟩

theorem leaf_ok (c : Cursor) (e : U64) : ∃ g, leaf c e = ok g ∧ g.level = c.level := by
  obtain ⟨s, hs, -⟩ := level_shift_eq c.granule c.level
  obtain ⟨m, hm, -⟩ := offset_mask_spec s
  obtain ⟨a, ha, -⟩ := shr_spec e 2#i32 2 rfl (by decide)
  obtain ⟨b, hb, -⟩ := shr_spec e 8#i32 8 rfl (by decide)
  have ite_ok : ∀ (p : Bool) (x y : Bool), (if p = true then (ok x : Result Bool) else ok y) =
      ok (if p = true then x else y) := by intro p x y; cases p <;> rfl
  unfold leaf
  simp only [hs, hm, ha, hb, AP_EL0_eq, AP_READ_ONLY_eq, UXN_eq, PXN_eq, NOT_GLOBAL_eq, lift,
    Aeneas.Std.bind_ok, ite_ok]
  exact ⟨_, rfl, rfl⟩

/-- A table a table descriptor `e` read at `c` names: one level down, a whole granule, at the
descriptor's address. -/
theorem next_table_spec (c : Cursor) (e : U64) (h : c.level.val < 3) :
    next_table c e ⦃ n => Fits n ∧ n.level.val = c.level.val + 1 ∧ n.granule = c.granule ∧
      n.width.val = pageBits c.granule - 3 ∧
      n.table.val = e.val % 2 ^ 48 / 2 ^ pageBits c.granule * 2 ^ pageBits c.granule ⦄ := by
  obtain ⟨s, hs, sv⟩ := granule_shift_eq c.granule
  have hp := pageBits_bounds c.granule
  obtain ⟨m, hm, hmb⟩ := offset_mask_spec s
  obtain ⟨l, hl, lv⟩ := run_ok (U8.add_spec (x := c.level) (y := 1#u8) (by scalar_tac))
  obtain ⟨w, hw, wv, -⟩ := run_ok (U32.sub_spec (x := s) (y := 3#u32) (by scalar_tac))
  have lv' : l.val = c.level.val + 1 := by simpa using lv
  have wv' : w.val = pageBits c.granule - 3 := by
    have : (3#u32).val = 3 := rfl
    omega
  have al : (e &&& ADDRESS &&& ~~~m).val =
      e.val % 2 ^ 48 / 2 ^ pageBits c.granule * 2 ^ pageBits c.granule := by
    rw [← sv]; exact aligned_val e m s.val hmb
  have ite_ok : ∀ (p : Bool) (x y : Bool), (if p = true then (ok x : Result Bool) else ok y) =
      ok (if p = true then x else y) := by intro p x y; cases p <;> rfl
  obtain ⟨n, hn, nt, nl, nw, ng⟩ : ∃ n, next_table c e = ok n ∧
      n.table = e &&& ADDRESS &&& ~~~m ∧ n.level = l ∧ n.width = w ∧ n.granule = c.granule := by
    unfold next_table
    simp only [hs, hm, hl, hw, AP_TABLE_NO_EL0_eq, AP_TABLE_READ_ONLY_eq, UXN_TABLE_eq,
      PXN_TABLE_eq, lift, Aeneas.Std.bind_ok, ite_ok]
    split <;> exact ⟨_, rfl, rfl, rfl, rfl, rfl⟩
  rw [hn, spec_ok]
  have nwv : n.width.val = pageBits c.granule - 3 := by rw [nw]; exact wv'
  have nlv : n.level.val = c.level.val + 1 := by rw [nl]; exact lv'
  have ntv : n.table.val = e.val % 2 ^ 48 / 2 ^ pageBits c.granule * 2 ^ pageBits c.granule := by
    rw [nt]; exact al
  refine ⟨⟨by omega, by omega, ?_⟩, nlv, ng, nwv, ntv⟩
  have : n.width.val + 3 = pageBits c.granule := by omega
  rw [this, ntv]
  exact Nat.mul_mod_left _ _

/-- D8.3: the table a descriptor names, in a granule's size. -/
def tableOf (g : Granule) (e : U64) : Nat := e.val % 2 ^ 48 / 2 ^ pageBits g * 2 ^ pageBits g

/-- `step` never panics for a table that fits. It leads to another table only from a valid table
descriptor, one level down, and answers a page only from a valid descriptor, at its own level. -/
theorem step_spec (t : Translation) (c : Cursor) (e : U64) (h : Fits c) :
    step t c e ⦃ s => match s with
      | .Fault _ => True
      | .Table n => bit e 0 = true ∧ Fits n ∧ n.level.val = c.level.val + 1 ∧ n.granule = c.granule ∧
          n.width.val = pageBits c.granule - 3 ∧ n.table.val = tableOf c.granule e
      | .Page g => bit e 0 = true ∧ g.level = c.level ⦄ := by
  obtain ⟨v, hv, h0⟩ := valid_spec c e
  obtain ⟨ab, hab⟩ := address_beyond_ok t.physical_bits
  obtain ⟨g, hg, gl⟩ := leaf_ok c e
  unfold step
  simp only [hv, Aeneas.Std.bind_ok]
  cases v
  · simp
  simp only [ite_true, hab, lift, Aeneas.Std.bind_ok]
  split
  · simp
  have leafed : (do
      let i ← AF
      let i1 ← lift (e &&& i)
      if i1 = 0#u64 then ok (Descriptor.Fault Cause.AccessFlag)
      else do
        let p ← leaf c e
        ok (Descriptor.Page p)) ⦃ s => match s with
      | .Fault _ => True
      | .Table n => bit e 0 = true ∧ Fits n ∧ n.level.val = c.level.val + 1 ∧ n.granule = c.granule ∧
          n.width.val = pageBits c.granule - 3 ∧ n.table.val = tableOf c.granule e
      | .Page g => bit e 0 = true ∧ g.level = c.level ⦄ := by
    simp only [AF_eq, lift, Aeneas.Std.bind_ok]
    split
    · simp
    simp only [hg, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨h0 rfl, gl⟩
  simp only [lift, Aeneas.Std.bind_ok] at leafed
  by_cases hl : c.level < 3#u8
  · have hl' : c.level.val < 3 := by scalar_tac
    simp only [hl, ite_true, TABLE_OR_PAGE_eq, lift, Aeneas.Std.bind_ok]
    split
    · obtain ⟨n, hn, p1, p2, p3, p4, p5⟩ := run_ok (next_table_spec c e hl')
      simp only [hn, Aeneas.Std.bind_ok, spec_ok]
      exact ⟨h0 rfl, p1, p2, p3, p4, p5⟩
    · exact leafed
  · simp only [hl, ite_false]
    exact leafed

/-! ## The walk

`walk` is generic over its memory. `watched` is memory that answers each read with anything at all,
which may depend on all that was read before, and keeps a log: a theorem about every `watched` is
about every memory, since the walk sees only answers. -/

/-- One read of a walk, and what it was answered. -/
structure Event where
  address : U64
  word : Option U64

/-- Everybody else: any answer to any read. -/
abbrev Others := List Event → U64 → Option U64

/-- Memory that others write, whose state is the log of this vCPU's reads. -/
def watched (o : Others) : Memory (List Event) where
  read log x := ok (o log x, log ++ [⟨x, o log x⟩])

/-- The reads of a walk from the table `c` on: each is of the descriptor for `va` in that table, and
the next is in the table the descriptor just read names, one level down. -/
def Chain (va : Nat) (g : Granule) : Nat → Nat → Nat → List Event → Prop
  | _, _, _, [] => True
  | level, width, table, ev :: rest =>
    level ≤ 3 ∧ ev.address.val = table + 8 * index va g level width ∧
    (rest = [] ∨ ∃ e, ev.word = some e ∧ bit e 0 = true ∧
      Chain va g (level + 1) (pageBits g - 3) (tableOf g e) rest)

/-- One pass of the walk's loop. -/
abbrev pass {M : Type} (inst : Memory M) (t : Translation) (va : U64) (a : Access) (s : M × Cursor) :=
  walk_loop.body inst t va a s.1 s.2

theorem walk_loop_done {M : Type} (inst : Memory M) (m : M) (t : Translation) (va : U64)
    (a : Access) (c : Cursor) (y : Walked × M)
    (h : walk_loop.body inst t va a m c = ok (.done y)) : walk_loop inst m t va a c = ok y := by
  unfold walk_loop
  rw [loop.eq_def]
  simp [h]

theorem walk_loop_cont {M : Type} (inst : Memory M) (m m' : M) (t : Translation) (va : U64)
    (a : Access) (c c' : Cursor) (h : walk_loop.body inst t va a m c = ok (.cont (m', c'))) :
    walk_loop inst m t va a c = walk_loop inst m' t va a c' := by
  unfold walk_loop
  conv_lhs => rw [loop.eq_def]
  simp [h]

/-- What one pass over `watched` memory does: one read, of the descriptor for `va`; then it ends, or
goes on in the table that descriptor names. -/
theorem pass_watched (o : Others) (t : Translation) (va : U64) (a : Access) (log : List Event)
    (c : Cursor) (hc : Fits c) :
    pass (watched o) t va a (log, c) ⦃ r => ∃ x w,
      x.val = c.table.val + 8 * index va.val c.granule c.level.val c.width.val ∧
      match r with
      | .done r => r.2 = log ++ [⟨x, w⟩]
      | .cont s' => s'.1 = log ++ [⟨x, w⟩] ∧ Fits s'.2 ∧ s'.2.level.val = c.level.val + 1 ∧
          s'.2.granule = c.granule ∧ s'.2.width.val = pageBits c.granule - 3 ∧
          ∃ e, w = some e ∧ bit e 0 = true ∧ s'.2.table.val = tableOf c.granule e ⦄ := by
  obtain ⟨x, hx, hxv⟩ := entry_address_eq c va hc
  have hrd : (watched o).read log x = ok (o log x, log ++ [⟨x, o log x⟩]) := rfl
  unfold pass walk_loop.body
  simp only [hx, Aeneas.Std.bind_ok, hrd, Aeneas.Std.uncurry_apply_pair]
  generalize o log x = w
  cases w with
  | none => simp only [spec_ok]; exact ⟨x, none, hxv, rfl⟩
  | some e =>
    obtain ⟨d, hd, hspec⟩ := run_ok (step_spec t c e hc)
    simp only [hd, Aeneas.Std.bind_ok]
    cases d with
    | Fault cause =>
      obtain ⟨ab, hab⟩ := missing_ok cause c.level a
      simp only [hab, Aeneas.Std.bind_ok, spec_ok]
      exact ⟨x, some e, hxv, rfl⟩
    | Table n =>
      simp only [spec_ok]
      obtain ⟨p0, p1, p2, p3, p4, p5⟩ := hspec
      exact ⟨x, some e, hxv, rfl, p1, p2, p3, p4, e, rfl, p0, p5⟩
    | Page g =>
      obtain ⟨b, hb, -⟩ := allows_eq t g a
      simp only [hb, Aeneas.Std.bind_ok]
      cases b
      · obtain ⟨ab, hab⟩ := refused_ok t g a
        simp only [Bool.false_eq_true, ite_false, hab, Aeneas.Std.bind_ok, spec_ok]
        exact ⟨x, some e, hxv, rfl⟩
      · simp only [ite_true, spec_ok]
        exact ⟨x, some e, hxv, rfl⟩

/-- The loop from a table that fits, after `log`: it ends, having added at most one read for each
level from the table's to 3, each where the one before says. -/
theorem loop_watched (o : Others) (t : Translation) (va : U64) (a : Access) :
    ∀ (n : Nat) (log : List Event) (c : Cursor), c.level.val + n = 4 → Fits c →
      walk_loop (watched o) log t va a c ⦃ r => ∃ more, r.2 = log ++ more ∧ more.length ≤ n ∧
        Chain va.val c.granule c.level.val c.width.val c.table.val more ⦄ := by
  intro n
  induction n with
  | zero =>
    intro log c hn hc
    exact absurd hc.1 (by omega)
  | succ n ih =>
    intro log c hn hc
    obtain ⟨r, hr, x, w, hxv, hres⟩ := run_ok (pass_watched o t va a log c hc)
    cases r with
    | done y =>
      rw [walk_loop_done _ _ _ _ _ _ _ hr, spec_ok]
      exact ⟨[⟨x, w⟩], hres, by simp, ⟨hc.1, hxv, .inl rfl⟩⟩
    | cont s' =>
      obtain ⟨m, c'⟩ := s'
      obtain ⟨h1, h2, h3, h4, h5, e, h6, h7, h8⟩ := hres
      simp only at h1 h2 h3 h4 h5 h8
      rw [walk_loop_cont _ _ _ _ _ _ _ _ hr]
      refine spec_mono (ih m c' (by omega) h2) ?_
      rintro r ⟨more, m1, m2, m3⟩
      refine ⟨⟨x, w⟩ :: more, by rw [m1, h1]; simp, by simp; omega, hc.1, hxv, ?_⟩
      refine .inr ⟨e, h6, h7, ?_⟩
      rw [h3, h4, h5, h8] at m3
      exact m3

/-- Whatever other vCPUs do to memory meanwhile, `walk` never panics and ends. It reads nothing when
`start` faults. Otherwise it reads at most one descriptor for each level from the first to 3: the one
for `va` in the TTBR's table, then in the table each valid descriptor read names. It can't write:
`Memory` has no way to. -/
theorem walk_watched (o : Others) (t : Translation) (va : U64) (a : Access) :
    walk (watched o) [] t va a ⦃ r =>
      r.2.length ≤ 4 ∧
      ((el0_blocked t va a = ok true ∧ r.2 = []) ∨
       (∃ c, start t va = ok (.Err c) ∧ r.2 = []) ∨
       (∃ c, start t va = ok (.Ok c) ∧ Rooted t va c ∧ r.2.length + c.level.val ≤ 4 ∧
          Chain va.val c.granule c.level.val c.width.val c.table.val r.2)) ⦄ := by
  obtain ⟨blocked, -, -, hb, -⟩ := el0_blocked_eq t va a
  obtain ⟨s, hs, hspec⟩ := run_ok (start_spec t va)
  unfold walk
  simp only [hb, Aeneas.Std.bind_ok]
  cases blocked with
  | true =>
    obtain ⟨ab, hab⟩ := missing_ok Cause.Translation 0#u8 a
    simp only [hab, Aeneas.Std.bind_ok, ite_true, spec_ok]
    exact ⟨by simp, .inl ⟨by first | exact hb | trivial, by first | rfl | trivial⟩⟩
  | false =>
  simp only [Bool.false_eq_true, ite_false, hs, Aeneas.Std.bind_ok]
  cases s with
  | Err c =>
    obtain ⟨ab, hab⟩ := missing_ok c 0#u8 a
    simp only [hab, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨by simp, .inr (.inl ⟨c, by first | rfl | trivial | simp [hs], by first | rfl | trivial⟩)⟩
  | Ok c =>
    have hf : Fits c := hspec.1
    have h3 := hf.1
    refine spec_mono (loop_watched o t va a (4 - c.level.val) [] c (by omega) hf) ?_
    rintro r ⟨more, m1, m2, m3⟩
    simp only [List.nil_append] at m1
    subst m1
    exact ⟨by omega, .inr (.inr ⟨c, by first | rfl | trivial | simp [hs], hspec.2, by omega, m3⟩)⟩

/-- `walk` never panics for any memory that answers: whatever `read` returns, if it returns, so does
the walk. -/
theorem walk_total {M : Type} (inst : Memory M) (hm : ∀ m x, ∃ r, inst.read m x = ok r)
    (m : M) (t : Translation) (va : U64) (a : Access) :
    ∃ r, walk inst m t va a = ok r := by
  have loop_total : ∀ (n : Nat) (m : M) (c : Cursor), c.level.val + n = 4 → Fits c →
      ∃ r, walk_loop inst m t va a c = ok r := by
    intro n
    induction n with
    | zero => intro m c hn hc; exact absurd hc.1 (by omega)
    | succ n ih =>
      intro m c hn hc
      obtain ⟨x, hx, -⟩ := entry_address_eq c va hc
      obtain ⟨⟨w, m1⟩, hw⟩ := hm m x
      have ends : ∀ y, walk_loop.body inst t va a m c = ok (.done y) →
          ∃ r, walk_loop inst m t va a c = ok r := fun y h => ⟨y, walk_loop_done _ _ _ _ _ _ _ h⟩
      have body : walk_loop.body inst t va a m c = (do
          match w with
          | none => ok (.done (.NoMemory x c.level, m1))
          | some e =>
            let d ← step t c e
            match d with
            | .Fault cause =>
              let ab ← missing cause c.level a
              ok (.done (.Fault ab, m1))
            | .Table next => ok (.cont (m1, next))
            | .Page g =>
              let b ← allows t g a
              if b then ok (.done (.Mapped g, m1))
              else
                let ab ← refused t g a
                ok (.done (.Fault ab, m1))) := by
        unfold walk_loop.body
        simp only [hx, Aeneas.Std.bind_ok, hw, Aeneas.Std.uncurry_apply_pair]
        cases w <;> rfl
      cases w with
      | none => exact ends _ body
      | some e =>
        obtain ⟨d, hd, hspec⟩ := run_ok (step_spec t c e hc)
        simp only [hd, Aeneas.Std.bind_ok] at body
        cases d with
        | Fault cause =>
          obtain ⟨ab, hab⟩ := missing_ok cause c.level a
          simp only [hab, Aeneas.Std.bind_ok] at body
          exact ends _ body
        | Table c' =>
          obtain ⟨-, p1, p2, -⟩ := hspec
          rw [walk_loop_cont _ _ _ _ _ _ _ _ body]
          exact ih m1 c' (by omega) p1
        | Page g =>
          obtain ⟨b, hb, -⟩ := allows_eq t g a
          simp only [hb, Aeneas.Std.bind_ok] at body
          cases b
          · obtain ⟨ab, hab⟩ := refused_ok t g a
            simp only [Bool.false_eq_true, ite_false, hab, Aeneas.Std.bind_ok] at body
            exact ends _ body
          · simp only [ite_true] at body
            exact ends _ body
  obtain ⟨blocked, -, -, hb, -⟩ := el0_blocked_eq t va a
  obtain ⟨s, hs, hspec⟩ := run_ok (start_spec t va)
  unfold walk
  simp only [hb, Aeneas.Std.bind_ok]
  cases blocked with
  | true =>
    obtain ⟨ab, hab⟩ := missing_ok Cause.Translation 0#u8 a
    simp only [hab, Aeneas.Std.bind_ok, ite_true]
    exact ⟨_, rfl⟩
  | false =>
  simp only [Bool.false_eq_true, ite_false, hs, Aeneas.Std.bind_ok]
  cases s with
  | Err c =>
    obtain ⟨ab, hab⟩ := missing_ok c 0#u8 a
    simp only [hab, Aeneas.Std.bind_ok]
    exact ⟨_, rfl⟩
  | Ok c =>
    have hf : Fits c := hspec.1
    have h3 := hf.1
    exact loop_total (4 - c.level.val) m c (by omega) hf

/-- `FEAT_E0PD`: when `el0_blocked` holds, `walk` returns a translation fault at level 0 for the
access, in any memory, and leaves that memory as it was: it reads nothing. -/
theorem walk_blocked {M : Type} (inst : Memory M) (m : M) (t : Translation) (va : U64) (a : Access)
    (h : el0_blocked t va a = ok true) :
    ∃ ab, missing Cause.Translation 0#u8 a = ok ab ∧ ab.cause = Cause.Translation ∧ ab.level = 0#u8 ∧
      walk inst m t va a = ok (Walked.Fault ab, m) := by
  obtain ⟨ab, hab⟩ := missing_ok Cause.Translation 0#u8 a
  have hc : ab.cause = Cause.Translation ∧ ab.level = 0#u8 := by
    unfold missing at hab
    cases hr : a.reach <;> simp [hr] at hab <;> (subst hab; exact ⟨rfl, rfl⟩)
  refine ⟨ab, hab, hc.1, hc.2, ?_⟩
  unfold walk
  simp only [h, Aeneas.Std.bind_ok, hab, ite_true]

/-- The same in memory others write: the log of reads stays empty. -/
theorem walk_blocked_watched (o : Others) (t : Translation) (va : U64) (a : Access)
    (h : el0_blocked t va a = ok true) :
    ∃ ab, ab.cause = Cause.Translation ∧ ab.level = 0#u8 ∧
      walk (watched o) [] t va a = ok (Walked.Fault ab, []) := by
  obtain ⟨ab, -, h1, h2, h3⟩ := walk_blocked (watched o) [] t va a h
  exact ⟨ab, h1, h2, h3⟩

/-- `physical` never panics, for any page and address. -/
theorem physical_ok (g : Page) (va : U64) : ∃ r, physical g va = ok r := by
  obtain ⟨m, hm, -⟩ := offset_mask_spec g.shift
  exact ⟨g.frame ||| (va &&& m), by simp [physical, hm, lift]⟩

/-! ## The TLB -/

/-- `va`'s bits 55:0 are in the page the entry is for. -/
def Covers (e : tlb.Entry) (va : U64) : Prop :=
  va.val % 2 ^ 56 / 2 ^ e.page.shift.val * 2 ^ e.page.shift.val = e.base.val

def Answers (e : tlb.Entry) (va : U64) (asid : U16) : Prop :=
  Covers e va ∧ (e.page.global = true ∨ e.asid = asid)

/-- What a TLBI operation drops (D8.14). -/
def Drops : tlb.Tlbi → tlb.Entry → Prop
  | .All, _ => True
  | .Asid q, e => e.page.global = false ∧ e.asid = q
  | .Address va q, e => Answers e va q
  | .EveryAsid va, e => Covers e va

theorem compared_val : tlb.COMPARED.val = 2 ^ 56 - 1 := by unfold tlb.COMPARED; rfl

theorem base_val (va m : U64) (s : Nat) (hm : ∀ i < 64, bit m i = decide (i < s)) :
    (va &&& tlb.COMPARED &&& ~~~m).val = va.val % 2 ^ 56 / 2 ^ s * 2 ^ s := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [run_div, ← bit_val, ← bit_val, bit_and, bit_and]
  by_cases h : i < 64
  · have cb : bit tlb.COMPARED i = decide (i < 56) := by
      rw [bit_val, compared_val, Nat.testBit_two_pow_sub_one]
    rw [cb, bit_not _ _ h, hm i h]
    by_cases h1 : i < s
    · have : ¬ s ≤ i := by omega
      simp [h1, this]
    · have : s ≤ i := by omega
      by_cases h2 : i < 56 <;> simp [h1, h2, this]
  · simp [bit_ge va i (by omega)]

theorem covers_eq (e : tlb.Entry) (va : U64) :
    ∃ b, tlb.covers e va = ok b ∧ (b = true ↔ Covers e va) := by
  obtain ⟨m, hm, hmb⟩ := offset_mask_spec e.page.shift
  unfold tlb.covers Covers
  simp only [hm, lift, Aeneas.Std.bind_ok]
  refine ⟨_, rfl, ?_⟩
  rw [← base_val va m _ hmb, decide_eq_true_iff]
  exact ⟨fun h => by rw [h], fun h => UScalar.eq_of_val_eq h⟩

theorem answers_eq (e : tlb.Entry) (va : U64) (q : U16) :
    ∃ b, tlb.answers e va q = ok b ∧ (b = true ↔ Answers e va q) := by
  obtain ⟨b, hb, hc⟩ := covers_eq e va
  unfold tlb.answers Answers
  simp only [hb, Aeneas.Std.bind_ok, ← hc]
  cases b <;> cases e.page.global <;> simp

/-- `drops` never panics, and is `Drops`. -/
theorem drops_eq (w : tlb.Tlbi) (e : tlb.Entry) :
    ∃ b, tlb.drops w e = ok b ∧ (b = true ↔ Drops w e) := by
  cases w with
  | All => simp [tlb.drops, Drops]
  | Asid q => unfold tlb.drops Drops; cases hg : e.page.global <;> simp [hg]
  | Address va q => exact answers_eq e va q
  | EveryAsid va => exact covers_eq e va

/-- The entry cached for the page `va` is in answers for the addresses of that page alone, compared
in bits 55:0, under its ASID, or under any when it is global. -/
theorem entry_spec (va : U64) (q : U16) (g : Page) :
    tlb.entry va q g ⦃ e => e.page = g ∧ e.asid = q ∧
      ∀ va' q', Answers e va' q' ↔
        (va'.val % 2 ^ 56 / 2 ^ g.shift.val = va.val % 2 ^ 56 / 2 ^ g.shift.val ∧
          (g.global = true ∨ q = q')) ⦄ := by
  obtain ⟨m, hm, hmb⟩ := offset_mask_spec g.shift
  unfold tlb.entry
  simp only [hm, lift, Aeneas.Std.bind_ok, spec_ok]
  refine ⟨by simp, by simp, fun va' q' => ?_⟩
  unfold Answers Covers
  simp only [base_val va m _ hmb]
  have : 0 < 2 ^ g.shift.val := Nat.two_pow_pos _
  constructor
  · rintro ⟨h1, h2⟩; exact ⟨Nat.eq_of_mul_eq_mul_right this h1, h2⟩
  · rintro ⟨h1, h2⟩; exact ⟨by rw [h1], h2⟩

/-- `operand` never panics: the address is the register's bits 43:0, 12 up. -/
theorem operand_spec (r : U64) (s : Bool) :
    tlb.operand r s ⦃ o => o.1.val = r.val % 2 ^ 44 * 2 ^ 12 ⦄ := by
  have hv : (r &&& 17592186044415#u64).val = r.val % 2 ^ 44 := by
    simpa using Nat.and_two_pow_sub_one_eq_mod r.val 44
  obtain ⟨x, h1, h2, -⟩ :=
    run_ok (U64.ShiftLeft_IScalar_spec (r &&& 17592186044415#u64) 12#i32 (by decide) (by decide))
  obtain ⟨q, hq⟩ := asid_of_ok r s
  unfold tlb.operand
  simp only [h1, hq, lift, Aeneas.Std.bind_ok, spec_ok]
  have e : IScalar.toNat 12#i32 = 12 := rfl
  have : r.val % 2 ^ 44 < 2 ^ 44 := Nat.mod_lt _ (by decide)
  rw [h2, hv, e]
  simp [Nat.shiftLeft_eq, U64.size, U64.numBits]
  omega

open Classical in
/-- What a TLBI operation leaves in a slot. -/
noncomputable def left (w : tlb.Tlbi) : Option tlb.Entry → Option tlb.Entry
  | none => none
  | some e => if Drops w e then none else some e

theorem keep_eq (o : Option tlb.Entry) (w : tlb.Tlbi) : tlb.keep o w = ok (left w o) := by
  cases o with
  | none => rfl
  | some e =>
    obtain ⟨b, hb, h⟩ := drops_eq w e
    unfold tlb.keep left
    simp only [hb, Aeneas.Std.bind_ok]
    cases b
    · have : ¬ Drops w e := fun hd => by simpa using h.mpr hd
      simp [this]
    · simp [h.mp rfl]

/-- `flush` never panics and ends, and leaves in each slot what the invalidation doesn't drop. -/
theorem flush_spec (slots : Slice (Option tlb.Entry)) (w : tlb.Tlbi) :
    tlb.flush slots w ⦃ out => out.val = slots.val.map (left w) ⦄ := by
  unfold tlb.flush tlb.flush_loop
  have fin : ∀ s : Slice (Option tlb.Entry), s.val.length = slots.val.length →
      (∀ j, s.val[j]? = if j < slots.val.length then slots.val[j]?.map (left w) else slots.val[j]?) →
      s.val = slots.val.map (left w) := by
    intro s hl h
    apply List.ext_getElem?
    intro j
    rw [h j, List.getElem?_map]
    split
    · rfl
    · rename_i hj; rw [List.getElem?_eq_none (by omega)]; rfl
  refine loop.spec_decr_nat (fun s : Slice (Option tlb.Entry) × Usize => slots.val.length - s.2.val)
    (fun s => s.1.val.length = slots.val.length ∧ s.2.val ≤ slots.val.length ∧
      ∀ j, s.1.val[j]? = if j < s.2.val then slots.val[j]?.map (left w) else slots.val[j]?) _ _ _ ?_ ?_
  · rintro ⟨s, i⟩ ⟨hl, hi, hj⟩
    simp only at hl hi hj
    simp only [tlb.flush_loop.body]
    have hlen : (Slice.len s).val = s.val.length := Slice.len_val s
    by_cases hc : i < Slice.len s
    · have hc' : i.val < s.val.length := by scalar_tac
      simp only [hc, ite_true]
      obtain ⟨o, ho, hov⟩ := run_ok (Slice.index_usize_spec s i (by scalar_tac))
      obtain ⟨s', hs', hsv⟩ := run_ok (Slice.update_spec s i (left w o) (by scalar_tac))
      obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
      simp only [ho, keep_eq, hs', hi', Aeneas.Std.bind_ok, spec_ok]
      have hsv' : s'.val = s.val.set i.val (left w o) := by rw [hsv]; simp
      have hiv' : i'.val = i.val + 1 := by simpa using hiv
      refine ⟨⟨by rw [hsv']; simpa using hl, by omega, fun j => ?_⟩, by omega⟩
      rw [hsv', List.getElem?_set, hiv']
      by_cases h1 : i.val = j
      · subst h1
        have h2 := hj i.val
        rw [List.getElem?_eq_getElem hc'] at h2
        simp only [Nat.lt_irrefl, ite_false] at h2
        rw [← h2]
        simp [hc', hov]
      · have h3 : (j < i.val + 1) ↔ j < i.val := by omega
        simp only [h1, ite_false, h3]
        exact hj j
    · simp only [hc, ite_false, spec_ok]
      have hie : i.val = slots.val.length := by scalar_tac
      exact fin s hl (by rw [← hie]; exact hj)
  · exact ⟨rfl, by simp, fun j => by simp⟩

theorem hit_eq (o : Option tlb.Entry) (va : U64) (q : U16) :
    ∃ b, tlb.hit o va q = ok b ∧ (b = true ↔ ∃ e, o = some e ∧ Answers e va q) := by
  cases o with
  | none => exact ⟨false, rfl, by simp⟩
  | some e =>
    obtain ⟨b, hb, h⟩ := answers_eq e va q
    exact ⟨b, hb, by simp [h]⟩

/-- `lookup` never panics and ends. It finds an entry that translates `va` under `asid`, and none only
when no slot has one. -/
theorem lookup_spec (slots : Slice (Option tlb.Entry)) (va : U64) (q : U16) :
    tlb.lookup slots va q ⦃ r =>
      (∀ e, r = some e → some e ∈ slots.val ∧ Answers e va q) ∧
      (r = none → ∀ e, some e ∈ slots.val → ¬ Answers e va q) ⦄ := by
  unfold tlb.lookup tlb.lookup_loop
  refine loop.spec_decr_nat (fun i : Usize => slots.val.length - i.val)
    (fun i => i.val ≤ slots.val.length ∧
      ∀ j < i.val, ∀ e, slots.val[j]? = some (some e) → ¬ Answers e va q) _ _ _ ?_ ?_
  · rintro i ⟨hi, hj⟩
    simp only [tlb.lookup_loop.body]
    have hlen : (Slice.len slots).val = slots.val.length := Slice.len_val slots
    by_cases hc : i < Slice.len slots
    · have hc' : i.val < slots.val.length := by scalar_tac
      simp only [hc, ite_true]
      obtain ⟨o, ho, hov⟩ := run_ok (Slice.index_usize_spec slots i (by scalar_tac))
      obtain ⟨b, hb, hh⟩ := hit_eq o va q
      simp only [ho, hb, Aeneas.Std.bind_ok]
      have hat : slots.val[i.val]? = some o := by
        rw [List.getElem?_eq_getElem hc', hov]
      cases b
      · obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
        have hiv' : i'.val = i.val + 1 := by simpa using hiv
        simp only [Bool.false_eq_true, ite_false, hi', Aeneas.Std.bind_ok, spec_ok]
        refine ⟨⟨by omega, fun j hjl e he => ?_⟩, by omega⟩
        by_cases h1 : j < i.val
        · exact hj j h1 e he
        · have : j = i.val := by omega
          subst this
          rw [hat] at he
          intro ha
          have := hh.mpr ⟨e, Option.some.inj he, ha⟩
          cases this
      · simp only [ite_true, spec_ok]
        obtain ⟨e, he, ha⟩ := hh.mp rfl
        subst he
        refine ⟨fun e' h => ?_, fun h => by cases h⟩
        cases h
        exact ⟨List.mem_of_getElem? hat, ha⟩
    · simp only [hc, ite_false, spec_ok]
      refine ⟨fun e h => (by cases h), fun _ e he => ?_⟩
      obtain ⟨j, hjl, hje⟩ := List.getElem_of_mem he
      exact hj j (by scalar_tac) e (by rw [List.getElem?_eq_getElem hjl, hje])
  · exact ⟨by simp, fun j hj => by simp at hj⟩

/-- After an invalidation no lookup, of any address under any PCID, finds an entry it drops. What it
finds was there before, and it misses only when all that translated the address is dropped. -/
theorem flush_lookup (slots : Slice (Option tlb.Entry)) (w : tlb.Tlbi) (va : U64) (q : U16) :
    (do let s ← tlb.flush slots w
        tlb.lookup s va q) ⦃ r =>
      (∀ e, r = some e → ¬ Drops w e ∧ some e ∈ slots.val ∧ Answers e va q) ∧
      (r = none → ∀ e, some e ∈ slots.val → Answers e va q → Drops w e) ⦄ := by
  obtain ⟨s, hs, hsv⟩ := run_ok (flush_spec slots w)
  have mem : ∀ e, some e ∈ s.val ↔ some e ∈ slots.val ∧ ¬ Drops w e := by
    intro e
    rw [hsv, List.mem_map]
    constructor
    · rintro ⟨o, h1, h2⟩
      cases o with
      | none => cases h2
      | some e' =>
        by_cases hd : Drops w e'
        · simp [left, hd] at h2
        · simp only [left, hd, ite_false, Option.some.injEq] at h2
          subst h2; exact ⟨h1, hd⟩
    · rintro ⟨h1, h2⟩
      exact ⟨some e, h1, by simp [left, h2]⟩
  rw [hs, Aeneas.Std.bind_ok]
  refine spec_mono (lookup_spec s va q) ?_
  rintro r ⟨h1, h2⟩
  refine ⟨fun e he => ?_, fun hn e he ha => ?_⟩
  · obtain ⟨h3, h4⟩ := h1 e he
    exact ⟨((mem e).mp h3).2, ((mem e).mp h3).1, h4⟩
  · by_contra hd
    exact h2 hn e ((mem e).mpr ⟨he, hd⟩) ha

/-! ## The batch one vCPU broadcasts to another -/

/-- Some operation in the batch drops the entry. -/
def Batched (b : tlb.Batch) (e : tlb.Entry) : Prop :=
  ∃ i, i < b.len.val ∧ ∃ w, b.items.val[i]? = some w ∧ Drops w e

/-- `push` never panics, whatever the batch holds, and the batch it gives drops what the one it was
given dropped and what the new operation drops. So, however many are pushed, none is lost. -/
theorem push_spec (b : tlb.Batch) (what : tlb.Tlbi) :
    tlb.Batch.push b what ⦃ b' => ∀ e, Batched b e ∨ Drops what e → Batched b' e ⦄ := by
  have len32 : b.items.val.length = 32 := by simp
  obtain ⟨first, hfirst, hfirstv⟩ := run_ok (Array.index_usize_spec b.items 0#usize (by simp))
  obtain ⟨all, hall, hallv⟩ := run_ok (Array.update_spec b.items 0#usize tlb.Tlbi.All (by simp))
  have gone : ∀ e, Batched { items := all, len := 1#usize } e := by
    intro e
    refine ⟨0, by simp, tlb.Tlbi.All, ?_, trivial⟩
    rw [hallv]
    simp [len32]
  have append : ¬ b.len >= tlb.BATCH →
      (do
        let a ← Array.update b.items b.len what
        let i ← b.len + 1#usize
        ok ({ items := a, len := i } : tlb.Batch))
        ⦃ b' => ∀ e, Batched b e ∨ Drops what e → Batched b' e ⦄ := by
    intro hfull
    have hlt : b.len.val < 32 := by unfold tlb.BATCH at hfull; scalar_tac
    obtain ⟨a, ha, hav⟩ := run_ok (Array.update_spec b.items b.len what (by simpa using hlt))
    obtain ⟨n, hn, hnv⟩ := run_ok (Usize.add_spec (x := b.len) (y := 1#usize) (by scalar_tac))
    simp only [ha, hn, Aeneas.Std.bind_ok, spec_ok]
    have hnv' : n.val = b.len.val + 1 := by simpa using hnv
    have hav' : a.val = b.items.val.set b.len.val what := by rw [hav]; simp
    rintro e (⟨i, hi, w, hw, hd⟩ | hd)
    · refine ⟨i, by show i < n.val; omega, w, ?_, hd⟩
      show a.val[i]? = some w
      rw [hav', List.getElem?_set_ne (by omega)]
      exact hw
    · refine ⟨b.len.val, by show b.len.val < n.val; omega, what, ?_, hd⟩
      show a.val[b.len.val]? = some what
      rw [hav', List.getElem?_set_self (by omega)]
  unfold tlb.Batch.push
  by_cases h1 : b.len = 1#usize
  · rw [if_pos h1]
    simp only [hfirst, Aeneas.Std.bind_ok]
    cases hf : first
    case All =>
      simp only [Aeneas.Std.bind_ok, ite_true, spec_ok]
      intro e _
      refine ⟨0, by simp [h1], tlb.Tlbi.All, ?_, trivial⟩
      rw [List.getElem?_eq_getElem (by omega)]
      rw [hf] at hfirstv
      simp [hfirstv, len32]
    all_goals
      simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false]
      cases what
      case All =>
        simp only [Aeneas.Std.bind_ok, ite_true, hall, spec_ok]
        intro e _
        exact gone e
      all_goals
        simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false]
        split
        · simp only [hall, Aeneas.Std.bind_ok, spec_ok]
          intro e _
          exact gone e
        · exact append (by assumption)
  · simp only [h1, ite_false]
    cases what
    case All =>
      simp only [Aeneas.Std.bind_ok, ite_true, hall, spec_ok]
      intro e _
      exact gone e
    all_goals
      simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false]
      split
      · simp only [hall, Aeneas.Std.bind_ok, spec_ok]
        intro e _
        exact gone e
      · exact append (by assumption)

/-! ## The ranges a slow copy of the translations has still to look up -/

theorem SPANS_eq : stale.SPANS = 16#usize := by unfold stale.SPANS; rfl
theorem EVERY_eq : stale.EVERY = 65536#u32 := by unfold stale.EVERY; rfl

/-- The range `q` is inside the range `t`, which is for `q`'s ASID or for every ASID. -/
def Within (q t : stale.Span) : Prop :=
  (t.asid = q.asid ∨ t.asid = 65536#u32) ∧ t.first.val ≤ q.first.val ∧ q.last.val ≤ t.last.val

theorem Within.refl (q : stale.Span) : Within q q := ⟨Or.inl rfl, le_refl _, le_refl _⟩

theorem Within.trans {q t u : stale.Span} (h : Within q t) (h' : Within t u) : Within q u := by
  obtain ⟨ha, hf, hl⟩ := h
  obtain ⟨ha', hf', hl'⟩ := h'
  refine ⟨?_, by omega, by omega⟩
  rcases ha' with e | e
  · rcases ha with e' | e'
    · exact Or.inl (e.trans e')
    · exact Or.inr (e.trans e')
  · exact Or.inr e

/-- One of the first `n` ranges of `a` has `q` inside it. -/
def Covered (a : Array stale.Span 16#usize) (n : Nat) (q : stale.Span) : Prop :=
  ∃ j, j < n ∧ ∃ t, a.val[j]? = some t ∧ Within q t

/-- The set has recorded `q`. -/
def Holds (s : stale.Stale) (q : stale.Span) : Prop :=
  s.all = true ∨ Covered s.spans s.len.val q

/-- `hull` never panics, and its range has both in it. -/
theorem hull_spec (a b : stale.Span) (asid : U32) :
    stale.hull a b asid ⦃ h => h.asid = asid ∧ h.first.val ≤ a.first.val ∧ h.first.val ≤ b.first.val ∧
      a.last.val ≤ h.last.val ∧ b.last.val ≤ h.last.val ⦄ := by
  unfold stale.hull
  by_cases h1 : a.first < b.first <;> by_cases h2 : a.last > b.last <;>
    simp only [h1, h2, ite_true, ite_false, Aeneas.Std.bind_ok, spec_ok] <;>
    refine ⟨trivial, ?_, ?_, ?_, ?_⟩ <;> scalar_tac

/-- `near` never panics: it subtracts only the smaller from the larger. -/
theorem near_ok (a b : stale.Span) : ∃ r, stale.near a b = ok r := by
  have sub : ∀ x y : U64, ¬ x ≤ y → ∃ d, x - y = ok d := by
    intro x y h
    obtain ⟨d, hd, _⟩ := run_ok (U64.sub_spec (x := x) (y := y) (by scalar_tac))
    exact ⟨d, hd⟩
  have second : ∃ r, (if b.first ≤ a.last then ok true
      else do
        let i ← b.first - a.last
        ok (decide (i ≤ stale.GAP))) = ok r := by
    by_cases h : b.first ≤ a.last
    · exact ⟨true, by rw [if_pos h]⟩
    · obtain ⟨d, hd⟩ := sub _ _ h
      exact ⟨_, by rw [if_neg h, hd, Aeneas.Std.bind_ok]⟩
  obtain ⟨r, hr⟩ := second
  unfold stale.near
  by_cases h : a.first ≤ b.last
  · exact ⟨r, by rw [if_pos h]; exact hr⟩
  · obtain ⟨d, hd⟩ := sub _ _ h
    rw [if_neg h, hd, Aeneas.Std.bind_ok]
    by_cases g : d ≤ stale.GAP
    · exact ⟨r, by rw [if_pos g]; exact hr⟩
    · exact ⟨false, by rw [if_neg g]⟩

/-- Widening one range to have `sp` in it too loses nothing. -/
theorem covered_widen (a a' : Array stale.Span 16#usize) (j n : Nat) (sp t h : stale.Span)
    (hset : a'.val = a.val.set j h) (hj : j < n) (hn : n ≤ 16) (ht : a.val[j]? = some t)
    (hth : Within t h) (hsh : Within sp h) :
    ∀ q, Covered a n q ∨ Within q sp → Covered a' n q := by
  have hlen : a.val.length = 16 := by simp
  have at_j : a'.val[j]? = some h := by rw [hset, List.getElem?_set_self (by omega)]
  rintro q (⟨k, hk, u, hu, hq⟩ | hq)
  · by_cases hkj : j = k
    · subst hkj
      rw [ht] at hu
      cases hu
      exact ⟨j, hj, h, at_j, hq.trans hth⟩
    · exact ⟨k, hk, u, by rw [hset, List.getElem?_set_ne hkj]; exact hu, hq⟩
  · exact ⟨j, hj, h, at_j, hq.trans hsh⟩

/-- `add` never panics or runs on, whatever the set holds. A set of at most 16 ranges, as all that
`new`, `add`, `push` and `merge` make are, stays one, and holds afterwards what it held before and
the new range. -/
theorem add_spec (s : stale.Stale) (sp : stale.Span) (hs : s.len.val ≤ 16) :
    stale.Stale.add s sp ⦃ s' => s'.len.val ≤ 16 ∧ ∀ q, Holds s q ∨ Within q sp → Holds s' q ⦄ := by
  unfold stale.Stale.add
  cases hall : s.all
  case true =>
    simp only [ite_true, spec_ok]
    exact ⟨hs, fun q _ => Or.inl hall⟩
  simp only [Bool.false_eq_true, ite_false]
  have hclamp : (if s.len < stale.SPANS then ok s.len else ok stale.SPANS) = ok s.len := by
    rw [SPANS_eq]
    split
    · rfl
    · congr 1; scalar_tac
  rw [hclamp, Aeneas.Std.bind_ok]
  have loop_spec : stale.Stale.add_loop s.spans s.len sp s.len stale.SPANS 0#usize
      ⦃ r => r.2.val ≤ 16 ∧ ∀ q, Covered s.spans s.len.val q ∨ Within q sp → Covered r.1 r.2.val q ⦄ := by
    unfold stale.Stale.add_loop
    refine loop.spec_decr_nat (fun p : Usize × Usize => s.len.val - p.2.val)
      (fun p => p.2.val ≤ s.len.val ∧
        (p.1.val = 16 ∨ (p.1.val < p.2.val ∧ ∃ t, s.spans.val[p.1.val]? = some t ∧ t.asid = sp.asid)))
      _ _ _ ?_ ?_
    · rintro ⟨same, i⟩ ⟨hi, hsame⟩
      simp only at hi hsame
      simp only [stale.Stale.add_loop.body]
      have len16 : s.spans.val.length = 16 := by simp
      by_cases hc : i < s.len
      · have hc' : i.val < s.len.val := by scalar_tac
        simp only [hc, ite_true]
        obtain ⟨held, hheld, hheldv⟩ := run_ok (Array.index_usize_spec s.spans i (by scalar_tac))
        have hat : s.spans.val[i.val]? = some held := by
          rw [List.getElem?_eq_getElem (by omega), hheldv]
        obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
        have hiv' : i'.val = i.val + 1 := by simpa using hiv
        simp only [hheld, Aeneas.Std.bind_ok]
        by_cases ha : held.asid = sp.asid
        · simp only [ha, ite_true]
          obtain ⟨b, hb⟩ := near_ok held sp
          rw [hb, Aeneas.Std.bind_ok]
          cases b
          · simp only [Bool.false_eq_true, ite_false, hi', Aeneas.Std.bind_ok, spec_ok]
            exact ⟨⟨by omega, Or.inr ⟨by omega, held, hat, ha⟩⟩, by omega⟩
          · obtain ⟨h, hh, hha, hf1, hf2, hl1, hl2⟩ := run_ok (hull_spec held sp sp.asid)
            obtain ⟨a1, ha1, ha1v⟩ := run_ok (Array.update_spec s.spans i h (by scalar_tac))
            simp only [ite_true, hh, ha1, Aeneas.Std.bind_ok, spec_ok]
            refine ⟨hs, covered_widen s.spans a1 i.val s.len.val sp held h (by rw [ha1v]; simp) hc' hs hat
              ⟨Or.inl (hha.trans ha.symm), hf1, hl1⟩ ⟨Or.inl hha, hf2, hl2⟩⟩
        · simp only [ha, ite_false, hi', Aeneas.Std.bind_ok, spec_ok]
          refine ⟨⟨by omega, ?_⟩, by omega⟩
          rcases hsame with h | ⟨h, t⟩
          · exact Or.inl h
          · exact Or.inr ⟨by omega, t⟩
      · simp only [hc, ite_false]
        have hie : i.val = s.len.val := by scalar_tac
        by_cases hroom : s.len < stale.SPANS
        · have hlt : s.len.val < 16 := by rw [SPANS_eq] at hroom; scalar_tac
          obtain ⟨a1, ha1, ha1v⟩ := run_ok (Array.update_spec s.spans s.len sp (by scalar_tac))
          obtain ⟨n, hn, hnv⟩ := run_ok (Usize.add_spec (x := s.len) (y := 1#usize) (by scalar_tac))
          have hnv' : n.val = s.len.val + 1 := by simpa using hnv
          have ha1' : a1.val = s.spans.val.set s.len.val sp := by rw [ha1v]; simp
          simp only [hroom, ite_true, ha1, hn, Aeneas.Std.bind_ok, spec_ok]
          refine ⟨by omega, ?_⟩
          rintro q (⟨k, hk, u, hu, hq⟩ | hq)
          · exact ⟨k, by omega, u, by rw [ha1', List.getElem?_set_ne (by omega)]; exact hu, hq⟩
          · exact ⟨s.len.val, by omega, sp, by rw [ha1', List.getElem?_set_self (by omega)], hq⟩
        · have hfull : s.len.val = 16 := by rw [SPANS_eq] at hroom; scalar_tac
          simp only [hroom, ite_false]
          by_cases hm : same < stale.SPANS
          · have hm' : same.val < 16 := by rw [SPANS_eq] at hm; scalar_tac
            obtain ⟨hlt, t, ht, hta⟩ := hsame.resolve_left (by omega)
            obtain ⟨t', ht', htv⟩ := run_ok (Array.index_usize_spec s.spans same (by scalar_tac))
            have : t' = t := by
              rw [List.getElem?_eq_getElem (by omega), ← htv] at ht
              exact Option.some.inj ht
            subst this
            obtain ⟨h, hh, hha, hf1, hf2, hl1, hl2⟩ := run_ok (hull_spec t' sp sp.asid)
            obtain ⟨a1, ha1, ha1v⟩ := run_ok (Array.update_spec s.spans same h (by scalar_tac))
            simp only [hm, ite_true, ht', hh, ha1, Aeneas.Std.bind_ok, spec_ok]
            exact ⟨hs, covered_widen s.spans a1 same.val s.len.val sp t' h (by rw [ha1v]; simp) (by omega) hs ht
              ⟨Or.inl (hha.trans hta.symm), hf1, hl1⟩ ⟨Or.inl hha, hf2, hl2⟩⟩
          · obtain ⟨t, ht, htv⟩ := run_ok (Array.index_usize_spec s.spans 0#usize (by simp))
            have hat : s.spans.val[0]? = some t := by
              rw [List.getElem?_eq_getElem (by omega), htv]
              simp
            obtain ⟨h, hh, hha, hf1, hf2, hl1, hl2⟩ := run_ok (hull_spec t sp stale.EVERY)
            obtain ⟨a1, ha1, ha1v⟩ := run_ok (Array.update_spec s.spans 0#usize h (by simp))
            simp only [hm, ite_false, ht, hh, ha1, Aeneas.Std.bind_ok, spec_ok]
            rw [EVERY_eq] at hha
            exact ⟨hs, covered_widen s.spans a1 0 s.len.val sp t h (by rw [ha1v]; simp) (by omega) hs hat
              ⟨Or.inr hha, hf1, hl1⟩ ⟨Or.inr hha, hf2, hl2⟩⟩
    · exact ⟨by simp, Or.inl (by rw [SPANS_eq]; rfl)⟩
  obtain ⟨⟨a, n⟩, hr, hn, hc⟩ := run_ok loop_spec
  rw [hr, Aeneas.Std.bind_ok]
  refine (spec_ok _).mpr ⟨hn, fun q hq => Or.inr (hc q ?_)⟩
  rcases hq with (h | h) | h
  · rw [hall] at h; cases h
  · exact Or.inl h
  · exact Or.inr h

/-- `is_empty` is true only of a set with no range and not everything. -/
theorem is_empty_spec (s : stale.Stale) :
    stale.Stale.is_empty s ⦃ r => r = true ↔ s.all = false ∧ s.len.val = 0 ⦄ := by
  unfold stale.Stale.is_empty
  cases h : s.all
  · simp only [Bool.false_eq_true, ite_false, spec_ok, decide_eq_true_eq, true_and]
    constructor
    · intro e; rw [e]; rfl
    · intro e; scalar_tac
  · simp

/-- What an operation names that a copy of EL0's pages has to look up: nothing of the upper half. -/
def Named (w : tlb.Tlbi) (q : stale.Span) : Prop :=
  match w with
  | .All => True
  | .Asid a => Within q { asid := UScalar.cast .U32 a, first := 0#u64, last := tlb.COMPARED }
  | .Address va a =>
    bit va 55 = false ∧ Within q { asid := UScalar.cast .U32 a, first := va &&& tlb.COMPARED, last := va &&& tlb.COMPARED }
  | .EveryAsid va =>
    bit va 55 = false ∧ Within q { asid := 65536#u32, first := va &&& tlb.COMPARED, last := va &&& tlb.COMPARED }

theorem add_address_spec (s : stale.Stale) (asid : U32) (va : U64) (hs : s.len.val ≤ 16) :
    stale.Stale.add_address s asid va ⦃ s' => s'.len.val ≤ 16 ∧ ∀ q,
      Holds s q ∨ (bit va 55 = false ∧ Within q { asid := asid, first := va &&& tlb.COMPARED, last := va &&& tlb.COMPARED }) →
        Holds s' q ⦄ := by
  unfold stale.Stale.add_address
  obtain ⟨m, hm, hmv⟩ : ∃ m : U64, 1#u64 <<< 55#i32 = ok m ∧ m.val = 2 ^ 55 := by
    refine ⟨_, rfl, ?_⟩
    rfl
  have test : (va &&& m) = 0#u64 ↔ bit va 55 = false := by
    have one : ∀ i, bit m i = true ↔ i = 55 := by
      intro i
      rw [bit_val, hmv, Nat.testBit_two_pow]
      simp [eq_comm]
    rw [and_zero]
    constructor
    · intro h; exact h 55 (by omega) ((one 55).mpr rfl)
    · intro h i _ hi; rw [(one i).mp hi]; exact h
  simp only [hm, Aeneas.Std.bind_ok, lift]
  by_cases h : (va &&& m) = 0#u64
  · rw [if_pos h]
    refine spec_mono (add_spec s _ hs) ?_
    rintro s' ⟨hn, hc⟩
    refine ⟨hn, fun q hq => hc q ?_⟩
    rcases hq with hq | ⟨_, hq⟩
    · exact Or.inl hq
    · exact Or.inr hq
  · rw [if_neg h, spec_ok]
    refine ⟨hs, fun q hq => ?_⟩
    rcases hq with hq | ⟨hb, _⟩
    · exact hq
    · exact absurd (test.mpr hb) h

/-- `push` never panics. The set holds afterwards all it held before and all the operation names,
however many are pushed: a full set makes ranges wider and loses none. -/
theorem stale_push_spec (s : stale.Stale) (what : tlb.Tlbi) (hs : s.len.val ≤ 16) :
    stale.Stale.push s what ⦃ s' => s'.len.val ≤ 16 ∧ ∀ q, Holds s q ∨ Named what q → Holds s' q ⦄ := by
  unfold stale.Stale.push
  cases what with
  | All =>
    simp only [spec_ok]
    exact ⟨by simp, fun q _ => Or.inl rfl⟩
  | Asid a =>
    simp only [lift, Aeneas.Std.bind_ok]
    exact add_spec s _ hs
  | Address va a =>
    simp only [lift, Aeneas.Std.bind_ok]
    exact add_address_spec s _ va hs
  | EveryAsid va =>
    refine spec_mono (add_address_spec s _ va hs) ?_
    rintro s' ⟨hn, hc⟩
    rw [EVERY_eq] at hc
    exact ⟨hn, hc⟩

/-- `merge` never panics, and the set holds afterwards all that either held. -/
theorem merge_spec (s o : stale.Stale) (hs : s.len.val ≤ 16) (ho : o.len.val ≤ 16) :
    stale.Stale.merge s o ⦃ s' => s'.len.val ≤ 16 ∧ ∀ q, Holds s q ∨ Holds o q → Holds s' q ⦄ := by
  unfold stale.Stale.merge
  cases hall : o.all
  case true =>
    simp only [ite_true]
    refine spec_mono (stale_push_spec s .All hs) ?_
    rintro s' ⟨hn, hc⟩
    exact ⟨hn, fun q _ => hc q (Or.inr trivial)⟩
  simp only [Bool.false_eq_true, ite_false]
  unfold stale.Stale.merge_loop
  have len16 : o.spans.val.length = 16 := by simp
  have done_ : ∀ (x : stale.Stale) (i : Nat), i = o.len.val → x.len.val ≤ 16 →
      (∀ q, Holds s q ∨ Covered o.spans i q → Holds x q) →
      x.len.val ≤ 16 ∧ ∀ q, Holds s q ∨ Holds o q → Holds x q := by
    intro x i hi hx hc
    refine ⟨hx, fun q hq => hc q ?_⟩
    rcases hq with hq | hq | hq
    · exact Or.inl hq
    · rw [hall] at hq; cases hq
    · exact Or.inr (hi ▸ hq)
  refine loop.spec_decr_nat (fun p : stale.Stale × Usize => o.len.val - p.2.val)
    (fun p => p.2.val ≤ o.len.val ∧ p.1.len.val ≤ 16 ∧ ∀ q, Holds s q ∨ Covered o.spans p.2.val q → Holds p.1 q)
    _ _ _ ?_ ?_
  · rintro ⟨x, i⟩ ⟨hi, hx, hc⟩
    simp only at hi hx hc
    simp only [stale.Stale.merge_loop.body]
    by_cases h1 : i < o.len
    · have h1' : i.val < o.len.val := by scalar_tac
      have h2 : i < stale.SPANS := by rw [SPANS_eq]; scalar_tac
      simp only [h1, h2, ite_true]
      obtain ⟨t, ht, htv⟩ := run_ok (Array.index_usize_spec o.spans i (by scalar_tac))
      have hat : o.spans.val[i.val]? = some t := by
        rw [List.getElem?_eq_getElem (by omega), htv]
      obtain ⟨x', hx', hn, hc'⟩ := run_ok (add_spec x t hx)
      obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
      have hiv' : i'.val = i.val + 1 := by simpa using hiv
      simp only [ht, hx', hi', Aeneas.Std.bind_ok, spec_ok]
      refine ⟨⟨by omega, hn, fun q hq => hc' q ?_⟩, by omega⟩
      rcases hq with hq | ⟨j, hj, u, hu, hw⟩
      · exact Or.inl (hc q (Or.inl hq))
      · by_cases hji : j < i.val
        · exact Or.inl (hc q (Or.inr ⟨j, hji, u, hu, hw⟩))
        · have : j = i.val := by omega
          subst this
          rw [hat] at hu
          cases hu
          exact Or.inr hw
    · simp only [h1, ite_false, spec_ok]
      exact done_ x i.val (by scalar_tac) hx hc
  · refine ⟨by simp, hs, fun q hq => ?_⟩
    rcases hq with hq | ⟨j, hj, _⟩
    · exact hq
    · simp at hj

/-- `concerns` never panics: a range is of interest to its own ASID, to every ASID when it is for
every ASID, and to any space with global pages. -/
theorem concerns_spec (sp : stale.Span) (asid : U16) (global : Bool) :
    stale.concerns sp asid global ⦃ r => r = true ↔ global = true ∨ sp.asid = 65536#u32 ∨ sp.asid.val = asid.val ⦄ := by
  unfold stale.concerns
  cases global
  · by_cases h : sp.asid = stale.EVERY
    · simp only [Bool.false_eq_true, ite_false, h, ite_true, spec_ok]
      simp [EVERY_eq]
    · simp only [Bool.false_eq_true, ite_false, h, lift, Aeneas.Std.bind_ok, spec_ok, decide_eq_true_eq, false_or]
      rw [EVERY_eq] at h
      simp only [h, false_or]
      have c : (UScalar.cast .U32 asid).val = asid.val := by
        simp only [UScalar.cast_val_eq]
        exact Nat.mod_eq_of_lt (by have := asid.hBounds; scalar_tac)
      constructor
      · intro e; rw [e, c]
      · intro e
        apply UScalar.eq_of_val_eq
        rw [e, c]
  · simp

end simee.a64walk
