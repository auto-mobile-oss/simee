/-
Proofs about `crates/emu-x86walk`, a software x86-64 CPU's page walk and TLB invalidation
(docs/verification.md). `Simee/X86walk/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale.

The guest writes the tables and the registers, so no theorem assumes anything of them. A theorem of
the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows and ends, and `P` holds of what it
returns. "SDM" is Intel's volume 3A, 325384-093.
-/
import Aeneas
import Simee.X86walk.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.x86walk

/-! ## What the manual says

The definitions of this section are read from the SDM, in numbers and bits, without the crate's
masks and shifts. The theorems below compare the crate with them. -/

/-- Bit `i` of a table entry or an address. -/
def bit (e : U64) (i : Nat) : Bool := e.bv.getLsbD i

/-- SDM 5.5.4: which of a table's 512 entries translates `va` at `level` (1 is the page table). -/
def index (va level : Nat) : Nat := va / 2 ^ (12 + 9 * (level - 1)) % 512

/-- SDM 5.5.4: "bits 51:12 are from" the entry. -/
def tableOf (e : U64) : Nat := e.val % 2 ^ 52 / 2 ^ 12 * 2 ^ 12

/-- SDM 5.5.4: a page of `2 ^ k` bytes takes bits 51:k from its entry. -/
def frameOf (e : U64) (k : Nat) : Nat := e.val % 2 ^ 52 / 2 ^ k * 2 ^ k

/-- A page offset's width. -/
def width : Size → Nat
  | .Small => 12
  | .Large => 21
  | .Huge => 30

/-- SDM 5.5.4: the page a present entry at `level` maps, if it doesn't reference a table. -/
def sizeAt (level : Nat) (e : U64) : Option Size :=
  if level = 1 then some .Small
  else if bit e 7 then (if level = 2 then some .Large else some .Huge)
  else none

/-- SDM 5.5.4, "The following bits in a paging-structure entry are reserved". -/
def Reserved (p : Paging) (level : Nat) (e : U64) : Prop :=
  (∃ i, p.cpu.physical_bits.val ≤ i ∧ 12 ≤ i ∧ i < 52 ∧ bit e i = true) ∨
  (p.no_execute = false ∧ bit e 63 = true) ∨
  (4 ≤ level ∧ bit e 7 = true) ∨
  (level = 3 ∧ p.cpu.huge_pages = false ∧ bit e 7 = true) ∨
  (level = 3 ∧ bit e 7 = true ∧ ∃ i, 13 ≤ i ∧ i < 30 ∧ bit e i = true) ∨
  (level = 2 ∧ bit e 7 = true ∧ ∃ i, 13 ≤ i ∧ i < 21 ∧ bit e i = true)

/-- SDM 5.6.1: the accesses the rights of a translation permit, in the manual's order: `w` is R/W set
in every entry, `u` U/S set in every entry (a user-mode address), `x` XD set in any. -/
def Permitted (p : Paging) (w u x : Bool) (a : Access) : Prop :=
  match a.by, a.kind with
  | .User, .Read => u = true
  | .User, .Write => u = true ∧ w = true
  | .User, .Fetch => u = true ∧ (p.no_execute = false ∨ x = false)
  | .Supervisor, .Read => u = false ∨ p.smap = false ∨ p.alignment_check = true
  | .Supervisor, .Write =>
    (u = false ∨ p.smap = false ∨ p.alignment_check = true) ∧ (p.write_protect = false ∨ w = true)
  | .Implicit, .Read => u = false ∨ p.smap = false
  | .Implicit, .Write => (u = false ∨ p.smap = false) ∧ (p.write_protect = false ∨ w = true)
  | _, .Fetch => (u = false ∨ p.smep = false) ∧ (p.no_execute = false ∨ x = false)

def writes (a : Access) : Bool := match a.kind with | .Write => true | _ => false
def fetches (a : Access) : Bool := match a.kind with | .Fetch => true | _ => false
def byUser (a : Access) : Bool := match a.by with | .User => true | _ => false

/-- SDM 5.7: the error code of a page fault, whose bits 0 and 3 are `present` and `reserved`. -/
def code (p : Paging) (a : Access) (present reserved : Bool) : Nat :=
  present.toNat + 2 * (writes a).toNat + 4 * (byUser a).toNat + 8 * reserved.toNat +
    16 * (fetches a && (p.smep || p.no_execute)).toNat

/-- Guest memory by address, `none` where there is none. -/
abbrev Ram := Nat → Option U64

/-- A page as the tables state it. -/
structure Found where
  frame : Nat
  size : Size
  writable : Bool
  user : Bool
  no_execute : Bool
  global : Bool
  dirty : Bool

/-- Where the tables lead. -/
inductive Verdict where
  | noMemory (address : Nat)
  | notPresent
  | reserved
  | page (f : Found)

open Classical in
/-- SDM 5.5.4 and 5.6.1: where the tables in `m` lead for `va` from the `level` table at `table`,
`w`, `u` and `x` being the AND of the R/W bits, the AND of the U/S bits and the OR of the XD bits so
far. -/
noncomputable def tables (m : Ram) (p : Paging) (va : Nat) : Nat → Nat → Bool → Bool → Bool → Verdict
  | 0, _, _, _, _ => .notPresent
  | n + 1, table, w, u, x =>
    match m (table + 8 * index va (n + 1)) with
    | none => .noMemory (table + 8 * index va (n + 1))
    | some e =>
      if bit e 0 = false then .notPresent
      else if Reserved p (n + 1) e then .reserved
      else match sizeAt (n + 1) e with
        | none => tables m p va n (tableOf e) (w && bit e 1) (u && bit e 2) (x || bit e 63)
        | some size =>
          .page { frame := frameOf e (width size), size, writable := w && bit e 1
                  user := u && bit e 2, no_execute := x || bit e 63
                  global := p.global_pages && bit e 8, dirty := bit e 6 }

open Classical in
/-- The addresses of the entries used on the way: present, with no reserved bit (SDM 5.5.4). -/
noncomputable def used (m : Ram) (p : Paging) (va : Nat) : Nat → Nat → List Nat
  | 0, _ => []
  | n + 1, table =>
    match m (table + 8 * index va (n + 1)) with
    | none => []
    | some e =>
      if bit e 0 = false then []
      else if Reserved p (n + 1) e then []
      else match sizeAt (n + 1) e with
        | none => (table + 8 * index va (n + 1)) :: used m p va n (tableOf e)
        | some _ => [table + 8 * index va (n + 1)]

/-- SDM 4.5: the untranslated bits repeat the highest translated one. -/
def Canonical (va : U64) (la57 : Bool) : Prop :=
  let top := if la57 then 56 else 47
  ∀ i, top ≤ i → i < 64 → bit va i = bit va top

/-- What a walk answers for `v`: the page if the access is permitted, or the fault. -/
def Ends (p : Paging) (a : Access) : Verdict → Outcome → Prop
  | .noMemory address, o => ∃ x, o = .NoMemory x ∧ x.val = address
  | .notPresent, o => ∃ c, o = .Fault c ∧ c.val = code p a false false
  | .reserved, o => ∃ c, o = .Fault c ∧ c.val = code p a true true
  | .page f, o =>
    (Permitted p f.writable f.user f.no_execute a ∧ ∃ g, o = .Mapped g ∧ g.frame.val = f.frame ∧
      g.size = f.size ∧ g.writable = f.writable ∧ g.user = f.user ∧ g.no_execute = f.no_execute ∧
      g.global = f.global ∧ g.dirty = (f.dirty || writes a)) ∨
    (¬ Permitted p f.writable f.user f.no_execute a ∧
      ∃ c, o = .Fault c ∧ c.val = code p a true false)

/-! ## Bits -/

theorem run_ok {α : Type} {x : Result α} {P : α → Prop} (h : x ⦃ P ⦄) : ∃ y, x = ok y ∧ P y := by
  cases x with
  | ret r => exact ⟨r, rfl, by simpa using h⟩
  | vis i k => simp at h
  | div => simp at h

@[simp] theorem present_eq : PRESENT = ok 1#u64 := by unfold PRESENT; rfl
@[simp] theorem writable_eq : WRITABLE = ok 2#u64 := by unfold WRITABLE; rfl
@[simp] theorem user_eq : USER = ok 4#u64 := by unfold USER; rfl
@[simp] theorem accessed_eq : ACCESSED = ok 32#u64 := by unfold ACCESSED; rfl
@[simp] theorem dirty_eq : DIRTY = ok 64#u64 := by unfold DIRTY; rfl
@[simp] theorem page_size_eq : PAGE_SIZE = ok 128#u64 := by unfold PAGE_SIZE; rfl
@[simp] theorem global_eq : GLOBAL = ok 256#u64 := by unfold GLOBAL; rfl
@[simp] theorem no_execute_eq : NO_EXECUTE = ok 9223372036854775808#u64 := by unfold NO_EXECUTE; rfl
@[simp] theorem fault_present_eq : FAULT_PRESENT = ok 1#u32 := by unfold FAULT_PRESENT; rfl
@[simp] theorem fault_write_eq : FAULT_WRITE = ok 2#u32 := by unfold FAULT_WRITE; rfl
@[simp] theorem fault_user_eq : FAULT_USER = ok 4#u32 := by unfold FAULT_USER; rfl
@[simp] theorem fault_reserved_eq : FAULT_RESERVED = ok 8#u32 := by unfold FAULT_RESERVED; rfl
@[simp] theorem fault_fetch_eq : FAULT_FETCH = ok 16#u32 := by unfold FAULT_FETCH; rfl
@[simp] theorem cr0_wp_eq : CR0_WP = ok 65536#u64 := by unfold CR0_WP; rfl
@[simp] theorem cr0_pg_eq : CR0_PG = ok 2147483648#u64 := by unfold CR0_PG; rfl
@[simp] theorem cr4_pse_eq : CR4_PSE = ok 16#u64 := by unfold CR4_PSE; rfl
@[simp] theorem cr4_pae_eq : CR4_PAE = ok 32#u64 := by unfold CR4_PAE; rfl
@[simp] theorem cr4_pge_eq : CR4_PGE = ok 128#u64 := by unfold CR4_PGE; rfl
@[simp] theorem cr4_la57_eq : CR4_LA57 = ok 4096#u64 := by unfold CR4_LA57; rfl
@[simp] theorem cr4_pcide_eq : CR4_PCIDE = ok 131072#u64 := by unfold CR4_PCIDE; rfl
@[simp] theorem cr4_smep_eq : CR4_SMEP = ok 1048576#u64 := by unfold CR4_SMEP; rfl
@[simp] theorem cr4_smap_eq : CR4_SMAP = ok 2097152#u64 := by unfold CR4_SMAP; rfl
@[simp] theorem cr4_pke_eq : CR4_PKE = ok 4194304#u64 := by unfold CR4_PKE; rfl
@[simp] theorem efer_nxe_eq : EFER_NXE = ok 2048#u64 := by unfold EFER_NXE; rfl
@[simp] theorem rflags_ac_eq : RFLAGS_AC = ok 262144#u64 := by unfold RFLAGS_AC; rfl
theorem address_eq : ADDRESS = 4503599627366400#u64 := by unfold ADDRESS; rfl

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

/-- A test of a run of bits. -/
theorem test_run (e m : U64) (lo hi : Nat) (hh : hi ≤ 64)
    (hm : ∀ i < 64, bit m i = decide (lo ≤ i ∧ i < hi)) :
    ((e &&& m) != 0#u64) = true ↔ ∃ i, lo ≤ i ∧ i < hi ∧ bit e i = true := by
  have h := and_zero e m
  constructor
  · intro h1
    have h2 : ¬ (e &&& m) = 0#u64 := by simpa using h1
    rw [h] at h2
    push Not at h2
    obtain ⟨i, hi, h3, h4⟩ := h2
    rw [hm i hi] at h3
    simp at h3
    exact ⟨i, h3.1, h3.2, by simpa using h4⟩
  · rintro ⟨i, h1, h2, h3⟩
    have : ¬ (e &&& m) = 0#u64 := fun h0 => by
      have := h.mp h0 i (by omega) (by rw [hm i (by omega)]; simp [h1, h2])
      rw [h3] at this; cases this
    simpa using this

theorem run_div (x n k i : Nat) :
    (x % 2 ^ n / 2 ^ k * 2 ^ k).testBit i = (decide (k ≤ i) && decide (i < n) && x.testBit i) := by
  rw [Nat.testBit_mul_two_pow, Nat.testBit_div_two_pow, Nat.testBit_mod_two_pow]
  by_cases h : k ≤ i
  · simp [h, Nat.sub_add_cancel h]
  · simp [h]

theorem address_bit (i : Nat) (h : i < 64) : bit ADDRESS i = decide (12 ≤ i ∧ i < 52) := by
  rw [address_eq]; revert i; decide

theorem and_address (e : U64) : (e &&& ADDRESS).val = tableOf e := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [tableOf, run_div, ← bit_val, ← bit_val, bit_and]
  by_cases h : i < 64
  · rw [address_bit i h]
    by_cases h1 : 12 ≤ i <;> by_cases h2 : i < 52 <;> simp [h1, h2]
  · simp [bit_ge e i (by omega)]

/-- An offset mask's bits. -/
theorem offset_spec (z : Size) :
    ∃ k, offset_mask z = ok k ∧ k.val = 2 ^ width z - 1 ∧ ∀ i < 64, bit k i = decide (i < width z) := by
  cases z
  · exact ⟨_, rfl, rfl, by decide⟩
  · exact ⟨_, rfl, rfl, by decide⟩
  · exact ⟨_, rfl, rfl, by decide⟩

theorem width_bounds (z : Size) : 12 ≤ width z ∧ width z ≤ 30 := by cases z <;> decide

theorem and_frame (e k : U64) (z : Size) (hk : ∀ i < 64, bit k i = decide (i < width z)) :
    (e &&& ADDRESS &&& ~~~k).val = frameOf e (width z) := by
  have hw := width_bounds z
  apply Nat.eq_of_testBit_eq
  intro i
  rw [frameOf, run_div, ← bit_val, ← bit_val, bit_and, bit_and]
  by_cases h : i < 64
  · rw [address_bit i h, bit_not _ _ h, hk i h]
    have hx : decide (i < width z) = !decide (width z ≤ i) := by
      by_cases h1 : width z ≤ i
      · simp [h1]
      · simp [h1, Nat.lt_of_not_le h1]
    rw [hx]
    by_cases h1 : width z ≤ i
    · have : 12 ≤ i := by omega
      by_cases h2 : i < 52 <;> simp [h1, h2, this]
    · simp [h1]
  · simp [bit_ge e i (by omega)]

/-! ## Entries -/

/-- `address_beyond` never panics: bits 51:M. -/
theorem address_beyond_spec (n : U8) :
    ∃ r, address_beyond n = ok r ∧ ∀ i < 64, bit r i = decide (n.val ≤ i ∧ 12 ≤ i ∧ i < 52) := by
  unfold address_beyond
  by_cases hn : n.val < 52
  · have h1 : ¬ n ≥ 52#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ : ∃ r : U64, (1#u64 <<< n : Result U64) = ok r ∧ r.val = 2 ^ n.val := by
      have h := run_ok (U64.ShiftLeft_spec 1#u64 n (by scalar_tac))
      obtain ⟨r, h1, h2, -⟩ := h
      refine ⟨r, h1, ?_⟩
      rw [h2]
      have : 2 ^ n.val < 2 ^ 64 := Nat.pow_lt_pow_right (by decide) (by omega)
      simp [Nat.shiftLeft_eq, U64.size, U64.numBits]
      omega
    obtain ⟨q, hq, hw⟩ : ∃ q : U64, (r - 1#u64 : Result U64) = ok q ∧ q.val = 2 ^ n.val - 1 := by
      have : 0 < 2 ^ n.val := Nat.two_pow_pos _
      obtain ⟨q, h1, h2, -⟩ := run_ok (U64.sub_spec (x := r) (y := 1#u64) (by scalar_tac))
      exact ⟨q, h1, by simp at h2; omega⟩
    refine ⟨ADDRESS &&& ~~~q, by simp [h1, hr, hq, lift], fun i hi => ?_⟩
    have hb : bit q i = decide (i < n.val) := by rw [bit_val, hw, Nat.testBit_two_pow_sub_one]
    rw [bit_and, address_bit i hi, bit_not _ _ hi, hb]
    by_cases a : 12 ≤ i <;> by_cases b : i < 52 <;> by_cases c : i < n.val <;> simp [a, b, c]; omega
  · have h1 : n ≥ 52#u8 := by scalar_tac
    refine ⟨0#u64, by simp [h1], fun i hi => ?_⟩
    have : ¬ (n.val ≤ i ∧ 12 ≤ i ∧ i < 52) := by omega
    simp [bit, this]

theorem maps_eq (l : U8) (e : U64) (h1 : 1 ≤ l.val) : maps l e = ok (sizeAt l.val e) := by
  unfold maps sizeAt
  have hb := test_eq e 128#u64 7 (by decide) (by decide)
  by_cases a : l.val = 1
  · have : l ≤ 1#u8 := by scalar_tac
    simp [this, a]
  · have h2 : ¬ l ≤ 1#u8 := by scalar_tac
    have h3 : (l = 2#u8) ↔ l.val = 2 := by constructor <;> intro h <;> scalar_tac
    simp only [h2, a, ite_false, page_size_eq, lift, Aeneas.Std.bind_ok, hb, h3]
    cases bit e 7 <;> simp
    split <;> rfl

set_option linter.unusedSimpArgs false in
set_option maxHeartbeats 4000000 in
theorem sets_reserved_eq (p : Paging) (l : U8) (e : U64) (h1 : 1 ≤ l.val) (h5 : l.val ≤ 5) :
    ∃ b, sets_reserved p l e = ok b ∧ (b = true ↔ Reserved p l.val e) := by
  obtain ⟨r, hr, hb⟩ := address_beyond_spec p.cpu.physical_bits
  have ha : ((e &&& r) != 0#u64) = true ↔
      ∃ i, p.cpu.physical_bits.val ≤ i ∧ 12 ≤ i ∧ i < 52 ∧ bit e i = true := by
    have h := test_run e r (max p.cpu.physical_bits.val 12) 52 (by decide) (fun i hi => by
      rw [hb i hi]; simp only [decide_eq_decide]; omega)
    rw [h]
    constructor <;> rintro ⟨i, h⟩ <;> refine ⟨i, ?_⟩ <;> simp only [Nat.max_le] at * <;> tauto
  have hx := test_ne e 9223372036854775808#u64 63 (by decide) (by decide)
  have h2m := test_run e 2088960#u64 13 21 (by decide) (by decide)
  have h1g := test_run e 1073733632#u64 13 30 (by decide) (by decide)
  have hl : (l > 3#u8) ↔ 4 ≤ l.val := by constructor <;> intro h <;> scalar_tac
  unfold sets_reserved Reserved
  rw [← ha]
  simp only [hr, lift, Aeneas.Std.bind_ok, no_execute_eq, hx, maps_eq l e h1, hl]
  by_cases c1 : ((e &&& r) != 0#u64) = true
  · simp only [c1, ite_true]; exact ⟨true, rfl, by simp⟩
  simp only [c1]
  have cases5 : l.val = 1 ∨ l.val = 2 ∨ l.val = 3 ∨ 4 ≤ l.val := by omega
  unfold sizeAt
  cases hn : p.no_execute <;> cases h63 : bit e 63 <;> cases h7 : bit e 7 <;>
    cases hg : p.cpu.huge_pages <;> rcases cases5 with h | h | h | h <;>
    simp only [h, h2m, h1g, ite_true, ite_false, Bool.false_eq_true] <;>
    (try have h4 : l.val ≠ 1 := by omega) <;> (try have h6 : l.val ≠ 2 := by omega) <;>
    simp_all

/-- `step` never panics for an entry at levels 1 to 5, and follows it as SDM 5.5.4 says. -/
theorem step_spec (p : Paging) (c : Cursor) (e : U64) (h1 : 1 ≤ c.level.val) (h5 : c.level.val ≤ 5) :
    step p c e ⦃ s => match s with
      | .NotPresent => bit e 0 = false
      | .Reserved => bit e 0 = true ∧ Reserved p c.level.val e
      | .Table n => bit e 0 = true ∧ ¬ Reserved p c.level.val e ∧ sizeAt c.level.val e = none ∧
          n.table.val = tableOf e ∧ n.level.val + 1 = c.level.val ∧ 1 ≤ n.level.val ∧
          n.writable = (c.writable && bit e 1) ∧ n.user = (c.user && bit e 2) ∧
          n.no_execute = (c.no_execute || bit e 63)
      | .Page g => bit e 0 = true ∧ ¬ Reserved p c.level.val e ∧
          sizeAt c.level.val e = some g.size ∧ g.frame.val = frameOf e (width g.size) ∧
          g.writable = (c.writable && bit e 1) ∧ g.user = (c.user && bit e 2) ∧
          g.no_execute = (c.no_execute || bit e 63) ∧ g.global = (p.global_pages && bit e 8) ∧
          g.dirty = bit e 6 ⦄ := by
  obtain ⟨b, hb, hr⟩ := sets_reserved_eq p c.level e h1 h5
  have b0 := test_eq e 1#u64 0 (by decide) (by decide)
  have b1 := test_ne e 2#u64 1 (by decide) (by decide)
  have b2 := test_ne e 4#u64 2 (by decide) (by decide)
  have b6 := test_ne e 64#u64 6 (by decide) (by decide)
  have b8 := test_ne e 256#u64 8 (by decide) (by decide)
  have bx := test_ne e 9223372036854775808#u64 63 (by decide) (by decide)
  have ite_and : ∀ x y : Bool, (if x = true then (ok y : Result Bool) else ok false) = ok (x && y) := by
    intro x y; cases x <;> rfl
  have ite_or : ∀ x y : Bool, (if x = true then (ok true : Result Bool) else ok y) = ok (x || y) := by
    intro x y; cases x <;> rfl
  unfold step
  simp only [present_eq, writable_eq, user_eq, dirty_eq, global_eq, no_execute_eq, lift,
    Aeneas.Std.bind_ok, hb, b0, b1, b2, b6, b8, bx, maps_eq _ _ h1, ite_and, ite_or]
  cases h0 : bit e 0
  · simp
  simp only [Bool.true_eq_false, ite_false]
  cases b
  · have nr : ¬ Reserved p c.level.val e := fun h => by simpa using hr.mpr h
    simp only [Bool.false_eq_true, ite_false]
    cases hz : sizeAt c.level.val e with
    | none =>
      have h2 : c.level.val ≠ 1 := fun h => by simp [sizeAt, h] at hz
      obtain ⟨q, hq, hv, -⟩ := run_ok (U8.sub_spec (x := c.level) (y := 1#u8) (by scalar_tac))
      simp only [hq, Aeneas.Std.bind_ok, spec_ok]
      simp at hv
      exact ⟨by simp, nr, by simp, and_address e, by omega, by omega, by simp, by simp, by simp⟩
    | some z =>
      obtain ⟨k, hk, -, hkb⟩ := offset_spec z
      simp only [hk, Aeneas.Std.bind_ok, spec_ok]
      exact ⟨by simp, nr, by simp, and_frame e k z hkb, by simp, by simp, by simp, by simp, by simp⟩
  · have r : Reserved p c.level.val e := hr.mp rfl
    simp [r]

/-! ## Rights and fault codes -/

set_option maxHeartbeats 4000000 in
/-- `allows` never panics, and is SDM 5.6.1. -/
theorem allows_eq (p : Paging) (g : Page) (a : Access) :
    ∃ b, allows p g a = ok b ∧ (b = true ↔ Permitted p g.writable g.user g.no_execute a) := by
  obtain ⟨k, y⟩ := a
  obtain ⟨cpu, cr3, la, wp, nx, smep, smap, pge, ac⟩ := p
  obtain ⟨f, z, w, u, x, gl, d⟩ := g
  unfold allows blocked_by_smap Permitted
  cases y <;> cases k <;> cases u <;> cases w <;> cases x <;> cases smap <;> cases ac <;> cases wp <;>
    cases nx <;> cases smep <;> simp

/-- `fault_code` never panics, and is SDM 5.7. -/
theorem fault_eq (p : Paging) (a : Access) (pr rs : Bool) (c : U32)
    (h : c.val = pr.toNat + 8 * rs.toNat) :
    ∃ r, fault_code p a c = ok r ∧ r.val = code p a pr rs := by
  obtain ⟨k, y⟩ := a
  have hc : c = (if pr then if rs then 9#u32 else 1#u32 else if rs then 8#u32 else 0#u32) := by
    apply UScalar.eq_of_val_eq; rw [h]; cases pr <;> cases rs <;> rfl
  subst hc
  unfold fault_code code writes fetches byUser
  cases y <;> cases k <;> cases hs : p.smep <;> cases hn : p.no_execute <;> cases pr <;> cases rs <;>
    simp [lift]

/-! ## The entry's address -/

theorem shr_spec (va : U64) (k : I32) (n : Nat) (hk : k.val = n) (hn : n < 64) :
    ∃ r, va >>> k = ok r ∧ r.val = va.val / 2 ^ n := by
  obtain ⟨r, h1, h2, -⟩ := run_ok (U64.ShiftRight_IScalar_spec va k (by scalar_tac) (by scalar_tac))
  refine ⟨r, h1, ?_⟩
  have : IScalar.toNat k = n := by simp only [IScalar.toNat]; omega
  rw [h2, Nat.shiftRight_eq_div_pow, this]

/-- `entry_address` never panics, and is the address SDM 5.5.4 builds. -/
theorem entry_address_eq (t va : U64) (l : U8) (h1 : 1 ≤ l.val) (h5 : l.val ≤ 5)
    (ht : t.val % 4096 = 0) :
    ∃ a, entry_address t l va = ok a ∧ a.val = t.val + 8 * index va.val l.val := by
  have tail : ∀ n : U64, ∃ a, (do
      let i ← lift (n &&& 511#u64)
      let i1 ← i <<< 3#i32
      ok (t ||| i1)) = ok a ∧ a.val = t.val + 8 * (n.val % 512) := by
    intro n
    have hm : (n &&& 511#u64).val = n.val % 512 := by
      simpa using Nat.and_two_pow_sub_one_eq_mod n.val 9
    obtain ⟨r, h1, h2, -⟩ :=
      run_ok (U64.ShiftLeft_IScalar_spec (n &&& 511#u64) 3#i32 (by decide) (by decide))
    have hr : r.val = 8 * (n.val % 512) := by
      rw [h2, hm]
      have : n.val % 512 < 512 := Nat.mod_lt _ (by decide)
      simp [Nat.shiftLeft_eq, U64.size, U64.numBits]
      omega
    refine ⟨t ||| r, by simp only [lift, Aeneas.Std.bind_ok, h1], ?_⟩
    have hlt : 8 * (n.val % 512) < 2 ^ 12 := by
      have : n.val % 512 < 512 := Nat.mod_lt _ (by decide)
      omega
    have := Nat.two_pow_add_eq_or_of_lt hlt (t.val / 4096)
    have ht' : 2 ^ 12 * (t.val / 4096) = t.val := by omega
    rw [ht'] at this
    rw [UScalar.val_or, hr, this]
  have five : l.val = 1 ∨ l.val = 2 ∨ l.val = 3 ∨ l.val = 4 ∨ l.val = 5 := by omega
  unfold entry_address index
  rcases five with h | h | h | h | h
  · have hl : l = 1#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ := shr_spec va 12#i32 12 rfl (by decide)
    obtain ⟨a, ha, hw⟩ := tail r
    exact ⟨a, by subst hl; simpa [hr] using ha, by rw [hw, hv, h]⟩
  · have hl : l = 2#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ := shr_spec va 21#i32 21 rfl (by decide)
    obtain ⟨a, ha, hw⟩ := tail r
    exact ⟨a, by subst hl; simpa [hr] using ha, by rw [hw, hv, h]⟩
  · have hl : l = 3#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ := shr_spec va 30#i32 30 rfl (by decide)
    obtain ⟨a, ha, hw⟩ := tail r
    exact ⟨a, by subst hl; simpa [hr] using ha, by rw [hw, hv, h]⟩
  · have hl : l = 4#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ := shr_spec va 39#i32 39 rfl (by decide)
    obtain ⟨a, ha, hw⟩ := tail r
    exact ⟨a, by subst hl; simpa [hr] using ha, by rw [hw, hv, h]⟩
  · have hl : l = 5#u8 := by scalar_tac
    obtain ⟨r, hr, hv⟩ := shr_spec va 48#i32 48 rfl (by decide)
    obtain ⟨a, ha, hw⟩ := tail r
    exact ⟨a, by subst hl; simpa [hr] using ha, by rw [hw, hv, h]⟩

/-- `is_canonical` never panics, and is SDM 4.5. -/
theorem is_canonical_eq (va : U64) (la57 : Bool) :
    ∃ b, is_canonical va la57 = ok b ∧ (b = true ↔ Canonical va la57) := by
  have key : ∀ (r m : U64) (k : Nat), k < 64 → r.val = va.val / 2 ^ k → m.val = 2 ^ (64 - k) - 1 →
      ((r = 0#u64 ∨ r = m) ↔ ∀ i, k ≤ i → i < 64 → bit va i = bit va k) := by
    intro r m k hk hr hm
    have hb : ∀ i, bit r i = bit va (i + k) := by
      intro i; rw [bit_val, hr, Nat.testBit_div_two_pow]; rfl
    have hmb : ∀ i, bit m i = decide (i < 64 - k) := by
      intro i; rw [bit_val, hm, Nat.testBit_two_pow_sub_one]
    constructor
    · rintro (h | h) i h1 h2
      · have e1 := hb (i - k); have e2 := hb 0
        rw [h, Nat.sub_add_cancel h1] at e1
        rw [h, Nat.zero_add] at e2
        rw [← e1, ← e2]; simp [bit]
      · have e1 := hb (i - k); have e2 := hb 0
        rw [h, hmb, Nat.sub_add_cancel h1] at e1
        rw [h, hmb, Nat.zero_add] at e2
        rw [← e1, ← e2]
        have a1 : i - k < 64 - k := by omega
        have a2 : 0 < 64 - k := by omega
        simp [a1, a2]
    · intro h
      cases h0 : bit va k
      · left; apply bit_ext; intro i hi
        rw [hb]
        by_cases hx : i + k < 64
        · rw [h (i + k) (by omega) hx, h0]; simp [bit]
        · rw [bit_ge _ _ (by omega)]; simp [bit]
      · right; apply bit_ext; intro i hi
        rw [hb, hmb]
        by_cases hx : i + k < 64
        · rw [h (i + k) (by omega) hx, h0]; simp; omega
        · rw [bit_ge _ _ (by omega)]; simp; omega
  unfold is_canonical Canonical
  cases la57
  · obtain ⟨r, hr, hv⟩ := shr_spec va 47#i32 47 rfl (by decide)
    have := key r 131071#u64 47 (by decide) hv (by decide)
    by_cases h0 : r = 0#u64
    · exact ⟨true, by simp [hr, h0], by simpa [h0] using this⟩
    · exact ⟨decide (r = 131071#u64), by simp [hr, h0], by simpa [h0] using this⟩
  · obtain ⟨r, hr, hv⟩ := shr_spec va 56#i32 56 rfl (by decide)
    have := key r 255#u64 56 (by decide) hv (by decide)
    by_cases h0 : r = 0#u64
    · exact ⟨true, by simp [hr, h0], by simpa [h0] using this⟩
    · exact ⟨decide (r = 255#u64), by simp [hr, h0], by simpa [h0] using this⟩

/-! ## The walk

`walk` is generic over its memory. `ram` is memory nobody else writes; `watched` is memory other
vCPUs write at any time, which answers each read and each compare-and-swap with anything at all and
keeps a log. A theorem about every `watched` is about every memory: the walk sees only answers. -/

/-- Memory only this vCPU writes. -/
def ram : Memory Ram where
  read m a := ok (m a.val, m)
  compare_exchange m a old new :=
    if m a.val = some old then ok (true, Function.update m a.val (some new)) else ok (false, m)

theorem mark_ram (m : Ram) (a e k : U64) (h : m a.val = some e) :
    mark ram m a e k = ok (true, Function.update m a.val (some (e ||| k))) := by
  unfold mark
  simp only [lift, Aeneas.Std.bind_ok]
  split
  · rename_i hk
    have : (e ||| k) = e := by
      apply bit_ext; intro i _
      have h1 : bit (e &&& k) i = bit k i := by rw [hk]
      rw [bit_and] at h1
      rw [bit_or]
      cases h2 : bit e i <;> cases h3 : bit k i <;> simp_all
    rw [this, ← h, Function.update_eq_self]
  · simp [ram, h]

/-- What `arrive` does in any memory. -/
theorem arrive_eq {M : Type} (inst : Memory M) (m : M) (p : Paging) (a : Access) (x e : U64) (g : Page) :
    (Permitted p g.writable g.user g.no_execute a ∧
      arrive inst m p a x e g = (do
        let (b, m1) ← mark inst m x e (if writes a then 96#u64 else 32#u64)
        if b then ok (Outcome.Mapped { g with dirty := g.dirty || writes a }, m1)
        else ok (Outcome.Again, m1))) ∨
    (¬ Permitted p g.writable g.user g.no_execute a ∧
      ∃ c, arrive inst m p a x e g = ok (Outcome.Fault c, m) ∧ c.val = code p a true false) := by
  obtain ⟨b, hb, hp⟩ := allows_eq p g a
  cases b
  · right
    refine ⟨fun h => by simpa using hp.mpr h, ?_⟩
    obtain ⟨c, hc, hv⟩ := fault_eq p a true false 1#u32 (by decide)
    exact ⟨c, by simp [arrive, hb, hc], hv⟩
  · left
    refine ⟨hp.mp rfl, ?_⟩
    obtain ⟨k, y⟩ := a
    obtain ⟨f, z, w, u, nx, gl, d⟩ := g
    have h96 : (32#u64 ||| 64#u64) = 96#u64 := by decide
    unfold arrive
    simp only [hb, Aeneas.Std.bind_ok, ite_true, writes, accessed_eq, dirty_eq, h96]
    cases k <;> cases d <;> simp

/-- Two entries that differ at most in the accessed bit. -/
def Same (e e' : U64) : Prop := ∀ i, i ≠ 5 → bit e' i = bit e i

theorem same_accessed (e : U64) : Same e (e ||| 32#u64) := by
  intro i hi
  rw [bit_or]
  by_cases h : i < 64
  · have : bit 32#u64 i = decide (i = 5) := by clear hi; revert i; decide
    simp [this, hi]
  · simp [bit_ge _ i (by omega)]

theorem same_div (e e' : U64) (h : Same e e') (k : Nat) (hk : 12 ≤ k) :
    frameOf e' k = frameOf e k := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [frameOf, frameOf, run_div, run_div, ← bit_val, ← bit_val]
  by_cases hi : k ≤ i
  · rw [h i (by omega)]
  · simp [hi]

theorem same_table (e e' : U64) (h : Same e e') : tableOf e' = tableOf e := same_div e e' h 12 (by decide)

theorem same_size (l : Nat) (e e' : U64) (h : Same e e') : sizeAt l e' = sizeAt l e := by
  unfold sizeAt; rw [h 7 (by decide)]

theorem same_reserved (p : Paging) (l : Nat) (e e' : U64) (h : Same e e') :
    Reserved p l e' ↔ Reserved p l e := by
  have h7 := h 7 (by decide)
  have h63 := h 63 (by decide)
  have run : ∀ lo hi : Nat, 12 ≤ lo →
      ((∃ i, lo ≤ i ∧ i < hi ∧ bit e' i = true) ↔ (∃ i, lo ≤ i ∧ i < hi ∧ bit e i = true)) := by
    intro lo hi hlo
    constructor <;> rintro ⟨i, h1, h2, h3⟩ <;> refine ⟨i, h1, h2, ?_⟩
    · rw [← h i (by omega)]; exact h3
    · rw [h i (by omega)]; exact h3
  have top : (∃ i, p.cpu.physical_bits.val ≤ i ∧ 12 ≤ i ∧ i < 52 ∧ bit e' i = true) ↔
      (∃ i, p.cpu.physical_bits.val ≤ i ∧ 12 ≤ i ∧ i < 52 ∧ bit e i = true) := by
    constructor <;> rintro ⟨i, h1, h2, h3, h4⟩ <;> refine ⟨i, h1, h2, h3, ?_⟩
    · rw [← h i (by omega)]; exact h4
    · rw [h i (by omega)]; exact h4
  unfold Reserved
  rw [h7, h63, run 13 30 (by decide), run 13 21 (by decide), top]

/-- What a walk in memory of its own writes: the accessed bit in the entries it used and, for a write
that may go ahead, the dirty bit in the one that maps the page. -/
def Wrote (a : Access) (path : List Nat) (o : Outcome) (m m' : Ram) : Prop :=
  (∀ x, m' x = m x ∨ x ∈ path ∧ ∃ e, m x = some e ∧ (m' x = some (e ||| 32#u64) ∨
    writes a = true ∧ (∃ g, o = .Mapped g) ∧ path.getLast? = some x ∧ m' x = some (e ||| 96#u64))) ∧
  ((∃ g, o = .Mapped g) → ∀ x ∈ path, ∃ e, m' x = some e ∧ bit e 5 = true ∧
    (writes a = true → path.getLast? = some x → bit e 6 = true))

/-- One pass of the walk's loop, with the registers put back together. -/
abbrev pass {M : Type} (inst : Memory M) (p : Paging) (va : U64) (a : Access) (s : M × Cursor) :=
  walk_loop.body inst p.cpu p.cr3 p.la57 p.write_protect p.no_execute p.smep p.smap p.global_pages
    p.alignment_check va a s.1 s.2

/-- One pass at an address with no memory. -/
theorem pass_none {M : Type} (inst : Memory M) (p : Paging) (va : U64) (a : Access) (m m1 : M)
    (c : Cursor) (x : U64) (hx : entry_address c.table c.level va = ok x)
    (hrd : inst.read m x = ok (none, m1)) :
    pass inst p va a (m, c) = ok (.done (.NoMemory x, m1)) := by
  unfold pass walk_loop.body
  rw [hx, Aeneas.Std.bind_ok, hrd, Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair]

/-- One pass over an entry, by the step it calls for. -/
theorem pass_some {M : Type} (inst : Memory M) (p : Paging) (va : U64) (a : Access) (m m1 : M)
    (c : Cursor) (x e : U64) (r : Step) (hx : entry_address c.table c.level va = ok x)
    (hrd : inst.read m x = ok (some e, m1)) (hr : step p c e = ok r) :
    pass inst p va a (m, c) = match (generalizing := false) r with
      | .NotPresent => do
        let k ← fault_code p a 0#u32
        ok (.done (.Fault k, m1))
      | .Reserved => do
        let k ← fault_code p a (1#u32 ||| 8#u32)
        ok (.done (.Fault k, m1))
      | .Table next => do
        let (b, m2) ← mark inst m1 x e 32#u64
        if b then ok (.cont (m2, next)) else ok (.done (.Again, m2))
      | .Page g => (do
        let (o, m2) ← arrive inst m1 p a x e g
        ok (.done (o, m2))) := by
  unfold pass walk_loop.body
  rw [hx, Aeneas.Std.bind_ok, hrd, Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair]
  dsimp only
  rw [hr, Aeneas.Std.bind_ok]
  cases r with
  | NotPresent => rfl
  | Reserved =>
    dsimp only
    rw [fault_present_eq, Aeneas.Std.bind_ok, fault_reserved_eq, Aeneas.Std.bind_ok]
    simp only [lift, Aeneas.Std.bind_ok]
  | Table next =>
    dsimp only
    rw [accessed_eq, Aeneas.Std.bind_ok]
  | Page g => rfl

/-- What holds of a walk in memory `m0` between two entries, after `path0` is used. -/
def Going (m0 : Ram) (p : Paging) (va : U64) (v : Verdict) (path : List Nat) (s : Ram × Cursor) : Prop :=
  1 ≤ s.2.level.val ∧ s.2.level.val ≤ 5 ∧ s.2.table.val % 4096 = 0 ∧
  tables m0 p va.val s.2.level.val s.2.table.val s.2.writable s.2.user s.2.no_execute = v ∧
  ∃ done, done ++ used m0 p va.val s.2.level.val s.2.table.val = path ∧
    (∀ x, s.1 x = m0 x ∨ x ∈ done ∧ ∃ e, m0 x = some e ∧ s.1 x = some (e ||| 32#u64)) ∧
    ∀ x ∈ done, ∃ e, s.1 x = some e ∧ bit e 5 = true

theorem table_aligned (e : U64) : tableOf e % 4096 = 0 := by
  unfold tableOf; exact Nat.mul_mod_left _ _

theorem b5_of_or (e k : U64) (h : bit k 5 = true) : bit (e ||| k) 5 = true := by rw [bit_or, h]; simp
theorem or_twice (e k : U64) (h : (32#u64 ||| k) = k) : (e ||| 32#u64 ||| k) = (e ||| k) := by
  apply bit_ext; intro i _
  have : bit (32#u64 ||| k) i = bit k i := by rw [h]
  rw [bit_or] at this
  rw [bit_or, bit_or, bit_or, Bool.or_assoc, this]

/-- One pass over memory of the walk's own. -/
theorem pass_ram (m0 : Ram) (p : Paging) (va : U64) (a : Access) (v : Verdict) (path : List Nat)
    (s : Ram × Cursor) (hs : Going m0 p va v path s) :
    pass ram p va a s ⦃ r => match r with
      | .done (o, m') => Ends p a v o ∧ Wrote a path o m0 m'
      | .cont s' => Going m0 p va v path s' ∧ s'.2.level.val < s.2.level.val ⦄ := by
  obtain ⟨m, c⟩ := s
  obtain ⟨h1, h5, ht, hv, dn, hpath, hm, hd⟩ := hs
  simp only at h1 h5 ht hv hpath hm hd
  obtain ⟨x, hx, hxv⟩ := entry_address_eq c.table va c.level h1 h5 ht
  obtain ⟨n, hn⟩ : ∃ n, c.level.val = n + 1 := ⟨c.level.val - 1, by omega⟩
  have quiet : ∀ o : Outcome, (¬ ∃ g, o = .Mapped g) → (∀ x ∈ dn, x ∈ path) → Wrote a path o m0 m := by
    intro o ho sub
    refine ⟨fun y => ?_, fun h => absurd h ho⟩
    rcases hm y with h | ⟨h2, e, h3, h4⟩
    · exact .inl h
    · exact .inr ⟨sub y h2, e, h3, .inl h4⟩
  have sub : ∀ x ∈ dn, x ∈ path := fun y hy => by rw [← hpath]; exact List.mem_append_left _ hy
  have hrd : ram.read m x = ok (m x.val, m) := rfl
  rw [hn] at hv hpath
  unfold tables at hv
  unfold used at hpath
  rw [← hn, ← hxv] at hv hpath
  cases h0 : m0 x.val with
  | none =>
    have hmx : m x.val = none := by
      rcases hm x.val with h | ⟨-, e, h, -⟩
      · rw [h, h0]
      · rw [h0] at h; cases h
    simp only [h0] at hv
    rw [pass_none ram p va a m m c x hx (by rw [hrd, hmx]), spec_ok]
    refine ⟨by rw [← hv]; exact ⟨x, rfl, rfl⟩, quiet _ (by rintro ⟨g, h⟩; cases h) sub⟩
  | some e0 =>
    obtain ⟨e, hmx, same, he5⟩ : ∃ e, m x.val = some e ∧ Same e0 e ∧ (e ||| 32#u64) = (e0 ||| 32#u64) := by
      rcases hm x.val with h | ⟨-, e, h, h'⟩
      · exact ⟨e0, by rw [h, h0], fun _ _ => rfl, rfl⟩
      · rw [h0] at h; cases h
        exact ⟨_, h', same_accessed _, or_twice _ _ (by decide)⟩
    simp only [h0] at hv hpath
    obtain ⟨r, hr, hspec⟩ := run_ok (step_spec p c e h1 h5)
    rw [pass_some ram p va a m m c x e r hx (by rw [hrd, hmx]) hr]
    cases r with
    | NotPresent =>
      simp only [same 0 (by decide)] at hspec
      obtain ⟨k, hk, hkv⟩ := fault_eq p a false false 0#u32 (by decide)
      simp only
      rw [hk]
      simp only [Aeneas.Std.bind_ok, spec_ok]
      simp only [hspec, ite_true] at hv
      exact ⟨by rw [← hv]; exact ⟨k, rfl, hkv⟩, quiet _ (by rintro ⟨g, h⟩; cases h) sub⟩
    | Reserved =>
      simp only [same 0 (by decide), same_reserved p _ _ _ same] at hspec
      obtain ⟨k, hk, hkv⟩ := fault_eq p a true true (1#u32 ||| 8#u32) (by decide)
      simp only
      rw [hk]
      simp only [Aeneas.Std.bind_ok, spec_ok]
      simp only [hspec, ite_true, ite_false, Bool.true_eq_false] at hv
      exact ⟨by rw [← hv]; exact ⟨k, rfl, hkv⟩, quiet _ (by rintro ⟨g, h⟩; cases h) sub⟩
    | Table c' =>
      simp only [same 0 (by decide), same_reserved p _ _ _ same, same_size _ _ _ same,
        same_table _ _ same, same 1 (by decide), same 2 (by decide), same 63 (by decide)] at hspec
      obtain ⟨g0, g1, g2, g3, g4, g5, g6, g7, g8⟩ := hspec
      simp only
      rw [mark_ram m x e 32#u64 hmx]
      simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, ite_true, spec_ok]
      simp only [g0, g1, g2, ite_false, Bool.true_eq_false] at hv hpath
      have hn' : c'.level.val = n := by omega
      rw [he5]
      refine ⟨⟨g5, by simp only; omega, by simp only [g3]; exact table_aligned _, ?_, dn ++ [x.val], ?_, ?_, ?_⟩, by omega⟩
      · rw [hn', g3, g6, g7, g8]; exact hv
      · rw [hn', g3, List.append_assoc]; exact hpath
      · intro y
        by_cases hy : y = x.val
        · subst hy
          exact .inr ⟨by simp, e0, h0, by simp⟩
        · simp only [Function.update_of_ne hy]
          rcases hm y with h | ⟨h2, h3⟩
          · exact .inl h
          · exact .inr ⟨by simp [h2], h3⟩
      · intro y hy
        by_cases hyx : y = x.val
        · subst hyx
          exact ⟨_, by simp; rfl, b5_of_or _ _ (by decide)⟩
        · simp only [Function.update_of_ne hyx]
          exact hd y (by simpa [hyx] using hy)
    | Page g =>
      simp only [same 0 (by decide), same_reserved p _ _ _ same, same_size _ _ _ same,
        same_div _ _ same _ (width_bounds g.size).1, same 1 (by decide), same 2 (by decide),
        same 63 (by decide), same 8 (by decide), same 6 (by decide)] at hspec
      obtain ⟨g0, g1, g2, g3, g4, g5, g6, g7, g8⟩ := hspec
      simp only [g0, g1, g2, ite_false, Bool.true_eq_false] at hv hpath
      simp only
      rcases arrive_eq ram m p a x e g with ⟨hp, heq⟩ | ⟨hp, k, heq, hkv⟩
      · rw [mark_ram m x e _ hmx] at heq
        simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, ite_true] at heq
        rw [heq]
        simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok]
        have hlast : path.getLast? = some x.val := by rw [← hpath]; simp
        refine ⟨?_, ?_, ?_⟩
        · rw [← hv]
          refine .inl ⟨by simpa only [g4, g5, g6] using hp, _, rfl, g3, rfl, g4, g5, g6, g7, ?_⟩
          simp only [g8]
        · intro y
          by_cases hy : y = x.val
          · subst hy
            refine .inr ⟨by rw [← hpath]; simp, e0, h0, ?_⟩
            cases hw : writes a
            · left; simp [he5]
            · right
              refine ⟨rfl, ⟨_, rfl⟩, hlast, ?_⟩
              have h96 : ∀ z : U64, (z ||| 96#u64) = (z ||| 32#u64 ||| 96#u64) := fun z =>
                (or_twice z 96#u64 (by decide)).symm
              simp only [ite_true, Function.update_self]
              rw [h96 e, he5, ← h96]
          · simp only [Function.update_of_ne hy]
            rcases hm y with h | ⟨h2, e', h3, h4⟩
            · exact .inl h
            · exact .inr ⟨sub y h2, e', h3, .inl h4⟩
        · intro _ y hy
          by_cases hyx : y = x.val
          · subst hyx
            refine ⟨_, by simp; rfl, ?_, ?_⟩
            · cases hw : writes a <;> exact b5_of_or _ _ (by decide)
            · intro hw _
              simp only [hw, ite_true]
              rw [bit_or, show bit 96#u64 6 = true by decide]; simp
          · simp only [Function.update_of_ne hyx]
            obtain ⟨e', h2, h3⟩ := hd y (by
              rw [← hpath] at hy; simpa [hyx] using hy)
            refine ⟨e', h2, h3, fun _ h => ?_⟩
            rw [hlast] at h; exact absurd (Option.some.inj h).symm hyx
      · rw [heq]
        simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok]
        refine ⟨?_, quiet _ (by rintro ⟨g, h⟩; cases h) sub⟩
        rw [← hv]
        exact .inr ⟨by simpa only [g4, g5, g6] using hp, k, rfl, hkv⟩

/-- `Paging.new` takes the bits SDM 5.1.3 names: CR4.LA57, CR0.WP, EFER.NXE, CR4.SMEP, CR4.SMAP, CR4.PGE
and RFLAGS.AC. -/
theorem new_spec (cpu : Cpu) (cr0 cr3 cr4 efer rflags : U64) :
    Paging.new cpu cr0 cr3 cr4 efer rflags = ok
      { cpu, cr3, la57 := bit cr4 12, write_protect := bit cr0 16, no_execute := bit efer 11
        smep := bit cr4 20, smap := bit cr4 21, global_pages := bit cr4 7
        alignment_check := bit rflags 18 } := by
  unfold Paging.new
  simp only [cr4_la57_eq, cr0_wp_eq, efer_nxe_eq, cr4_smep_eq, cr4_smap_eq, cr4_pge_eq, rflags_ac_eq,
    lift, Aeneas.Std.bind_ok, test_ne cr4 4096#u64 12 (by decide) (by decide),
    test_ne cr0 65536#u64 16 (by decide) (by decide), test_ne efer 2048#u64 11 (by decide) (by decide),
    test_ne cr4 1048576#u64 20 (by decide) (by decide),
    test_ne cr4 2097152#u64 21 (by decide) (by decide),
    test_ne cr4 128#u64 7 (by decide) (by decide), test_ne rflags 262144#u64 18 (by decide) (by decide)]

/-- 4 levels, or 5 with CR4.LA57 (SDM 5.5.4). -/
def levels (p : Paging) : Nat := if p.la57 then 5 else 4

theorem root_eq (p : Paging) : ∃ c, root p = ok c ∧ c.table.val = tableOf p.cr3 ∧
    c.level.val = levels p ∧ c.writable = true ∧ c.user = true ∧ c.no_execute = false := by
  unfold root levels
  simp only [lift, Aeneas.Std.bind_ok]
  cases p.la57 <;> exact ⟨_, rfl, and_address _, rfl, rfl, rfl, rfl⟩

theorem levels_bounds (p : Paging) : 1 ≤ levels p ∧ levels p ≤ 5 := by
  unfold levels; split <;> omega

/-- `walk` ends and never panics. In memory nobody else writes it answers exactly what SDM 5.5.4,
5.6.1 and 5.7 make of the tables as they were, and writes nothing but the accessed bits of the entries
it used and the dirty bit of a page it lets a write reach. -/
theorem walk_spec (m : Ram) (p : Paging) (va : U64) (a : Access) :
    walk ram m p va a ⦃ r =>
      (¬ Canonical va p.la57 → r = (Outcome.NotCanonical, m)) ∧
      (Canonical va p.la57 →
        Ends p a (tables m p va.val (levels p) (tableOf p.cr3) true true false) r.1 ∧
        Wrote a (used m p va.val (levels p) (tableOf p.cr3)) r.1 m r.2) ⦄ := by
  obtain ⟨b, hb, hc⟩ := is_canonical_eq va p.la57
  unfold walk
  simp only [hb, Aeneas.Std.bind_ok]
  cases b
  · have : ¬ Canonical va p.la57 := fun h => by simpa using hc.mpr h
    simp [this]
  · have hcan : Canonical va p.la57 := hc.mp rfl
    obtain ⟨c, hr, h1, h2, h3, h4, h5⟩ := root_eq p
    have hl := levels_bounds p
    simp only [ite_true, hr, Aeneas.Std.bind_ok]
    refine spec_mono (P₀ := fun r : Outcome × Ram =>
        Ends p a (tables m p va.val (levels p) (tableOf p.cr3) true true false) r.1 ∧
        Wrote a (used m p va.val (levels p) (tableOf p.cr3)) r.1 m r.2) ?_
      (fun r h => ⟨fun hn => absurd hcan hn, fun _ => h⟩)
    unfold walk_loop
    refine loop.spec_decr_nat (fun s : Ram × Cursor => s.2.level.val)
      (Going m p va (tables m p va.val (levels p) (tableOf p.cr3) true true false)
        (used m p va.val (levels p) (tableOf p.cr3))) _ _ _ ?_ ?_
    · intro s hs
      refine spec_mono (pass_ram m p va a _ _ s hs) ?_
      rintro (s' | ⟨o, m'⟩) h
      · exact h
      · exact h
    · refine ⟨by simp only [h2]; omega, by simp only [h2]; omega, by simp only [h1]; exact table_aligned _, ?_, [], ?_, ?_, ?_⟩
      · simp only [h1, h2, h3, h4, h5]
      · simp only [h1, h2, List.nil_append]
      · intro y; exact .inl rfl
      · intro y hy; cases hy

/-- The physical address of `va` in a page the walk found (SDM 5.5.4): the frame's address plus the
offset, which it doesn't overlap. -/
theorem physical_spec (g : Page) (va : U64) (h : g.frame.val % 2 ^ width g.size = 0) :
    physical g va ⦃ r => r.val = g.frame.val + va.val % 2 ^ width g.size ⦄ := by
  obtain ⟨k, hk, hkv, -⟩ := offset_spec g.size
  unfold physical
  simp only [hk, Aeneas.Std.bind_ok, lift, spec_ok]
  have hm : (va &&& k).val = va.val % 2 ^ width g.size := by
    rw [UScalar.val_and, hkv, Nat.and_two_pow_sub_one_eq_mod]
  have hlt : va.val % 2 ^ width g.size < 2 ^ width g.size := Nat.mod_lt _ (Nat.two_pow_pos _)
  have := Nat.two_pow_add_eq_or_of_lt hlt (g.frame.val / 2 ^ width g.size)
  rw [Nat.mul_div_cancel' (Nat.dvd_of_mod_eq_zero h)] at this
  rw [UScalar.val_or, hm, this]

/-- The frame of a page the walk finds is aligned to its size, so `physical_spec` applies. -/
theorem frame_aligned (e : U64) (k : Nat) : frameOf e k % 2 ^ k = 0 := by
  unfold frameOf; exact Nat.mul_mod_left _ _

/-! ## Memory other vCPUs write -/

/-- One access of a walk to memory, and what it was answered. -/
inductive Event where
  | read (address : U64) (word : Option U64)
  | swap (address old new : U64) (done : Bool)

/-- Everybody else: any answer to any access, which may depend on all that happened before. -/
structure Others where
  word : List Event → U64 → Option U64
  swaps : List Event → U64 → U64 → U64 → Bool

/-- Memory that others write, whose state is the log of this vCPU's accesses. -/
def watched (o : Others) : Memory (List Event) where
  read log x := ok (o.word log x, log ++ [.read x (o.word log x)])
  compare_exchange log x old new :=
    ok (o.swaps log x old new, log ++ [.swap x old new (o.swaps log x old new)])

def isRead : Event → Bool | .read .. => true | _ => false
def isSwap : Event → Bool | .swap .. => true | _ => false

/-- A table the walk was led to: CR3's, or one a present entry it read names. -/
def Led (cr3 : U64) (log : List Event) (table : Nat) : Prop :=
  table = tableOf cr3 ∨ ∃ y e, Event.read y (some e) ∈ log ∧ bit e 0 = true ∧ table = tableOf e

/-- What every access of a walk is: the read of the entry for `va` in a table it was led to, or a
compare-and-swap that adds the accessed bit, or the accessed and dirty bits for a write, to an entry
it read present. -/
def Sound (cr3 va : U64) (a : Access) (log : List Event) : Prop :=
  ∀ ev ∈ log, match ev with
    | .read x _ => ∃ t l, 1 ≤ l ∧ l ≤ 5 ∧ x.val = t + 8 * index va.val l ∧ Led cr3 log t
    | .swap x old new _ => Event.read x (some old) ∈ log ∧ bit old 0 = true ∧
        (new = (old ||| 32#u64) ∨ writes a = true ∧ new = (old ||| 96#u64))

theorem led_append (cr3 : U64) (log more : List Event) (t : Nat) (h : Led cr3 log t) :
    Led cr3 (log ++ more) t := by
  rcases h with h | ⟨y, e, h1, h2⟩
  · exact .inl h
  · exact .inr ⟨y, e, List.mem_append_left _ h1, h2⟩

theorem sound_append (cr3 va : U64) (a : Access) (log : List Event) (ev : Event) (h : Sound cr3 va a log)
    (hev : match ev with
      | .read x _ => ∃ t l, 1 ≤ l ∧ l ≤ 5 ∧ x.val = t + 8 * index va.val l ∧ Led cr3 log t
      | .swap x old new _ => Event.read x (some old) ∈ log ∧ bit old 0 = true ∧
          (new = (old ||| 32#u64) ∨ writes a = true ∧ new = (old ||| 96#u64))) :
    Sound cr3 va a (log ++ [ev]) := by
  have lift' : ∀ ev : Event, (match ev with
      | .read x _ => ∃ t l, 1 ≤ l ∧ l ≤ 5 ∧ x.val = t + 8 * index va.val l ∧ Led cr3 log t
      | .swap x old new _ => Event.read x (some old) ∈ log ∧ bit old 0 = true ∧
          (new = (old ||| 32#u64) ∨ writes a = true ∧ new = (old ||| 96#u64))) →
      (match ev with
      | .read x _ => ∃ t l, 1 ≤ l ∧ l ≤ 5 ∧ x.val = t + 8 * index va.val l ∧ Led cr3 (log ++ [ev]) t
      | .swap x old new _ => Event.read x (some old) ∈ log ++ [ev] ∧ bit old 0 = true ∧
          (new = (old ||| 32#u64) ∨ writes a = true ∧ new = (old ||| 96#u64))) := by
    intro ev h
    cases ev with
    | read x w => obtain ⟨t, l, h1, h2, h3, h4⟩ := h; exact ⟨t, l, h1, h2, h3, led_append _ _ _ _ h4⟩
    | swap x old new d => exact ⟨List.mem_append_left _ h.1, h.2⟩
  intro f hf
  rcases List.mem_append.mp hf with h1 | h1
  · have h2 := h f h1
    cases f with
    | read x w => obtain ⟨t, l, h3, h4, h5, h6⟩ := h2; exact ⟨t, l, h3, h4, h5, led_append _ _ _ _ h6⟩
    | swap x old new d => exact ⟨List.mem_append_left _ h2.1, h2.2⟩
  · simp only [List.mem_singleton] at h1
    subst h1
    exact lift' f hev

theorem mark_watched (o : Others) (log : List Event) (x e k : U64) :
    mark (watched o) log x e k = ok (true, log) ∨
    ∃ b, mark (watched o) log x e k = ok (b, log ++ [.swap x e (e ||| k) b]) := by
  unfold mark
  simp only [lift, Aeneas.Std.bind_ok]
  split
  · exact .inl rfl
  · exact .inr ⟨_, rfl⟩

/-- A failed compare-and-swap in the log. -/
def Lost (log : List Event) : Prop := ∃ x old new, Event.swap x old new false ∈ log

/-- What holds of a watched walk between two entries. -/
def Watching (p : Paging) (va : U64) (a : Access) (s : List Event × Cursor) : Prop :=
  1 ≤ s.2.level.val ∧ s.2.level.val ≤ 5 ∧ s.2.table.val % 4096 = 0 ∧ Led p.cr3 s.1 s.2.table.val ∧
  Sound p.cr3 va a s.1 ∧ s.1.countP isRead + s.2.level.val ≤ levels p ∧
  s.1.countP isSwap + s.2.level.val ≤ levels p ∧ ¬ Lost s.1

/-- What holds of a watched walk's end. -/
def Watched (p : Paging) (va : U64) (a : Access) (r : Outcome × List Event) : Prop :=
  Sound p.cr3 va a r.2 ∧ r.2.countP isRead ≤ levels p ∧ r.2.countP isSwap ≤ levels p ∧
  (Lost r.2 → r.1 = .Again)

theorem lost_append (log : List Event) (ev : Event) (h : ¬ Lost log)
    (he : ∀ x old new, ev ≠ .swap x old new false) : ¬ Lost (log ++ [ev]) := by
  rintro ⟨x, old, new, hm⟩
  rcases List.mem_append.mp hm with h1 | h1
  · exact h ⟨x, old, new, h1⟩
  · simp only [List.mem_singleton] at h1; exact he x old new h1.symm

theorem pass_watched (w : Others) (p : Paging) (va : U64) (a : Access) (s : List Event × Cursor)
    (hs : Watching p va a s) :
    pass (watched w) p va a s ⦃ r => match r with
      | .done r => Watched p va a r
      | .cont s' => Watching p va a s' ∧ s'.2.level.val < s.2.level.val ⦄ := by
  obtain ⟨log, c⟩ := s
  obtain ⟨h1, h5, ht, hled, hsound, hreads, hswaps, hlost⟩ := hs
  simp only at h1 h5 ht hled hsound hreads hswaps hlost
  obtain ⟨x, hx, hxv⟩ := entry_address_eq c.table va c.level h1 h5 ht
  have hrd : (watched w).read log x = ok (w.word log x, log ++ [.read x (w.word log x)]) := rfl
  generalize hw : w.word log x = word at hrd
  have s1 : Sound p.cr3 va a (log ++ [.read x word]) :=
    sound_append _ _ _ _ _ hsound ⟨_, _, h1, h5, hxv, hled⟩
  have l1 : ¬ Lost (log ++ [.read x word]) := lost_append _ _ hlost (by intro _ _ _ h; cases h)
  have r1 : (log ++ [Event.read x word]).countP isRead = log.countP isRead + 1 := by simp [isRead]
  have r2 : (log ++ [Event.read x word]).countP isSwap = log.countP isSwap := by simp [isSwap]
  have quiet : ∀ o, Watched p va a (o, log ++ [.read x word]) := fun o =>
    ⟨s1, by simp only [r1]; omega, by simp only [r2]; omega, fun h => absurd h l1⟩
  cases word with
  | none => rw [pass_none _ p va a _ _ c x hx hrd, spec_ok]; exact quiet _
  | some e =>
    obtain ⟨r, hr, hspec⟩ := run_ok (step_spec p c e h1 h5)
    rw [pass_some _ p va a _ _ c x e r hx hrd hr]
    -- What a mark leaves, whatever it was answered.
    have marked : ∀ (k : U64), bit e 0 = true → (k = 32#u64 ∨ writes a = true ∧ k = 96#u64) →
        ∃ b log', mark (watched w) (log ++ [.read x (some e)]) x e k = ok (b, log') ∧
          Sound p.cr3 va a log' ∧ log'.countP isRead = log.countP isRead + 1 ∧
          log'.countP isSwap ≤ log.countP isSwap + 1 ∧ (b = true → ¬ Lost log') ∧
          Event.read x (some e) ∈ log' := by
      intro k h0 hk
      rcases mark_watched w (log ++ [.read x (some e)]) x e k with h | ⟨b, h⟩
      · exact ⟨true, _, h, s1, r1, by omega, fun _ => l1, by simp⟩
      · refine ⟨b, _, h, sound_append _ _ _ _ _ s1 ⟨by simp, h0, ?_⟩, ?_, ?_, ?_, by simp⟩
        · rcases hk with hk | ⟨hk, hk'⟩
          · exact .inl (by rw [hk])
          · exact .inr ⟨hk, by rw [hk']⟩
        · rw [List.countP_append, r1]; simp [isRead]
        · rw [List.countP_append, r2]; simp [isSwap]
        · intro hb
          refine lost_append _ _ l1 ?_
          intro _ _ _ hh; injection hh with _ _ _ hh; rw [hb] at hh; cases hh
    cases r with
    | NotPresent =>
      obtain ⟨k, hk, -⟩ := fault_eq p a false false 0#u32 (by decide)
      simp only
      rw [hk]
      simp only [Aeneas.Std.bind_ok, spec_ok]
      exact quiet _
    | Reserved =>
      obtain ⟨k, hk, -⟩ := fault_eq p a true true (1#u32 ||| 8#u32) (by decide)
      simp only
      rw [hk]
      simp only [Aeneas.Std.bind_ok, spec_ok]
      exact quiet _
    | Table c' =>
      obtain ⟨g0, -, -, g3, g4, g5, -⟩ := hspec
      obtain ⟨b, log', hmk, m1, m2, m3, m4, m5⟩ := marked 32#u64 g0 (.inl rfl)
      simp only
      rw [hmk]
      simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair]
      cases b
      · simp only [Bool.false_eq_true, ite_false, spec_ok]
        exact ⟨m1, by simp only [m2]; omega, by simp only; omega, fun _ => rfl⟩
      · simp only [ite_true, spec_ok]
        exact ⟨⟨g5, by simp only; omega, by simp only [g3]; exact table_aligned _,
          .inr ⟨x, e, m5, g0, g3⟩, m1, by simp only [m2]; omega, by simp only; omega, m4 rfl⟩, by omega⟩
    | Page g =>
      obtain ⟨g0, -⟩ := hspec
      simp only
      rcases arrive_eq (watched w) (log ++ [.read x (some e)]) p a x e g with ⟨-, heq⟩ | ⟨-, k, heq, -⟩
      · obtain ⟨b, log', hmk, m1, m2, m3, m4, -⟩ :=
          marked (if writes a then 96#u64 else 32#u64) g0 (by cases writes a <;> simp)
        rw [hmk] at heq
        rw [heq]
        cases b
        · simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, Bool.false_eq_true, ite_false, spec_ok]
          exact ⟨m1, by simp only [m2]; omega, by simp only; omega, fun _ => rfl⟩
        · simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, ite_true, spec_ok]
          exact ⟨m1, by simp only [m2]; omega, by simp only; omega, fun h => absurd h (m4 rfl)⟩
      · rw [heq]
        simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok]
        exact quiet _

/-- Whatever other vCPUs do to memory meanwhile, `walk` never panics and ends, after at most one read
and one compare-and-swap per level. It reads nothing but entries for `va` in tables it was led to, and
writes nothing but the accessed and dirty bits of entries it read present. When another vCPU changed an
entry first, the walk says so instead of answering from what it read. -/
theorem walk_watched (w : Others) (p : Paging) (va : U64) (a : Access) :
    walk (watched w) [] p va a ⦃ r => Watched p va a r ⦄ := by
  obtain ⟨b, hb, -⟩ := is_canonical_eq va p.la57
  unfold walk
  simp only [hb, Aeneas.Std.bind_ok]
  have empty : Sound p.cr3 va a [] := fun _ h => by cases h
  cases b
  · refine spec_ok _ |>.mpr ?_
    exact ⟨empty, by simp, by simp, by rintro ⟨_, _, _, h⟩; cases h⟩
  · obtain ⟨c, hr, h1, h2, -⟩ := root_eq p
    have hl := levels_bounds p
    simp only [ite_true, hr, Aeneas.Std.bind_ok]
    unfold walk_loop
    refine loop.spec_decr_nat (fun s : List Event × Cursor => s.2.level.val) (Watching p va a) _ _ _ ?_ ?_
    · intro s hs
      refine spec_mono (pass_watched w p va a s hs) ?_
      rintro (s' | r) h
      · exact h
      · exact h
    · exact ⟨by simp only [h2]; omega, by simp only [h2]; omega,
        by simp only [h1]; exact table_aligned _, .inl h1, empty, by simp [h2], by simp [h2],
        by rintro ⟨_, _, _, h⟩; cases h⟩

/-! ## The TLB -/

/-- SDM 5.10.2.1: `va` is in the page the entry is for. -/
def Covers (e : tlb.Entry) (va : U64) : Prop :=
  va.val / 2 ^ width e.page.size * 2 ^ width e.page.size = e.base.val

/-- SDM 5.10.1 and 5.10.2.4: the entry translates `va` under `pcid`. -/
def Answers (e : tlb.Entry) (va : U64) (pcid : U16) : Prop :=
  Covers e va ∧ (e.page.global = true ∨ e.pcid = pcid)

/-- What an invalidation drops. -/
def Drops : tlb.Flush → tlb.Entry → Prop
  | .Nothing, _ => False
  | .All, _ => True
  | .NotGlobal, e => e.page.global = false
  | .Pcid q, e => e.page.global = false ∧ e.pcid = q
  | .Page va q, e => Answers e va q
  | .PageNotGlobal va q, e => e.page.global = false ∧ Answers e va q

theorem base_eq (va k : U64) (z : Size) (hk : ∀ i < 64, bit k i = decide (i < width z)) :
    (va &&& ~~~k).val = va.val / 2 ^ width z * 2 ^ width z := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [Nat.testBit_mul_two_pow, Nat.testBit_div_two_pow, ← bit_val, bit_and]
  by_cases h : i < 64
  · rw [bit_not _ _ h, hk i h]
    by_cases h1 : width z ≤ i
    · have h2 : ¬ i < width z := by omega
      simp [h1, h2, Nat.sub_add_cancel h1, bit_val]
    · have h2 : i < width z := by omega
      simp [h1, h2]
  · have h3 := bit_ge va i (by omega)
    rw [h3]
    by_cases h1 : width z ≤ i
    · simp [Nat.sub_add_cancel h1, ← bit_val, h3]
    · simp [h1]

theorem covers_eq (e : tlb.Entry) (va : U64) :
    ∃ b, tlb.covers e va = ok b ∧ (b = true ↔ Covers e va) := by
  obtain ⟨k, hk, -, hkb⟩ := offset_spec e.page.size
  unfold tlb.covers Covers
  simp only [hk, Aeneas.Std.bind_ok, lift]
  refine ⟨_, rfl, ?_⟩
  rw [← base_eq va k _ hkb, decide_eq_true_iff]
  exact ⟨fun h => by rw [h], fun h => UScalar.eq_of_val_eq h⟩

theorem answers_eq (e : tlb.Entry) (va : U64) (q : U16) :
    ∃ b, tlb.answers e va q = ok b ∧ (b = true ↔ Answers e va q) := by
  obtain ⟨b, hb, hc⟩ := covers_eq e va
  unfold tlb.answers Answers
  simp only [hb, Aeneas.Std.bind_ok, ← hc]
  cases b <;> cases e.page.global <;> simp

/-- `drops` never panics. -/
theorem drops_eq (w : tlb.Flush) (e : tlb.Entry) :
    ∃ b, tlb.drops w e = ok b ∧ (b = true ↔ Drops w e) := by
  cases w with
  | Nothing => simp [tlb.drops, Drops]
  | All => simp [tlb.drops, Drops]
  | NotGlobal => simp [tlb.drops, Drops]
  | Pcid q => unfold tlb.drops Drops; cases hg : e.page.global <;> simp [hg]
  | Page va q => exact answers_eq e va q
  | PageNotGlobal va q =>
    obtain ⟨b, hb, h⟩ := answers_eq e va q
    unfold tlb.drops Drops
    cases hg : e.page.global <;> simp [hb, h, hg]

/-- The entry cached for the page `va` is in answers for the addresses of that page alone, under the
PCID it was cached with, or under any when it is global. -/
theorem entry_spec (va : U64) (q : U16) (g : Page) :
    tlb.entry va q g ⦃ e => e.page = g ∧ e.pcid = q ∧
      ∀ va' q', Answers e va' q' ↔
        (va'.val / 2 ^ width g.size = va.val / 2 ^ width g.size ∧ (g.global = true ∨ q = q')) ⦄ := by
  obtain ⟨k, hk, -, hkb⟩ := offset_spec g.size
  unfold tlb.entry
  simp only [hk, Aeneas.Std.bind_ok, lift, spec_ok]
  refine ⟨by simp, by simp, fun va' q' => ?_⟩
  unfold Answers Covers
  simp only [base_eq va k _ hkb]
  have : 0 < 2 ^ width g.size := Nat.two_pow_pos _
  constructor
  · rintro ⟨h1, h2⟩; exact ⟨Nat.eq_of_mul_eq_mul_right this h1, h2⟩
  · rintro ⟨h1, h2⟩; exact ⟨by rw [h1], h2⟩

/-- A cached page serves an access that the rights it was cached with permit (SDM 5.6.1), and a write
only when the dirty bit is set already (SDM 5.8). -/
theorem usable_spec (p : Paging) (g : Page) (a : Access) :
    tlb.usable p g a ⦃ b => b = true ↔
      (writes a = true → g.dirty = true) ∧ Permitted p g.writable g.user g.no_execute a ⦄ := by
  obtain ⟨b, hb, h⟩ := allows_eq p g a
  obtain ⟨k, y⟩ := a
  unfold tlb.usable writes
  cases k <;> cases hd : g.dirty <;> simp [hb, h]

open Classical in
/-- What an invalidation leaves in a slot. -/
noncomputable def left (w : tlb.Flush) : Option tlb.Entry → Option tlb.Entry
  | none => none
  | some e => if Drops w e then none else some e

theorem keep_eq (o : Option tlb.Entry) (w : tlb.Flush) : tlb.keep o w = ok (left w o) := by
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
theorem flush_spec (slots : Slice (Option tlb.Entry)) (w : tlb.Flush) :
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

/-- `lookup` never panics and ends. It finds an entry that translates `va` under `pcid`, and none only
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
theorem flush_lookup (slots : Slice (Option tlb.Entry)) (w : tlb.Flush) (va : U64) (q : U16) :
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

/-- INVLPG (SDM 5.10.4.1): nothing translates the address under the current PCID afterwards, and no
entry of its page, of any size, is found again for another address of that page, global ones under
no PCID. -/
theorem invlpg_gone (slots : Slice (Option tlb.Entry)) (va va' : U64) (q q' : U16) :
    (do let w ← tlb.invlpg va q
        let s ← tlb.flush slots w
        tlb.lookup s va' q') ⦃ r =>
      (va' = va → q' = q → r = none) ∧
      ∀ e, r = some e → Covers e va → e.page.global = false ∧ e.pcid ≠ q ⦄ := by
  unfold tlb.invlpg
  rw [Aeneas.Std.bind_ok]
  refine spec_mono (flush_lookup slots (.Page va q) va' q') ?_
  rintro r ⟨h1, -⟩
  refine ⟨fun hv hq => ?_, fun e he hc => ?_⟩
  · subst hv; subst hq
    cases r with
    | none => rfl
    | some e => obtain ⟨h2, -, h3⟩ := h1 e rfl; exact absurd h3 h2
  · obtain ⟨h2, -⟩ := h1 e he
    constructor
    · cases hg : e.page.global
      · rfl
      · exact absurd ⟨hc, .inl hg⟩ h2
    · intro hq; exact h2 ⟨hc, .inr hq⟩

/-- SDM 5.10.1: CR3's bits 11:0 with CR4.PCIDE, 0 without. -/
def Pcid (cr3 cr4 : U64) : Nat := if bit cr4 17 = true then cr3.val % 4096 else 0

theorem current_pcid_eq (cr3 cr4 : U64) : ∃ q, tlb.current_pcid cr3 cr4 = ok q ∧ q.val = Pcid cr3 cr4 := by
  have b := test_eq cr4 131072#u64 17 (by decide) (by decide)
  have hm : (cr3 &&& 4095#u64).val = cr3.val % 4096 := by
    simpa using Nat.and_two_pow_sub_one_eq_mod cr3.val 12
  unfold tlb.current_pcid Pcid
  simp only [cr4_pcide_eq, lift, Aeneas.Std.bind_ok, b]
  cases bit cr4 17
  · exact ⟨0#u16, by simp, by simp⟩
  · refine ⟨UScalar.cast .U16 (cr3 &&& 4095#u64), by simp, ?_⟩
    have : cr3.val % 4096 < 4096 := Nat.mod_lt _ (by decide)
    simp only [ite_true]
    rw [UScalar.cast_val_eq, hm]
    exact Nat.mod_eq_of_lt (by simp [UScalarTy.numBits]; omega)

/-- MOV to CR3 (SDM 5.10.4.1): the new PCID's entries go, except global ones, unless CR4.PCIDE and the
operand's bit 63 are set. -/
theorem mov_cr3_spec (source cr4 : U64) :
    tlb.mov_cr3 source cr4 ⦃ w => ∀ e, Drops w e ↔
      ¬ (bit cr4 17 = true ∧ bit source 63 = true) ∧ e.page.global = false ∧
        e.pcid.val = Pcid source cr4 ⦄ := by
  have b := test_ne cr4 131072#u64 17 (by decide) (by decide)
  obtain ⟨q, hq, hqv⟩ := current_pcid_eq source cr4
  obtain ⟨t, ht, htv⟩ := shr_spec source 63#i32 63 rfl (by decide)
  have h63 : (t != 0#u64) = bit source 63 := by
    have h1 : bit source 63 = decide (t.val % 2 = 1) := by
      rw [bit_val, Nat.testBit_eq_decide_div_mod_eq, ← htv]
    have h2 : source.val < 2 ^ 64 := by scalar_tac
    have h3 : t.val < 2 := by omega
    rw [h1]
    have h4 : t = 0#u64 ↔ t.val = 0 := ⟨fun h => by rw [h]; rfl, fun h => UScalar.eq_of_val_eq h⟩
    by_cases h5 : t.val = 0
    · simp [h4.mpr h5]
    · have h6 : t.val = 1 := by omega
      have h7 : ¬ t = 0#u64 := fun h => h5 (h4.mp h)
      simp [h6, h7]
  have hpc : ∀ e : tlb.Entry, e.pcid = q ↔ e.pcid.val = Pcid source cr4 := by
    intro e; rw [← hqv]; exact ⟨fun h => by rw [h], fun h => UScalar.eq_of_val_eq h⟩
  unfold tlb.mov_cr3
  simp only [cr4_pcide_eq, lift, Aeneas.Std.bind_ok, b, ht, h63, hq]
  cases bit cr4 17 <;> cases bit source 63 <;> simp [Drops, hpc]

/-- After a MOV to CR3 without bit 63, only global entries translate under the new PCID. -/
theorem mov_cr3_gone (slots : Slice (Option tlb.Entry)) (source cr4 va : U64) (q : U16)
    (hq : q.val = Pcid source cr4) (h63 : bit source 63 = false) :
    (do let w ← tlb.mov_cr3 source cr4
        let s ← tlb.flush slots w
        tlb.lookup s va q) ⦃ r => ∀ e, r = some e → e.page.global = true ⦄ := by
  obtain ⟨w, hw, hd⟩ := run_ok (mov_cr3_spec source cr4)
  rw [hw, Aeneas.Std.bind_ok]
  refine spec_mono (flush_lookup slots w va q) ?_
  rintro r ⟨h1, -⟩ e he
  obtain ⟨h2, -, -, h3⟩ := h1 e he
  cases hg : e.page.global
  · have h4 : e.pcid = q := by rcases h3 with h | h; · rw [hg] at h; cases h
                               · exact h
    exact absurd ((hd e).mpr ⟨by simp [h63], hg, by rw [h4, hq]⟩) h2
  · rfl

/-- MOV to CR4 (SDM 5.10.4.1, APM 5.5.3): everything goes when PSE, PAE or PGE changes, PCIDE is
cleared, or SMEP or PKE is set. Otherwise nothing does. -/
theorem mov_cr4_spec (old new : U64) :
    tlb.mov_cr4 old new ⦃ w => ∀ e, Drops w e ↔
      (bit old 4 ≠ bit new 4 ∨ bit old 5 ≠ bit new 5 ∨ bit old 7 ≠ bit new 7 ∨
        (bit old 17 = true ∧ bit new 17 = false) ∨
        (bit old 20 = false ∧ bit new 20 = true) ∨ (bit old 22 = false ∧ bit new 22 = true)) ⦄ := by
  have e1 : (128#u64 ||| 32#u64 ||| 16#u64) = 176#u64 := by decide
  have e2 : (1048576#u64 ||| 4194304#u64) = 5242880#u64 := by decide
  have m1 : ∀ i < 64, bit 176#u64 i = decide (i = 4 ∨ i = 5 ∨ i = 7) := by decide
  have m2 : ∀ i < 64, bit 5242880#u64 i = decide (i = 20 ∨ i = 22) := by decide
  have t1 : ((old ^^^ new) &&& 176#u64) = 0#u64 ↔
      (bit old 4 = bit new 4 ∧ bit old 5 = bit new 5 ∧ bit old 7 = bit new 7) := by
    rw [and_zero]
    constructor
    · intro h
      have h4 := h 4 (by decide) (by decide)
      have h5 := h 5 (by decide) (by decide)
      have h7 := h 7 (by decide) (by decide)
      rw [bit_xor] at h4 h5 h7
      simp at h4 h5 h7
      exact ⟨h4, h5, h7⟩
    · rintro ⟨h4, h5, h7⟩ i hi hm
      rw [m1 i hi] at hm
      simp at hm
      rcases hm with h | h | h <;> subst h <;> rw [bit_xor] <;> simp [h4, h5, h7]
  have t2 : ((old ^^^ new) &&& old &&& 131072#u64) = 0#u64 ↔ ¬ (bit old 17 = true ∧ bit new 17 = false) := by
    rw [test_eq _ _ 17 (by decide) (by decide), bit_and, bit_xor]
    cases bit old 17 <;> cases bit new 17 <;> simp
  have t3 : ((old ^^^ new) &&& new &&& 5242880#u64) = 0#u64 ↔
      ¬ (bit old 20 = false ∧ bit new 20 = true) ∧ ¬ (bit old 22 = false ∧ bit new 22 = true) := by
    rw [and_zero]
    constructor
    · intro h
      have h1 := h 20 (by decide) (by decide)
      have h2 := h 22 (by decide) (by decide)
      rw [bit_and, bit_xor] at h1 h2
      constructor
      · rintro ⟨h3, h4⟩; rw [h3, h4] at h1; cases h1
      · rintro ⟨h3, h4⟩; rw [h3, h4] at h2; cases h2
    · rintro ⟨h1, h2⟩ i hi hm
      rw [m2 i hi] at hm
      simp at hm
      rw [bit_and, bit_xor]
      rcases hm with h | h <;> subst h
      · revert h1; cases bit old 20 <;> cases bit new 20 <;> simp
      · revert h2; cases bit old 22 <;> cases bit new 22 <;> simp
  unfold tlb.mov_cr4
  simp only [cr4_pge_eq, cr4_pae_eq, cr4_pse_eq, cr4_pcide_eq, cr4_smep_eq, cr4_pke_eq, lift,
    Aeneas.Std.bind_ok, e1, e2, bne_iff_ne, ne_eq, t1, t2, t3]
  split
  · rename_i h
    rw [spec_ok]; intro e; simp only [Drops, true_iff]
    by_contra hn
    simp only [not_or, not_not] at hn
    exact h ⟨hn.1, hn.2.1, hn.2.2.1⟩
  · rename_i h1
    split
    · rename_i h
      rw [spec_ok]; intro e; simp only [Drops, true_iff]
      exact .inr (.inr (.inr (.inl (not_not.mp h))))
    · rename_i h2
      split
      · rename_i h
        rw [spec_ok]; intro e; simp only [Drops, true_iff]
        by_contra hn
        simp only [not_or] at hn
        exact h ⟨hn.2.2.2.2.1, hn.2.2.2.2.2⟩
      · rename_i h3
        rw [spec_ok]; intro e; simp only [Drops, false_iff]
        have h1 := not_not.mp h1
        have h2 := not_not.mp h2
        have h3 := not_not.mp h3
        rintro (h | h | h | h | h | h)
        · exact h h1.1
        · exact h h1.2.1
        · exact h h1.2.2
        · exact h2 h
        · exact h3.1 h
        · exact h3.2 h

/-- MOV to CR0 (SDM 5.10.4.1, APM 5.5.3): everything goes when PG changes. -/
theorem mov_cr0_spec (old new : U64) :
    tlb.mov_cr0 old new ⦃ w => ∀ e, Drops w e ↔ bit old 31 ≠ bit new 31 ⦄ := by
  have t := test_ne (old ^^^ new) 2147483648#u64 31 (by decide) (by decide)
  unfold tlb.mov_cr0
  simp only [cr0_pg_eq, lift, Aeneas.Std.bind_ok, t, bit_xor]
  cases bit old 31 <;> cases bit new 31 <;> simp [Drops]

/-- INVPCID (SDM volume 2A and 5.10.4.1): which operands are a #GP(0), and what each type drops. -/
theorem invpcid_spec (kind low va cr4 : U64) (la57 : Bool) :
    tlb.invpcid kind low va cr4 la57 ⦃ r =>
      (r = none ↔ 3 < kind.val ∨ 4095 < low.val ∨
        (kind.val < 2 ∧ bit cr4 17 = false ∧ low.val ≠ 0) ∨ (kind.val = 0 ∧ ¬ Canonical va la57)) ∧
      ∀ w, r = some w → ∀ e, Drops w e ↔
        (kind.val = 0 ∧ e.page.global = false ∧ Covers e va ∧ e.pcid.val = low.val) ∨
        (kind.val = 1 ∧ e.page.global = false ∧ e.pcid.val = low.val) ∨ kind.val = 2 ∨
        (kind.val = 3 ∧ e.page.global = false) ⦄ := by
  have b := test_eq cr4 131072#u64 17 (by decide) (by decide)
  obtain ⟨c, hc, hcan⟩ := is_canonical_eq va la57
  unfold tlb.invpcid
  by_cases h3 : kind > 3#u64
  · have : 3 < kind.val := by scalar_tac
    simp [h3, this]
  have h3' : ¬ 3 < kind.val := by scalar_tac
  by_cases hl : low > 4095#u64
  · have : 4095 < low.val := by scalar_tac
    simp [h3, hl, this]
  have hl' : ¬ 4095 < low.val := by scalar_tac
  have k2 : kind = 2#u64 ↔ kind.val = 2 := by constructor <;> intro h <;> scalar_tac
  have k3 : kind = 3#u64 ↔ kind.val = 3 := by constructor <;> intro h <;> scalar_tac
  have k1 : kind = 1#u64 ↔ kind.val = 1 := by constructor <;> intro h <;> scalar_tac
  have l0 : low = 0#u64 ↔ low.val = 0 := by constructor <;> intro h <;> scalar_tac
  have hcast : (UScalar.cast .U16 low : U16).val = low.val := by
    rw [UScalar.cast_val_eq]
    exact Nat.mod_eq_of_lt (by simp [UScalarTy.numBits]; omega)
  have hpc : ∀ e : tlb.Entry, e.pcid = UScalar.cast .U16 low ↔ e.pcid.val = low.val := by
    intro e; rw [← hcast]; exact ⟨fun h => by rw [h], fun h => UScalar.eq_of_val_eq h⟩
  have four : kind.val = 0 ∨ kind.val = 1 ∨ kind.val = 2 ∨ kind.val = 3 := by omega
  simp only [h3, hl, ite_false, cr4_pcide_eq, lift, Aeneas.Std.bind_ok, b, k1, k2, k3, hc, bne_iff_ne,
    ne_eq, l0]
  rcases four with h | h | h | h
  · simp only [h, hl']
    cases bit cr4 17 <;> by_cases hz : low.val = 0 <;> cases c <;> simp [hz, ← hcan, Drops] <;>
      intro e <;> simp only [Answers, hpc] <;> cases e.page.global <;> simp [hz]
  · simp only [h, hl']
    cases bit cr4 17 <;> by_cases hz : low.val = 0 <;> simp [hz, Drops, hpc]
  · simp [h, hl', Drops]
  · simp [h, hl', Drops]

end simee.x86walk
