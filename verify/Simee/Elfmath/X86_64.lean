/-
Proofs about `crates/emu-elfmath`'s `x86_64.rs`, the x86-64 half of a loader's arithmetic
(docs/verification.md).
-/
import Simee.Elfmath.Arm64

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

/-- `plus` never panics. It returns `base + addend` exactly, and `None` only when that is below 0
or past 2^64. -/
theorem plus_spec (base : U64) (addend : I64) :
    x86_64.plus base addend ⦃ r => match r with
      | some v => (v.val : Int) = base.val + addend.val
      | none => (base.val : Int) + addend.val < 0 ∨ 2 ^ 64 ≤ (base.val : Int) + addend.val ⦄ := by
  unfold x86_64.plus
  rw [max_eq]
  step*
  all_goals simp_all
  all_goals scalar_tac

/-- `pc32` never panics. A word it returns is the distance `target + addend - place` modulo 2^32,
and that distance is one a signed 32-bit number has. It answers `None` only when the sum passes 64
bits or the distance needs more than 32. -/
theorem pc32_spec (target : U64) (addend : I64) (place : U64) :
    x86_64.pc32 target addend place ⦃ r => match r with
      | some w => (w.val : Int) = ((target.val : Int) + addend.val - place.val) % 2 ^ 32 ∧
          -2 ^ 31 ≤ (target.val : Int) + addend.val - place.val ∧
          (target.val : Int) + addend.val - place.val < 2 ^ 31
      | none => (target.val : Int) + addend.val < 0 ∨ 2 ^ 64 ≤ (target.val : Int) + addend.val ∨
          (target.val : Int) + addend.val - place.val < -2 ^ 31 ∨
          2 ^ 31 ≤ (target.val : Int) + addend.val - place.val ⦄ := by
  unfold x86_64.pc32
  obtain ⟨o, hr, ho⟩ := run_ok (plus_spec target addend)
  simp only [hr, Aeneas.Std.bind_ok]
  rcases o with _ | t
  · simp only [spec_ok]
    simp only at ho
    omega
  · simp only [x86_64.FORWARD]
    simp only at ho
    step*
    all_goals simp_all
    all_goals scalar_tac

/-- `dtpoff` never panics. It returns `value + addend` exactly, when that is in `0..=size`, and
`None` otherwise. -/
theorem dtpoff_spec (value : U64) (addend : I64) (size : U64) :
    x86_64.dtpoff value addend size ⦃ r => match r with
      | some v => (v.val : Int) = value.val + addend.val ∧ v.val ≤ size.val
      | none => (value.val : Int) + addend.val < 0 ∨ 2 ^ 64 ≤ (value.val : Int) + addend.val ∨
          size.val < (value.val : Int) + addend.val ⦄ := by
  unfold x86_64.dtpoff
  obtain ⟨o, hr, ho⟩ := run_ok (plus_spec value addend)
  simp only [hr, Aeneas.Std.bind_ok]
  rcases o with _ | v
  · simp only [spec_ok]
    simp only at ho
    omega
  · simp only at ho
    by_cases h : v ≤ size
    · simp [h, spec_ok]
      scalar_tac
    · simp [h, spec_ok]
      scalar_tac

/-- `start_plus` never panics. It returns `start + value + addend` exactly, and `None` only when
that is below 0 or past 2^64, whatever the order of the steps inside. -/
theorem start_plus_spec (start value : U64) (addend : I64) :
    x86_64.start_plus start value addend ⦃ r => match r with
      | some v => (v.val : Int) = start.val + value.val + addend.val
      | none => (start.val : Int) + value.val + addend.val < 0 ∨
          2 ^ 64 ≤ (start.val : Int) + value.val + addend.val ⦄ := by
  unfold x86_64.start_plus
  rw [max_eq]
  by_cases h : addend ≥ 0#i64
  · simp only [h, ite_true]
    step*
    · refine spec_mono (plus_spec _ addend) ?_
      intro r hr
      cases r <;> simp_all
  · step*
    all_goals simp_all
    all_goals scalar_tac

/-- `tpoff` never panics. It returns a word that is `start + value + addend - area` modulo 2^64,
when `start + value + addend` is in `0..=area` and exact, and `None` otherwise: a variable below 0
or past the area, or a sum that doesn't fit in 64 bits, is the file's mistake. -/
theorem tpoff_spec (start area value : U64) (addend : I64) :
    x86_64.tpoff start area value addend ⦃ r => match r with
      | some w => 0 ≤ (start.val : Int) + value.val + addend.val ∧
          (start.val : Int) + value.val + addend.val ≤ area.val ∧
          (w.val : Int) = ((start.val : Int) + value.val + addend.val - area.val) % 2 ^ 64
      | none => (start.val : Int) + value.val + addend.val < 0 ∨
          area.val < (start.val : Int) + value.val + addend.val ∨
          2 ^ 64 ≤ (start.val : Int) + value.val + addend.val ⦄ := by
  unfold x86_64.tpoff
  obtain ⟨o, hr, ho⟩ := run_ok (start_plus_spec start value addend)
  simp only [hr, Aeneas.Std.bind_ok]
  rcases o with _ | t
  · simp only [spec_ok]
    simp only at ho
    omega
  · simp only at ho
    rw [max_eq]
    step*
    all_goals simp_all
    all_goals scalar_tac

/-- `kind` never panics. It names exactly the ten relocation types of Android's x86-64 libraries
(0, 1, 2, 6, 7, 8, 16, 17, 18 and 37) and no other. -/
theorem kind_spec (t : U32) :
    x86_64.kind t ⦃ r => (r ≠ none ↔
      (t.val = 0 ∨ t.val = 1 ∨ t.val = 2 ∨ t.val = 6 ∨ t.val = 7 ∨ t.val = 8 ∨ t.val = 16 ∨
        t.val = 17 ∨ t.val = 18 ∨ t.val = 37)) ⦄ := by
  unfold x86_64.kind
  have e0 : ((0#32#uscalar : U32)).val = 0 := rfl
  have e1 : ((1#32#uscalar : U32)).val = 1 := rfl
  have e2 : ((2#32#uscalar : U32)).val = 2 := rfl
  have e6 : ((6#32#uscalar : U32)).val = 6 := rfl
  have e7 : ((7#32#uscalar : U32)).val = 7 := rfl
  have e8 : ((8#32#uscalar : U32)).val = 8 := rfl
  have e16 : ((16#32#uscalar : U32)).val = 16 := rfl
  have e17 : ((17#32#uscalar : U32)).val = 17 := rfl
  have e18 : ((18#32#uscalar : U32)).val = 18 := rfl
  have e37 : ((37#32#uscalar : U32)).val = 37 := rfl
  split <;> simp_all

/-- The `e_machine` a file of `m` has: 183 for arm64, 62 for x86-64. -/
def code_of : x86_64.Machine → Nat
  | .Arm64 => 183
  | .X86_64 => 62

/-- `machine_code` never panics and names the `e_machine` of the machine's files. -/
theorem machine_code_spec (m : x86_64.Machine) :
    x86_64.machine_code m ⦃ r => r.val = code_of m ⦄ := by
  unfold x86_64.machine_code
  cases m <;> simp [x86_64.EM_AARCH64, x86_64.EM_X86_64, code_of]

/-- `machine_of` never panics, and answers a machine exactly when the number is that machine's. -/
theorem machine_of_spec (e : U16) :
    x86_64.machine_of e ⦃ r => match r with
      | some m => e.val = code_of m
      | none => e.val ≠ 62 ∧ e.val ≠ 183 ⦄ := by
  unfold x86_64.machine_of
  simp only [x86_64.EM_AARCH64, x86_64.EM_X86_64]
  step*
  all_goals simp_all [code_of]

/-- `header_ok` never panics. It accepts exactly a 64-bit (class 2) little-endian (1) version 1
shared object (3) whose `e_machine` is the wanted machine's: a file of the other CPU is refused
whatever else it says. -/
theorem header_ok_spec (wanted : x86_64.Machine) (cls data version : U8) (e_type e_machine : U16) :
    x86_64.header_ok wanted cls data version e_type e_machine ⦃ r =>
      r = true ↔ (cls.val = 2 ∧ data.val = 1 ∧ version.val = 1 ∧ e_type.val = 3 ∧
        e_machine.val = code_of wanted) ⦄ := by
  unfold x86_64.header_ok
  by_cases h1 : cls = 2#u8
  · by_cases h2 : data = 1#u8
    · by_cases h3 : version = 1#u8
      · by_cases h4 : e_type = 3#u16
        · simp only [h1, h2, h3, h4, ite_true]
          obtain ⟨c, hc, hcv⟩ := run_ok (machine_code_spec wanted)
          simp only [hc, Aeneas.Std.bind_ok, spec_ok]
          have : (e_machine = c) ↔ e_machine.val = code_of wanted := by
            rw [← hcv]; constructor
            · intro h; rw [h]
            · intro h; exact UScalar.eq_of_val_eq h
          simp only [decide_eq_true_eq, this]
          simp
        · have h4' : ¬ e_type.val = 3 := fun h => h4 (UScalar.eq_of_val_eq (by simpa using h))
          simp [h4', spec_ok]
      · have h3' : ¬ version.val = 1 := fun h => h3 (UScalar.eq_of_val_eq (by simpa using h))
        simp [h3', spec_ok]
    · have h2' : ¬ data.val = 1 := fun h => h2 (UScalar.eq_of_val_eq (by simpa using h))
      simp [h2', spec_ok]
  · have h1' : ¬ cls.val = 2 := fun h => h1 (UScalar.eq_of_val_eq (by simpa using h))
    simp [h1', spec_ok]

/-- A file of the other machine is refused: when `header_ok` accepts, `machine_of` names the
machine that was asked for. -/
theorem header_ok_machine (wanted : x86_64.Machine) (cls data version : U8) (e_type e_machine : U16)
    (h : x86_64.header_ok wanted cls data version e_type e_machine = ok true) :
    x86_64.machine_of e_machine = ok (some wanted) := by
  obtain ⟨r, hr, hm⟩ := run_ok (header_ok_spec wanted cls data version e_type e_machine)
  rw [h] at hr
  have hrt : true = r := by simpa using hr
  subst hrt
  obtain ⟨-, -, -, -, he⟩ := hm.mp rfl
  unfold x86_64.machine_of
  simp only [x86_64.EM_AARCH64, x86_64.EM_X86_64]
  cases wanted <;> simp_all [code_of]

/-- `slot32` never panics. A place it returns is the one asked for, a multiple of 4, and all four
bytes are in a segment of variables (writable). -/
theorem slot32_spec (segments : Slice image.Segment) (at_ : U64) :
    x86_64.slot32 segments at_ ⦃ r => match r with
      | some s => s.at = at_ ∧ at_.val % 4 = 0 ∧
          ∃ g ∈ segments.val, g.kind = .Variable ∧ Has g false at_.val 4
      | none => True ⦄ := by
  unfold x86_64.slot32
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec at_ (y := 4#u64) (by simp))
  have hmv' : m.val = at_.val % 4 := by simpa using hmv
  simp only [hm, Aeneas.Std.bind_ok]
  by_cases h0 : m = 0#u64
  · have h4 : at_.val % 4 = 0 := by rw [← hmv', h0]; rfl
    simp only [h0, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run segments at_ 4#u64 false with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh⟩
    · simp [hr]
    · simp only [hr, hs, Aeneas.Std.bind_ok]
      cases hk : s.kind
      · simp [spec_ok]
      · simp only [Aeneas.Std.bind_ok, ↓reduceIte, spec_ok]
        exact ⟨trivial, h4, s, hmem, hk, by simpa using hh⟩
      · simp [spec_ok]
  · simp [h0, spec_ok]

/-- `entry` never panics. An entry it returns is the byte asked for, and the file has that byte in
a segment of code. -/
theorem entry_spec (segments : Slice image.Segment) (at_ : U64) :
    x86_64.entry segments at_ ⦃ r => match r with
      | some e => e.at = at_ ∧ ∃ g ∈ segments.val, g.kind = .Code ∧ Has g true at_.val 1
      | none => True ⦄ := by
  unfold x86_64.entry
  rcases holder_run segments at_ 1#u64 true with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh⟩
  · simp [hr]
  · simp only [hr, hs, Aeneas.Std.bind_ok]
    cases hk : s.kind
    · simp [spec_ok]
    · simp [spec_ok]
    · simp only [Aeneas.Std.bind_ok, ↓reduceIte, spec_ok]
      exact ⟨trivial, s, hmem, hk, by simpa using hh⟩

/-- `mapped_entry` never panics. An entry it returns is `value - base`, for a `value` that is not
below the `base`, and is one `entry` gives. -/
theorem mapped_entry_spec (segments : Slice image.Segment) (base value : U64) :
    x86_64.mapped_entry segments base value ⦃ r => match r with
      | some e => base.val ≤ value.val ∧ e.at.val = value.val - base.val ∧
          ∃ g ∈ segments.val, g.kind = .Code ∧ Has g true e.at.val 1
      | none => True ⦄ := by
  unfold x86_64.mapped_entry
  by_cases h : value < base
  · simp [h, spec_ok]
  · simp only [h, ite_false]
    obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := value) (y := base) (by scalar_tac))
    simp only [hd, Aeneas.Std.bind_ok]
    refine spec_mono (entry_spec segments d) ?_
    intro r hr
    cases r with
    | none => trivial
    | some e =>
      obtain ⟨h1, h2⟩ := hr
      have hv : e.at.val = value.val - base.val := by rw [h1]; scalar_tac
      refine ⟨by scalar_tac, hv, ?_⟩
      rw [h1]; exact h2

end simee.elfmath
