/-
Proofs about `crates/emu-x86math`'s `points.rs`, a block's point table (docs/verification.md).

`view e` is the bytes `Encoded::as_slice` gives. The proofs say what each writer appends to them,
and that the reader beside it, met with those bytes anywhere in a table, returns what was written.
-/
import Aeneas
import Simee.X86math.Code.Funs

open Aeneas Aeneas.Std Result WP

set_option maxRecDepth 4096

namespace simee.x86math

open core.result.Result (Ok Err)

/-- Takes a match on a known `Result`, and a pattern on a known tuple, apart. -/
local macro "red" : tactic => `(tactic| simp only [uncurry_apply_pair, bind_ok])

/-- A call that returns with `p` equals a value with `p`. -/
theorem spec_imp_exists {α : Type} {m : Result α} {p : α → Prop} (h : m ⦃ r => p r ⦄) : ∃ y, m = ok y ∧ p y := by
  have h2 := h
  obtain ⟨y, hy⟩ : ∃ y, m = ok y := by
    cases m using Result.cases
    all_goals simp_all
  subst hy
  exact ⟨y, rfl, by simpa using h2⟩

theorem u16_max : (core.num.U16.MAX).val = 65535 := by simp [core.num.U16.MAX, U16.rMax]
theorem u32_max : (core.num.U32.MAX).val = 4294967295 := by simp [core.num.U32.MAX, U32.rMax]
theorem u16_rmax : U16.rMax = 65535 := by simp [U16.rMax]
theorem u32_rmax : U32.rMax = 4294967295 := by simp [U32.rMax]
theorem u32_gt (a b : U32) : a > b ↔ b.val < a.val := by scalar_tac
theorem u32_gt_255 (a : U32) : a > 255#u32 ↔ 255 < a.val := by scalar_tac
theorem u8_ge_128 (a : U8) : a ≥ 128#u8 ↔ 128 ≤ a.val := by scalar_tac

/-! ## Any bytes -/

/-- What every reader promises for any bytes: it ends inside them, `n` bytes on at least. -/
def Inside (bytes : Slice U8) (at' : Usize) (n : Nat) (next : Usize) : Prop :=
  at'.val + n ≤ next.val ∧ next.val ≤ bytes.val.length

theorem read_u8_any (bytes : Slice U8) (at' : Usize) :
    points.read_u8 bytes at' ⦃ r => ∀ b next, r = Ok (b, next) → Inside bytes at' 1 next ⦄ := by
  unfold points.read_u8 Inside
  step*

theorem read_u32_any (bytes : Slice U8) (at' : Usize) :
    points.read_u32 bytes at' ⦃ r => ∀ v next, r = Ok (v, next) → Inside bytes at' 4 next ⦄ := by
  unfold points.read_u32 Inside
  step*

theorem read_step_any (bytes : Slice U8) (at' : Usize) (far : Bool) :
    points.read_step bytes at' far ⦃ r => ∀ v next, r = Ok (v, next) → Inside bytes at' 1 next ⦄ := by
  unfold points.read_step
  split
  · apply spec_mono (read_u32_any bytes at')
    intro r hr v next e
    have := hr v next e
    unfold Inside at *
    omega
  · step with read_u8_any as ⟨r, hr⟩
    cases r with
    | Ok p =>
      obtain ⟨b, n⟩ := p
      have := hr b n rfl
      step*
    | Err x => simp

theorem read_guest_any (bytes : Slice U8) (at' : Usize) (prev : U16) (step : U8) (h : at'.val ≤ bytes.val.length) :
    points.read_guest bytes at' prev step ⦃ r => ∀ v next, r = Ok (v, next) → Inside bytes at' 0 next ⦄ := by
  unfold points.read_guest
  split
  · have hs : step.val < 15 := by scalar_tac
    step as ⟨i, hi⟩
    have hi : i.val = step.val := by simp [hi]
    step as ⟨i1, hi1⟩
    · rw [u16_max]; omega
    rw [u16_rmax] at hi1
    split
    · simp
    · have : prev.val ≤ i1.val := by scalar_tac
      have hm : U16.max = 65535 := by simp [U16.max_eq]
      step as ⟨i2, hi2⟩
      have hi2 : i2.val = step.val := by simp [hi2]
      step as ⟨i3, hi3⟩
      rintro v next e
      cases e
      unfold Inside
      omega
  · unfold Inside
    step*

theorem read_operand_any (bytes : Slice U8) (at' : Usize) :
    points.read_operand bytes at' ⦃ r => ∀ a size long next, r = Ok (a, size, long, next) → Inside bytes at' 1 next ⦄ := by
  unfold points.read_operand
  step with read_u8_any as ⟨r, hr⟩
  cases r with
  | Ok p =>
    obtain ⟨o, n⟩ := p
    have h1 := hr o n rfl
    red
    split
    · simp
    step as ⟨i, hi⟩
    step as ⟨l, hl⟩
    have (f : U8 → Result (core.result.Result (U8 × U8 × Bool × Usize) points.PointError))
        (P : core.result.Result (U8 × U8 × Bool × Usize) points.PointError → Prop) (h : ∀ x, f x ⦃ r => P r ⦄) :
        (do
          let size ← if l = 0#u8 then ok 1#u8 else if l = 1#u8 then ok 2#u8 else if l = 2#u8 then ok 4#u8 else ok 8#u8
          f size) ⦃ r => P r ⦄ := by
      split
      · simp only [bind_ok]; exact h _
      split
      · simp only [bind_ok]; exact h _
      split <;> (simp only [bind_ok]; exact h _)
    apply this
    intro size
    step as ⟨i1, hi1⟩
    rintro a size long next e
    cases e
    exact h1
  | Err x => simp

theorem read_register_any (bytes : Slice U8) (at' : Usize) :
    points.read_register bytes at' ⦃ r => ∀ a b size next, r = Ok (a, b, size, next) → Inside bytes at' 1 next ⦄ := by
  unfold points.read_register
  step with read_operand_any as ⟨r, hr⟩
  cases r with
  | Ok p =>
    obtain ⟨a, size, long, n⟩ := p
    have h1 := hr a size long n rfl
    red
    split
    · simp
    step with read_u8_any as ⟨r1, hr1⟩
    cases r1 with
    | Ok p =>
      obtain ⟨b, n1⟩ := p
      have h2 := hr1 b n1 rfl
      red
      split
      · simp
      simp only [spec_ok]
      intro a' b' size' next e
      cases e
      unfold Inside at *
      omega
    | Err x => simp
  | Err x => simp

theorem read_constant_any (bytes : Slice U8) (at' : Usize) :
    points.read_constant bytes at' ⦃ r => ∀ a v size next, r = Ok (a, v, size, next) → Inside bytes at' 1 next ⦄ := by
  unfold points.read_constant
  step with read_operand_any as ⟨r, hr⟩
  cases r with
  | Ok p =>
    obtain ⟨a, size, long, n⟩ := p
    have h1 := hr a size long n rfl
    red
    split
    · step with read_u32_any as ⟨r1, hr1⟩
      cases r1 with
      | Ok p =>
        obtain ⟨v, n1⟩ := p
        have h2 := hr1 v n1 rfl
        have := v.hBounds
        unfold Inside at *
        red
        step with UScalar.hcast_inBounds_spec as ⟨i, hi⟩
        step as ⟨i1, hi1⟩
        step as ⟨i2, hi2⟩
        intro a' v' size' next e
        cases e
        omega
      | Err x => simp
    · step with read_u8_any as ⟨r1, hr1⟩
      cases r1 with
      | Ok p =>
        obtain ⟨v, n1⟩ := p
        have h2 := hr1 v n1 rfl
        have := v.hBounds
        unfold Inside at *
        red
        step with UScalar.hcast_inBounds_spec as ⟨i, hi⟩
        step as ⟨i1, hi1⟩
        intro a' v' size' next e
        cases e
        omega
      | Err x => simp
  | Err x => simp

theorem read_flags_any (bytes : Slice U8) (at' : Usize) (kind : U8) (h : at'.val ≤ bytes.val.length) :
    points.read_flags bytes at' kind ⦃ r => ∀ f next, r = Ok (f, next) → Inside bytes at' 0 next ⦄ := by
  have reg : ∀ (g : U8 → U8 → U8 → points.FlagsAt),
      (do
        let r ← points.read_register bytes at'
        match r with
        | Ok t => uncurry (fun a => uncurry fun b => uncurry fun size e => ok (Ok (g a b size, e))) t
        | Err x => ok (Err x)) ⦃ r => ∀ f next, r = Ok (f, next) → Inside bytes at' 0 next ⦄ := by
    intro g
    step with read_register_any as ⟨r, hr⟩
    cases r with
    | Ok p =>
      obtain ⟨a, b, size, n⟩ := p
      have := hr a b size n rfl
      simp only [uncurry_apply_pair, spec_ok]
      rintro f next e
      cases e
      unfold Inside at *
      omega
    | Err x => simp
  have con : ∀ (g : U8 → I32 → U8 → points.FlagsAt),
      (do
        let r ← points.read_constant bytes at'
        match r with
        | Ok t => uncurry (fun a => uncurry fun b => uncurry fun size e => ok (Ok (g a b size, e))) t
        | Err x => ok (Err x)) ⦃ r => ∀ f next, r = Ok (f, next) → Inside bytes at' 0 next ⦄ := by
    intro g
    step with read_constant_any as ⟨r, hr⟩
    cases r with
    | Ok p =>
      obtain ⟨a, b, size, n⟩ := p
      have := hr a b size n rfl
      simp only [uncurry_apply_pair, spec_ok]
      rintro f next e
      cases e
      unfold Inside at *
      omega
    | Err x => simp
  unfold points.read_flags
  split
  · simp only [spec_ok]; rintro f next e; cases e; unfold Inside; omega
  split
  · simp only [spec_ok]; rintro f next e; cases e; unfold Inside; omega
  split
  · exact reg _
  split
  · exact reg _
  split
  · step with read_operand_any as ⟨r, hr⟩
    cases r with
    | Ok p =>
      obtain ⟨a, size, long, n⟩ := p
      have := hr a size long n rfl
      red
      split
      · simp
      · simp only [spec_ok]
        rintro f next e
        cases e
        unfold Inside at *
        omega
    | Err x => simp
  split
  · exact con _
  split
  · exact con _
  · exact con _

/-- `next_point` never panics, whatever the bytes, the offset and the point before: it returns an
error, or a point at or after the one before, at least 2 bytes on and inside the table. -/
theorem next_point_any (bytes : Slice U8) (at' : Usize) (prev : points.Previous) :
    points.next_point bytes at' prev ⦃ r => ∀ p next, r = Ok (p, next) →
      Inside bytes at' 2 next ∧ prev.host.val ≤ p.host.val ⦄ := by
  unfold points.next_point
  step with read_u8_any as ⟨r, hr⟩
  cases r with
  | Err x => simp
  | Ok p =>
    obtain ⟨head, a1⟩ := p
    have h1 := hr head a1 rfl
    red
    step with read_step_any as ⟨r1, hr1⟩
    cases r1 with
    | Err x => simp
    | Ok p =>
      obtain ⟨st, a2⟩ := p
      have h2 := hr1 st a2 rfl
      red
      step as ⟨i, hi⟩
      · rw [u32_max]; scalar_tac
      split
      · simp
      rename_i hfar
      have hfar : st.val ≤ i.val := by scalar_tac
      rw [u32_rmax] at hi
      step as ⟨i1, hi1⟩
      step as ⟨i2, hi2⟩
      step with read_guest_any bytes a2 prev.guest i2 h2.2 as ⟨r2, hr2⟩
      cases r2 with
      | Err x => simp
      | Ok p =>
        obtain ⟨guest, a3⟩ := p
        have h3 := hr2 guest a3 rfl
        red
        step as ⟨i3, hi3⟩
        step with read_flags_any bytes a3 i3 h3.2 as ⟨r3, hr3⟩
        cases r3 with
        | Err x => simp
        | Ok p =>
          obtain ⟨flags, a4⟩ := p
          have h4 := hr3 flags a4 rfl
          red
          step as ⟨i4, hi4⟩
          unfold Inside at *
          intro p' next e
          cases e
          refine ⟨⟨?_, h4.2⟩, ?_⟩
          · omega
          · simp only [hi4]; omega

/-- `find_point` never panics and always ends, whatever the bytes: it returns an error, nothing, or
a point that isn't past `host`. -/
theorem find_point_any (bytes : Slice U8) (host : U32) :
    points.find_point bytes host ⦃ r => ∀ p, r = Ok (some p) → p.host.val ≤ host.val ⦄ := by
  unfold points.find_point points.find_point_loop
  apply loop.spec_decr_nat (measure := fun x => bytes.val.length - x.1.val)
    (inv := fun x => ∀ p, x.2.2 = some p → p.host.val ≤ host.val)
  · rintro ⟨at', prev, found⟩ hinv
    simp only at hinv ⊢
    unfold points.find_point_loop.body
    red
    split
    · rename_i hlt
      have hlt : at'.val < bytes.val.length := by scalar_tac
      step with next_point_any as ⟨r, hr⟩
      cases r with
      | Err x => simp
      | Ok p =>
        obtain ⟨p, next⟩ := p
        have h := hr p next rfl
        red
        split
        · simpa using hinv
        · rename_i hh
          unfold points.Previous.of Inside at *
          simp only [bind_ok, spec_ok, Option.some.injEq, forall_eq']
          refine ⟨by scalar_tac, by omega⟩
    · simpa using hinv
  · simp

/-! ## Writing -/

def view (e : points.Encoded) : List U8 := e.bytes.val.take e.len.val

theorem as_slice_spec (e : points.Encoded) (h : e.len.val ≤ 12) : e.as_slice ⦃ s => s.val = view e ⦄ := by
  unfold points.Encoded.as_slice view
  rw [Array.index_SliceIndexRangeToUsizeSlice]
  step as ⟨s, hs⟩
  simp [hs, Array.to_slice, List.slice]

theorem view_length (e : points.Encoded) (h : e.len.val ≤ 12) : (view e).length = e.len.val := by
  have := e.bytes.property
  simp [view] at *
  omega

theorem take_set (l : List U8) (n : Nat) (b : U8) (h : n < l.length) : (l.set n b).take (n + 1) = l.take n ++ [b] := by
  induction l generalizing n with
  | nil => simp at h
  | cons a l ih =>
    cases n with
    | zero => simp
    | succ n => simp only [List.set_cons_succ, List.take_succ_cons, List.cons_append, ih n (by simpa using h)]

theorem push_spec (e : points.Encoded) (b : U8) (h : e.len.val < 12) :
    points.push e b ⦃ e' => e'.len.val = e.len.val + 1 ∧ view e' = view e ++ [b] ⦄ := by
  unfold points.push
  have hl : e.bytes.val.length = 12 := by have := e.bytes.property; simp
  split
  · step as ⟨bytes, hb⟩
    step as ⟨i, hi⟩
    refine ⟨hi, ?_⟩
    simp only [view, hi, hb, Array.set_val_eq]
    exact take_set _ _ _ (by omega)
  · scalar_tac

/-- Four bytes that make `v`, the lowest first. -/
def Le32 (v : U32) (out : List U8) : Prop :=
  ∃ a b c d : U8, out = [a, b, c, d] ∧ a.val + 256 * b.val + 65536 * c.val + 16777216 * d.val = v.val

theorem push_u32_spec (e : points.Encoded) (v : U32) (h : e.len.val + 4 ≤ 12) :
    points.push_u32 e v ⦃ e' => e'.len.val = e.len.val + 4 ∧ ∃ out, view e' = view e ++ out ∧ Le32 v out ⦄ := by
  unfold points.push_u32
  have hv := v.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hv
  step as ⟨i, hi⟩
  step with UScalar.cast_inBounds_spec as ⟨a, ha⟩
  step with push_spec as ⟨e1, l1, v1⟩
  step as ⟨i2, hi2⟩
  step as ⟨i3, hi3⟩
  step with UScalar.cast_inBounds_spec as ⟨b, hb⟩
  step with push_spec as ⟨e2, l2, v2⟩
  step as ⟨i5, hi5⟩
  step as ⟨i6, hi6⟩
  step with UScalar.cast_inBounds_spec as ⟨c, hc⟩
  step with push_spec as ⟨e3, l3, v3⟩
  step as ⟨i8, hi8⟩
  step with UScalar.cast_inBounds_spec as ⟨d, hd⟩
  apply spec_mono (push_spec e3 d (by omega))
  rintro e4 ⟨l4, v4⟩
  exact ⟨by omega, [a, b, c, d], by simp [v4, v3, v2, v1], a, b, c, d, rfl, by omega⟩

/-! ## Reading what was written -/

/-- The bytes after `out`, which a reader leaves for the next one. -/
theorem drop_past (l out t : List U8) (n : Nat) (h : l.drop n = out ++ t) : l.drop (n + out.length) = t := by
  rw [← List.drop_drop, h, List.drop_left]

theorem read_u8_of (bytes : Slice U8) (at' : Usize) (b : U8) (t : List U8) (h : bytes.val.drop at'.val = b :: t) :
    ∃ next, points.read_u8 bytes at' = ok (Ok (b, next)) ∧ next.val = at'.val + 1 := by
  have hlt : at'.val < bytes.val.length := by
    by_contra hc
    rw [List.drop_eq_nil_of_le (by omega)] at h
    simp at h
  have hget : bytes.val[at'.val] = b := by
    have := List.drop_eq_getElem_cons hlt
    rw [h] at this
    exact (List.cons.inj this).1.symm
  have : points.read_u8 bytes at' ⦃ r => ∃ next, r = Ok (b, next) ∧ next.val = at'.val + 1 ⦄ := by
    unfold points.read_u8
    red
    split
    · step as ⟨i, hi⟩
      step as ⟨n, hn⟩
      exact ⟨n, by simp [hi, hget], hn⟩
    · scalar_tac
  obtain ⟨r, h1, n, rfl, h2⟩ := spec_imp_exists this
  exact ⟨n, h1, h2⟩

theorem read_u32_of (bytes : Slice U8) (at' : Usize) (v : U32) (out t : List U8) (hv : Le32 v out)
    (h : bytes.val.drop at'.val = out ++ t) :
    ∃ next, points.read_u32 bytes at' = ok (Ok (v, next)) ∧ next.val = at'.val + 4 := by
  obtain ⟨a, b, c, d, rfl, hv⟩ := hv
  have hlen : at'.val + 4 ≤ bytes.val.length := by
    have := congrArg List.length h
    simp at this
    omega
  have get (k : Nat) (hk : at'.val + k < bytes.val.length) : bytes.val[at'.val + k]? = ([a, b, c, d] ++ t)[k]? := by
    rw [← h, List.getElem?_drop]
  have g0 := get 0 (by omega)
  have g1 := get 1 (by omega)
  have g2 := get 2 (by omega)
  have g3 := get 3 (by omega)
  simp at g0 g1 g2 g3
  have hb := v.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hb
  have : points.read_u32 bytes at' ⦃ r => ∃ next, r = Ok (v, next) ∧ next.val = at'.val + 4 ⦄ := by
    unfold points.read_u32
    red
    split
    · scalar_tac
    step as ⟨i2, hi2⟩
    split
    · scalar_tac
    step as ⟨i3, hi3⟩
    step as ⟨i4, hi4⟩
    step as ⟨i5, hi5⟩
    step as ⟨i6, hi6⟩
    step as ⟨i7, hi7⟩
    simp only [hi5] at hi6
    rw [List.getElem?_eq_getElem (by omega)] at g0 g1 g2 g3
    simp only [Option.some.injEq] at g0 g1 g2 g3
    have e4 : i4.val = a.val := by simp [hi4, hi3, g0]
    have e7 : i7.val = b.val := by simp [hi7, hi6, g1]
    step as ⟨i8, hi8⟩
    step as ⟨i9, hi9⟩
    step as ⟨i10, hi10⟩
    step as ⟨i11, hi11⟩
    step as ⟨i12, hi12⟩
    simp only [hi10] at hi11
    have e12 : i12.val = c.val := by simp [hi12, hi11, g2]
    step as ⟨i13, hi13⟩
    step as ⟨i14, hi14⟩
    step as ⟨i15, hi15⟩
    step as ⟨i16, hi16⟩
    step as ⟨i17, hi17⟩
    simp only [hi15] at hi16
    have e17 : i17.val = d.val := by simp [hi17, hi16, g3]
    step as ⟨i18, hi18⟩
    step as ⟨w, hw⟩
    step as ⟨n, hn⟩
    refine ⟨n, ?_, hn⟩
    have : w = v := by apply UScalar.eq_of_val_eq; omega
    rw [this]
  obtain ⟨r, h1, n, rfl, h2⟩ := spec_imp_exists this
  exact ⟨n, h1, h2⟩

/-! ### Operands -/

def SizeOk (s : U8) : Prop := s.val = 1 ∨ s.val = 2 ∨ s.val = 4 ∨ s.val = 8

/-- `o` is the byte for register `a`, `size` and `long`. -/
def Operand (o a size : U8) (long : Bool) : Prop :=
  ∃ log, o.val = a.val + 16 * log + (if long then 64 else 0) ∧ a.val ≤ 15 ∧ log ≤ 3 ∧ size.val = 2 ^ log

theorem operand_spec (a size : U8) (long : Bool) :
    points.operand a size long ⦃ r =>
      match r with
      | Ok o => a.val ≤ 15 ∧ SizeOk size ∧ Operand o a size long
      | Err _ => ¬ (a.val ≤ 15 ∧ SizeOk size) ⦄ := by
  unfold points.operand
  split
  · simp only [spec_ok]; scalar_tac
  have ha : a.val ≤ 15 := by scalar_tac
  have done (k : U8) (hk : k.val ≤ 3) (hs : size.val = 2 ^ k.val) :
      (do
        let i ← 16#u8 * k
        let i1 ← a + i
        let i2 ← if long then ok 64#u8 else ok 0#u8
        let i3 ← i1 + i2
        ok (Ok i3) : Result (core.result.Result U8 points.PointError)) ⦃ r =>
      match r with
      | Ok o => a.val ≤ 15 ∧ SizeOk size ∧ Operand o a size long
      | Err _ => ¬ (a.val ≤ 15 ∧ SizeOk size) ⦄ := by
    have hs' : SizeOk size := by
      unfold SizeOk
      have : k.val = 0 ∨ k.val = 1 ∨ k.val = 2 ∨ k.val = 3 := by omega
      rcases this with h | h | h | h <;> simp [h] at hs <;> omega
    step as ⟨i, hi⟩
    step as ⟨i1, hi1⟩
    cases long
    · simp only [Bool.false_eq_true, reduceIte, bind_ok]
      step as ⟨i3, hi3⟩
      exact ⟨ha, hs', k.val, by simp; omega, ha, hk, hs⟩
    · simp only [reduceIte, bind_ok]
      step as ⟨i3, hi3⟩
      exact ⟨ha, hs', k.val, by simp; omega, ha, hk, hs⟩
  split
  · exact done 0#u8 (by simp) (by simp_all)
  split
  · exact done 1#u8 (by simp) (by simp_all)
  split
  · exact done 2#u8 (by simp) (by simp_all)
  split
  · exact done 3#u8 (by simp) (by simp_all)
  · simp only [spec_ok, SizeOk]
    scalar_tac

theorem read_operand_of (bytes : Slice U8) (at' : Usize) (o a size : U8) (long : Bool) (t : List U8)
    (ho : Operand o a size long) (h : bytes.val.drop at'.val = o :: t) :
    ∃ next, points.read_operand bytes at' = ok (Ok (a, size, long, next)) ∧ next.val = at'.val + 1 := by
  obtain ⟨n, e, hn⟩ := read_u8_of bytes at' o t h
  obtain ⟨log, h1, h2, h3, h4⟩ := ho
  have : points.read_operand bytes at' ⦃ r => r = Ok (a, size, long, n) ⦄ := by
    unfold points.read_operand
    simp only [e, bind_ok, uncurry_apply_pair]
    have hlong : (o >= 64#u8 : Bool) = long := by
      cases long <;> simp at h1 ⊢ <;> scalar_tac
    split
    · exfalso
      cases long <;> simp at h1 <;> scalar_tac
    step as ⟨i, hi⟩
    step as ⟨l, hl⟩
    have hl' : l.val = log := by cases long <;> simp at h1 <;> omega
    have hsize : (if l = 0#u8 then ok 1#u8 else if l = 1#u8 then ok 2#u8 else if l = 2#u8 then ok 4#u8 else ok 8#u8
        : Result U8) = ok size := by
      have : log = 0 ∨ log = 1 ∨ log = 2 ∨ log = 3 := by omega
      rcases this with rfl | rfl | rfl | rfl
      · have : l = 0#u8 := by scalar_tac
        have : size = 1#u8 := by simp at h4; scalar_tac
        simp [*]
      · have : l = 1#u8 := by scalar_tac
        have : size = 2#u8 := by simp at h4; scalar_tac
        simp [*]
      · have : l = 2#u8 := by scalar_tac
        have : size = 4#u8 := by simp at h4; scalar_tac
        simp [*]
      · have : l = 3#u8 := by scalar_tac
        have : size = 8#u8 := by simp at h4; scalar_tac
        simp [*]
    rw [hsize]
    simp only [bind_ok]
    step as ⟨i1, hi1⟩
    have : i1 = a := by
      apply UScalar.eq_of_val_eq
      cases long <;> simp at h1 <;> omega
    simp only [this, hlong]
  obtain ⟨r, h5, rfl⟩ := spec_imp_exists this
  exact ⟨n, h5, hn⟩

/-! ### Flags -/

/-- What can be written: registers 0 to 15, and sizes of 1, 2, 4 and 8. -/
def FlagsOk : points.FlagsAt → Prop
  | .Host => True
  | .Saved => True
  | .Compare a (.Reg b) size => a.val ≤ 15 ∧ b.val ≤ 15 ∧ SizeOk size
  | .Compare a (.Imm _) size => a.val ≤ 15 ∧ SizeOk size
  | .Test a (.Reg b) size => a.val ≤ 15 ∧ b.val ≤ 15 ∧ SizeOk size
  | .Test a (.Imm _) size => a.val ≤ 15 ∧ SizeOk size
  | .Added r _ size => r.val ≤ 15 ∧ SizeOk size
  | .Logic r size => r.val ≤ 15 ∧ SizeOk size

theorem push_register_spec (e : points.Encoded) (a b size : U8) (h : e.len.val ≤ 7) :
    points.push_register e a b size ⦃ r =>
      match r with
      | Ok e' => (a.val ≤ 15 ∧ b.val ≤ 15 ∧ SizeOk size) ∧ ∃ out, view e' = view e ++ out ∧
          e'.len.val = e.len.val + out.length ∧ out.length ≤ 5 ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
            ∃ next, points.read_register bytes at' = ok (Ok (a, b, size, next)) ∧ next.val = at'.val + out.length
      | Err _ => ¬ (a.val ≤ 15 ∧ b.val ≤ 15 ∧ SizeOk size) ⦄ := by
  unfold points.push_register
  step with operand_spec as ⟨r, hr⟩
  cases r with
  | Err x => simp only [spec_ok] at *; tauto
  | Ok o =>
    obtain ⟨h1, h2, h3⟩ := hr
    red
    split
    · simp only [spec_ok]; scalar_tac
    have hb : b.val ≤ 15 := by scalar_tac
    step with push_spec as ⟨e1, l1, v1⟩
    step with push_spec as ⟨e2, l2, v2⟩
    refine ⟨h1, hb, h2, [o, b], by simp [v2, v1], by simp; omega, by simp, ?_⟩
    intro bytes at' t hd
    obtain ⟨n1, r1, hn1⟩ := read_operand_of bytes at' o a size false (b :: t) h3 hd
    have hd2 := drop_past _ [o] (b :: t) _ hd
    simp only [List.length_singleton, ← hn1] at hd2
    obtain ⟨n2, r2, hn2⟩ := read_u8_of bytes n1 b t hd2
    refine ⟨n2, ?_, by simp; omega⟩
    simp [points.read_register, r1, r2]
    exact hb

theorem push_constant_spec (e : points.Encoded) (a : U8) (v : I32) (size : U8) (h : e.len.val ≤ 7) :
    points.push_constant e a v size ⦃ r =>
      match r with
      | Ok e' => (a.val ≤ 15 ∧ SizeOk size) ∧ ∃ out, view e' = view e ++ out ∧
          e'.len.val = e.len.val + out.length ∧ out.length ≤ 5 ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
            ∃ next, points.read_constant bytes at' = ok (Ok (a, v, size, next)) ∧ next.val = at'.val + out.length
      | Err _ => ¬ (a.val ≤ 15 ∧ SizeOk size) ⦄ := by
  unfold points.push_constant
  have hv := v.hBounds
  simp only [IScalarTy.I32_numBits_eq] at hv
  have short : points.is_short v ⦃ s => s = decide (-128 ≤ v.val ∧ v.val ≤ 127) ⦄ := by
    unfold points.is_short
    split <;> simp only [spec_ok] <;> scalar_tac
  step with short as ⟨s, hs⟩
  step with operand_spec as ⟨r, hr⟩
  cases r with
  | Err x => simpa using hr
  | Ok o =>
    obtain ⟨h1, h2, h3⟩ := hr
    red
    split
    · rename_i hs1
      rw [hs1] at hs h3
      simp only [eq_comm (a := true), decide_eq_true_eq] at hs
      step with push_spec as ⟨e1, l1, v1⟩
      step as ⟨i, hi⟩
      step with IScalar.hcast_inBounds_spec as ⟨b, hb⟩
      · scalar_tac
      step with push_spec as ⟨e2, l2, v2⟩
      refine ⟨h1, h2, [o, b], by simp [v2, v1], by simp; omega, by simp, ?_⟩
      intro bytes at' t hd
      obtain ⟨n1, r1, hn1⟩ := read_operand_of bytes at' o a size false (b :: t) (by simpa using h3) hd
      have hd2 := drop_past _ [o] (b :: t) _ hd
      simp only [List.length_singleton, ← hn1] at hd2
      obtain ⟨n2, r2, hn2⟩ := read_u8_of bytes n1 b t hd2
      have : points.read_constant bytes at' ⦃ r => r = Ok (a, v, size, n2) ⦄ := by
        unfold points.read_constant
        simp only [r1, r2, bind_ok, uncurry_apply_pair, Bool.false_eq_true, reduceIte]
        step with UScalar.hcast_inBounds_spec as ⟨j, hj⟩
        step as ⟨j1, hj1⟩
        have : j1 = v := by apply IScalar.eq_of_val_eq; omega
        rw [this]
      obtain ⟨r, h5, rfl⟩ := spec_imp_exists this
      exact ⟨n2, h5, by simp; omega⟩
    · rename_i hs1
      simp only [Bool.not_eq_true] at hs1
      rw [hs1] at h3
      step with push_spec as ⟨e1, l1, v1⟩
      step with IScalar.cast_inBounds_spec as ⟨i, hi⟩
      step as ⟨i1, hi1⟩
      step with IScalar.hcast_inBounds_spec as ⟨w, hw⟩
      · scalar_tac
      step with push_u32_spec as ⟨e2, l2, out, v2, hle⟩
      have ho : out.length = 4 := by obtain ⟨_, _, _, _, rfl, _⟩ := hle; rfl
      refine ⟨h1, h2, o :: out, by simp [v2, v1], by simp; omega, by simp; omega, ?_⟩
      intro bytes at' t hd
      obtain ⟨n1, r1, hn1⟩ := read_operand_of bytes at' o a size true (out ++ t) (by simpa using h3) hd
      have hd2 := drop_past _ [o] (out ++ t) _ hd
      simp only [List.length_singleton, ← hn1] at hd2
      obtain ⟨n2, r2, hn2⟩ := read_u32_of bytes n1 w out t hle hd2
      have : points.read_constant bytes at' ⦃ r => r = Ok (a, v, size, n2) ⦄ := by
        unfold points.read_constant
        simp only [r1, r2, bind_ok, uncurry_apply_pair, reduceIte]
        step with UScalar.hcast_inBounds_spec as ⟨j, hj⟩
        step as ⟨j1, hj1⟩
        step with IScalar.cast_inBounds_spec as ⟨j2, hj2⟩
        have : j2 = v := by apply IScalar.eq_of_val_eq; omega
        rw [this]
      obtain ⟨r, h5, rfl⟩ := spec_imp_exists this
      exact ⟨n2, h5, by simp; omega⟩

/-- The kind of a flags record. -/
def kindOf : points.FlagsAt → U8
  | .Host => 0#u8
  | .Saved => 1#u8
  | .Compare _ (.Reg _) _ => 2#u8
  | .Compare _ (.Imm _) _ => 3#u8
  | .Test _ (.Reg _) _ => 4#u8
  | .Test _ (.Imm _) _ => 5#u8
  | .Added _ _ _ => 6#u8
  | .Logic _ _ => 7#u8

theorem kind_eq (f : points.FlagsAt) : points.kind f = ok (kindOf f) := by
  rcases f with _ | _ | ⟨a, _ | _, s⟩ | ⟨a, _ | _, s⟩ | _ | _ <;> simp [points.kind, kindOf]

theorem push_flags_spec (e : points.Encoded) (f : points.FlagsAt) (h : e.len.val ≤ 7) :
    points.push_flags e f ⦃ r =>
      match r with
      | Ok e' => FlagsOk f ∧ ∃ out, view e' = view e ++ out ∧
          e'.len.val = e.len.val + out.length ∧ out.length ≤ 5 ∧ (f = .Host ∨ f = .Saved → out = []) ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
            ∃ next, points.read_flags bytes at' (kindOf f) = ok (Ok (f, next)) ∧ next.val = at'.val + out.length
      | Err _ => ¬ FlagsOk f ⦄ := by
  have two : ∀ (a b size : U8) (f : points.FlagsAt), (f = .Compare a (.Reg b) size ∨ f = .Test a (.Reg b) size) →
      points.push_register e a b size ⦃ r =>
      match r with
      | Ok e' => FlagsOk f ∧ ∃ out, view e' = view e ++ out ∧
          e'.len.val = e.len.val + out.length ∧ out.length ≤ 5 ∧ (f = .Host ∨ f = .Saved → out = []) ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
            ∃ next, points.read_flags bytes at' (kindOf f) = ok (Ok (f, next)) ∧ next.val = at'.val + out.length
      | Err _ => ¬ FlagsOk f ⦄ := by
    intro a b size f hf
    apply spec_mono (push_register_spec e a b size h)
    intro r hr
    cases r with
    | Err x => rcases hf with rfl | rfl <;> exact hr
    | Ok e' =>
      obtain ⟨h1, out, h2, h3, h4, h5⟩ := hr
      refine ⟨by rcases hf with rfl | rfl <;> exact h1, out, h2, h3, h4, by rcases hf with rfl | rfl <;> simp, ?_⟩
      intro bytes at' t hd
      obtain ⟨n, r1, hn⟩ := h5 bytes at' t hd
      refine ⟨n, ?_, hn⟩
      rcases hf with rfl | rfl <;> simp [points.read_flags, kindOf, r1]
  have imm : ∀ (a : U8) (v : I32) (size : U8) (f : points.FlagsAt),
      (f = .Compare a (.Imm v) size ∨ f = .Test a (.Imm v) size ∨ f = .Added a v size) →
      points.push_constant e a v size ⦃ r =>
      match r with
      | Ok e' => FlagsOk f ∧ ∃ out, view e' = view e ++ out ∧
          e'.len.val = e.len.val + out.length ∧ out.length ≤ 5 ∧ (f = .Host ∨ f = .Saved → out = []) ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
            ∃ next, points.read_flags bytes at' (kindOf f) = ok (Ok (f, next)) ∧ next.val = at'.val + out.length
      | Err _ => ¬ FlagsOk f ⦄ := by
    intro a v size f hf
    apply spec_mono (push_constant_spec e a v size h)
    intro r hr
    cases r with
    | Err x => rcases hf with rfl | rfl | rfl <;> exact hr
    | Ok e' =>
      obtain ⟨h1, out, h2, h3, h4, h5⟩ := hr
      refine ⟨by rcases hf with rfl | rfl | rfl <;> exact h1, out, h2, h3, h4, by rcases hf with rfl | rfl | rfl <;> simp, ?_⟩
      intro bytes at' t hd
      obtain ⟨n, r1, hn⟩ := h5 bytes at' t hd
      refine ⟨n, ?_, hn⟩
      rcases hf with rfl | rfl | rfl <;> simp [points.read_flags, kindOf, r1]
  unfold points.push_flags
  split
  · simp only [spec_ok]
    refine ⟨trivial, [], by simp, by simp, by simp, by simp, ?_⟩
    intro bytes at' t _
    exact ⟨at', by simp [points.read_flags, kindOf], by simp⟩
  · simp only [spec_ok]
    refine ⟨trivial, [], by simp, by simp, by simp, by simp, ?_⟩
    intro bytes at' t _
    exact ⟨at', by simp [points.read_flags, kindOf], by simp⟩
  · split
    · exact two _ _ _ _ (Or.inl rfl)
    · exact imm _ _ _ _ (Or.inl rfl)
  · split
    · exact two _ _ _ _ (Or.inr rfl)
    · exact imm _ _ _ _ (Or.inr (Or.inl rfl))
  · exact imm _ _ _ _ (Or.inr (Or.inr rfl))
  · rename_i a size
    step with operand_spec as ⟨r, hr⟩
    cases r with
    | Err x => simpa [FlagsOk] using hr
    | Ok o =>
      obtain ⟨h1, h2, h3⟩ := hr
      red
      step with push_spec as ⟨e1, l1, v1⟩
      refine ⟨⟨h1, h2⟩, [o], v1, by simp [l1], by simp, by simp, ?_⟩
      intro bytes at' t hd
      obtain ⟨n1, r1, hn1⟩ := read_operand_of bytes at' o a size false t h3 hd
      exact ⟨n1, by simp [points.read_flags, kindOf, r1], by simp [hn1]⟩

/-! ## Points -/

theorem read_guest_near (bytes : Slice U8) (at' : Usize) (prev v : U16) (s : U8) (hs : s.val < 15)
    (hv : prev.val + s.val = v.val) : points.read_guest bytes at' prev s = ok (Ok (v, at')) := by
  have hvb := v.hBounds
  simp only [UScalarTy.U16_numBits_eq] at hvb
  have : points.read_guest bytes at' prev s ⦃ r => r = Ok (v, at') ⦄ := by
    unfold points.read_guest
    split
    · step as ⟨j, hj⟩
      have hj : j.val = s.val := by simp [hj]
      step as ⟨j1, hj1⟩
      · rw [u16_max]; omega
      rw [u16_rmax] at hj1
      split
      · scalar_tac
      step as ⟨j2, hj2⟩
      have hj2 : j2.val = s.val := by simp [hj2]
      step as ⟨j3, hj3⟩
      have : j3 = v := by apply UScalar.eq_of_val_eq; omega
      rw [this]
    · scalar_tac
  obtain ⟨r, h, rfl⟩ := spec_imp_exists this
  exact h

theorem read_guest_far (bytes : Slice U8) (at' : Usize) (prev v : U16) (s a b : U8) (t : List U8) (hs : s.val = 15)
    (hv : a.val + 256 * b.val = v.val) (hd : bytes.val.drop at'.val = [a, b] ++ t) :
    ∃ m, points.read_guest bytes at' prev s = ok (Ok (v, m)) ∧ m.val = at'.val + 2 := by
  have hlen : at'.val + 2 ≤ bytes.val.length := by
    have := congrArg List.length hd
    simp at this
    omega
  have get (k : Nat) : bytes.val[at'.val + k]? = ([a, b] ++ t)[k]? := by rw [← hd, List.getElem?_drop]
  have g0 := get 0
  have g1 := get 1
  simp at g0 g1
  rw [List.getElem?_eq_getElem (by omega)] at g0 g1
  simp only [Option.some.injEq] at g0 g1
  have hvb := v.hBounds
  simp only [UScalarTy.U16_numBits_eq] at hvb
  have : points.read_guest bytes at' prev s ⦃ r => ∃ m, r = Ok (v, m) ∧ m.val = at'.val + 2 ⦄ := by
    unfold points.read_guest
    split
    · scalar_tac
    red
    split
    · scalar_tac
    step as ⟨j2, hj2⟩
    split
    · scalar_tac
    step as ⟨j3, hj3⟩
    step as ⟨j4, hj4⟩
    have hj4 : j4.val = a.val := by simp [hj4, hj3, g0]
    step as ⟨j5, hj5⟩
    step as ⟨j6, hj6⟩
    simp only [hj5] at hj6
    step as ⟨j7, hj7⟩
    have hj7 : j7.val = b.val := by simp [hj7, hj6, g1]
    step as ⟨j8, hj8⟩
    step as ⟨j9, hj9⟩
    step as ⟨m, hm⟩
    refine ⟨m, ?_, hm⟩
    have : j9 = v := by apply UScalar.eq_of_val_eq; omega
    rw [this]
  obtain ⟨r, h, m, rfl, hm⟩ := spec_imp_exists this
  exact ⟨m, h, hm⟩

/-- `encode_point` never panics. It refuses exactly a point before the one before it, a register
above 15 and a size other than 1, 2, 4 and 8. Otherwise it writes 2 to 12 bytes, 2 for short steps
and flags that need no record, and `next_point`, met with them anywhere in a table, returns the same
point and where they end. -/
theorem encode_point_spec (prev : points.Previous) (p : points.Point) :
    points.encode_point prev p ⦃ r =>
      match r with
      | Err _ => p.host.val < prev.host.val ∨ ¬ FlagsOk p.flags
      | Ok e => prev.host.val ≤ p.host.val ∧ FlagsOk p.flags ∧ 2 ≤ e.len.val ∧ e.len.val ≤ 12 ∧
          (p.host.val ≤ prev.host.val + 255 → prev.guest.val ≤ p.guest.val → p.guest.val < prev.guest.val + 15 →
            p.flags = .Host ∨ p.flags = .Saved → e.len.val = 2) ∧
          ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = view e ++ t →
            ∃ next, points.next_point bytes at' prev = ok (Ok (p, next)) ∧ next.val = at'.val + e.len.val ⦄ := by
  unfold points.encode_point
  split
  · simp only [spec_ok]; left; scalar_tac
  rename_i hup
  have hup : prev.host.val ≤ p.host.val := by scalar_tac
  have hpg := p.guest.hBounds
  have hqg := prev.guest.hBounds
  simp only [UScalarTy.U16_numBits_eq] at hpg hqg
  step as ⟨st, hst⟩
  -- whether the guest offset is a short step
  have near : (if p.guest >= prev.guest then do
      let i ← p.guest - prev.guest
      ok (decide (i < 15#u16)) else ok false : Result Bool) ⦃ n =>
        n = decide (prev.guest.val ≤ p.guest.val ∧ p.guest.val < prev.guest.val + 15) ⦄ := by
    split
    · step as ⟨i, hi⟩
      simp only [decide_eq_decide]
      scalar_tac
    · simp only [spec_ok]
      scalar_tac
  step with near as ⟨n, hn⟩
  have guest : (if n then do
      let i ← p.guest - prev.guest
      ok (UScalar.cast .U8 i) else ok 15#u8 : Result U8) ⦃ g =>
        g.val ≤ 15 ∧ (n = true → g.val < 15 ∧ prev.guest.val + g.val = p.guest.val) ∧ (n = false → g.val = 15) ⦄ := by
    split
    · rename_i h
      rw [h] at hn
      simp only [eq_comm (a := true), decide_eq_true_eq] at hn
      step as ⟨i, hi⟩
      have : (UScalar.cast UScalarTy.U8 i).val = i.val := by
        simp only [UScalar.cast_val_eq, UScalarTy.U8_numBits_eq]; omega
      simp only [this, h, reduceCtorEq, false_implies, and_true, true_implies]
      omega
    · rename_i h
      simp [h]
  step with guest as ⟨g, hg1, hg2, hg3⟩
  rw [kind_eq]
  simp only [bind_ok]
  have hk : (kindOf p.flags).val ≤ 7 := by
    unfold kindOf; split <;> simp
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  have far : (if st > 255#u32 then ok 128#u8 else ok 0#u8 : Result U8) ⦃ f => f.val = if 255 < st.val then 128 else 0 ⦄ := by
    split
    · have : 255 < st.val := by scalar_tac
      simp [this]
    · have : ¬ 255 < st.val := by scalar_tac
      simp [this]
  step with far as ⟨i3, hi3⟩
  have hi3' : i3.val ≤ 128 := by rw [hi3]; split <;> omega
  step as ⟨hd, hhd⟩
  step with push_spec as ⟨head, l1, v1⟩
  have v1 : view head = [hd] := by rw [v1]; simp [view]
  have l1 : head.len.val = 1 := by simpa using l1
  clear near guest far
  -- the header reads back as its three parts
  have q1 : hd.val % 8 = (kindOf p.flags).val := by rw [hi3] at hhd; split at hhd <;> omega
  have q2 : hd.val / 8 % 16 = g.val := by rw [hi3] at hhd; split at hhd <;> omega
  have q3 : (hd >= 128#u8 : Bool) = decide (st > 255#u32) := by
    rw [decide_eq_decide, u8_ge_128, u32_gt_255]
    rw [hi3] at hhd; split at hhd <;> omega
  -- the host step
  have host : (if st > 255#u32 then points.push_u32 head st else do
      let i5 ← lift (UScalar.cast .U8 st)
      points.push head i5) ⦃ e => ∃ out, view e = view head ++ out ∧ e.len.val = 1 + out.length ∧ out.length ≤ 4 ∧
        1 ≤ out.length ∧ (st.val ≤ 255 → out.length = 1) ∧
        ∀ (bytes : Slice U8) (at' : Usize) t, bytes.val.drop at'.val = out ++ t →
          ∃ next, points.read_step bytes at' (decide (st > 255#u32)) = ok (Ok (st, next)) ∧
            next.val = at'.val + out.length ⦄ := by
    split
    · rename_i hf
      apply spec_mono (push_u32_spec head st (by omega))
      rintro e ⟨l, out, v, hle⟩
      have ho : out.length = 4 := by obtain ⟨_, _, _, _, rfl, _⟩ := hle; rfl
      refine ⟨out, v, by omega, by omega, by omega, fun h => absurd ((u32_gt_255 st).1 hf) (by omega), ?_⟩
      intro bytes at' t hd
      obtain ⟨m, r, hm⟩ := read_u32_of bytes at' st out t hle hd
      exact ⟨m, by simp [points.read_step, hf, r], by omega⟩
    · rename_i hf
      have hf' : st.val ≤ 255 := by rw [u32_gt_255] at hf; omega
      step with UScalar.cast_inBounds_spec as ⟨b, hb⟩
      apply spec_mono (push_spec head b (by omega))
      rintro e ⟨l, v⟩
      refine ⟨[b], v, by simp; omega, by simp, by simp, by simp, ?_⟩
      intro bytes at' t hd
      obtain ⟨m, r, hm⟩ := read_u8_of bytes at' b t hd
      refine ⟨m, ?_, by simp [hm]⟩
      have : UScalar.cast UScalarTy.U32 b = st := by apply UScalar.eq_of_val_eq; simp [hb]
      simp [points.read_step, hf, r, lift, this]
  step with host as ⟨e1, o1, v2, l2, l2a, l2b, l2c, r1⟩
  clear host
  -- the guest offset
  have gst : (if n then ok e1 else do
      let i5 ← p.guest % 256#u16
      let i6 ← lift (UScalar.cast .U8 i5)
      let e ← points.push e1 i6
      let i7 ← p.guest / 256#u16
      let i8 ← lift (UScalar.cast .U8 i7)
      points.push e i8) ⦃ e => ∃ out, view e = view e1 ++ out ∧ e.len.val = e1.len.val + out.length ∧
        out.length ≤ 2 ∧ (n = true → out = []) ∧
        ∀ (bytes : Slice U8) (at' : Usize) t (s : U8), s.val = g.val → bytes.val.drop at'.val = out ++ t →
          ∃ next, points.read_guest bytes at' prev.guest s = ok (Ok (p.guest, next)) ∧
            next.val = at'.val + out.length ⦄ := by
    clear r1
    split
    · rename_i h
      obtain ⟨g1, g2⟩ := hg2 h
      simp only [spec_ok]
      refine ⟨[], by simp, by simp, by simp, by simp, ?_⟩
      intro bytes at' t s hs _
      exact ⟨at', read_guest_near bytes at' _ _ s (by omega) (by omega), by simp⟩
    · rename_i h
      simp only [Bool.not_eq_true] at h
      have g1 := hg3 h
      step as ⟨i5, hi5⟩
      step with UScalar.cast_inBounds_spec as ⟨a, ha⟩
      step with push_spec as ⟨e2, l3, v3⟩
      step as ⟨i7, hi7⟩
      step with UScalar.cast_inBounds_spec as ⟨b, hb⟩
      apply spec_mono (push_spec e2 b (by omega))
      rintro e3 ⟨l4, v4⟩
      refine ⟨[a, b], by simp [v4, v3], by simp; omega, by simp, by simp [h], ?_⟩
      intro bytes at' t s hs hd
      obtain ⟨m, h5, hm⟩ := read_guest_far bytes at' prev.guest p.guest s a b t (by omega) (by omega) hd
      exact ⟨m, h5, by simp [hm]⟩
  step with gst as ⟨e2, o2, v3, l3, l3a, l3b, r2⟩
  clear gst
  apply spec_mono (push_flags_spec e2 p.flags (by omega))
  intro r hr
  cases r with
  | Err x => exact Or.inr hr
  | Ok e =>
    obtain ⟨hf, o3, v4, l4, l4a, l4b, r3⟩ := hr
    refine ⟨hup, hf, by omega, by omega, ?_, ?_⟩
    · intro c1 c2 c3 c4
      have c5 : n = true := by rw [hn]; simp; omega
      have := l2c (by omega)
      rw [l4, l3, l4b c4, l3b c5]
      simp
      omega
    · intro bytes at' t hd'
      have hd' : bytes.val.drop at'.val = hd :: (o1 ++ (o2 ++ (o3 ++ t))) := by
        rw [hd', v4, v3, v2, v1]; simp
      obtain ⟨a1, x1, y1⟩ := read_u8_of bytes at' hd _ hd'
      have d1 := drop_past _ [hd] _ _ hd'
      simp only [List.length_singleton, ← y1] at d1
      obtain ⟨a2, x2, y2⟩ := r1 bytes a1 _ d1
      have d2 := drop_past _ o1 _ _ d1
      rw [← y2] at d2
      have : points.next_point bytes at' prev ⦃ r => ∃ m, r = Ok (p, m) ∧ m.val = at'.val + e.len.val ⦄ := by
        unfold points.next_point
        simp only [x1, bind_ok, uncurry_apply_pair, q3, x2]
        step as ⟨j, hj⟩
        · rw [u32_max]; have := prev.host.hBounds; simp only [UScalarTy.U32_numBits_eq] at this; omega
        have hj : j.val = 4294967295 - prev.host.val := by rw [hj, u32_rmax]
        have hph := p.host.hBounds
        simp only [UScalarTy.U32_numBits_eq] at hph
        rw [ite_eq_right (by rw [u32_gt]; omega)]
        step as ⟨j1, hj1⟩
        step as ⟨j2, hj2⟩
        obtain ⟨a3, x3, y3⟩ := r2 bytes a2 _ j2 (by omega) d2
        have d3 := drop_past _ o2 _ _ d2
        rw [← y3] at d3
        simp only [x3, bind_ok, uncurry_apply_pair]
        step as ⟨j3, hj3⟩
        have hj3 : j3 = kindOf p.flags := by apply UScalar.eq_of_val_eq; omega
        obtain ⟨a4, x4, y4⟩ := r3 bytes a3 t d3
        rw [hj3]
        simp only [x4, bind_ok, uncurry_apply_pair]
        step as ⟨j4, hj4⟩
        refine ⟨a4, ?_, by omega⟩
        have : j4 = p.host := by apply UScalar.eq_of_val_eq; omega
        rw [this]
      obtain ⟨r, h5, m, rfl, hm⟩ := spec_imp_exists this
      exact ⟨m, h5, hm⟩

/-! ## Tables -/

/-- A block's table, as `emu-x86cache` writes it: each point after the one before. `none` when one is
refused. -/
def table (prev : points.Previous) : List points.Point → Result (Option (List U8))
  | [] => ok (some [])
  | p :: ps => do
    let r ← points.encode_point prev p
    match r with
    | Err _ => ok none
    | Ok e => do
      let s ← e.as_slice
      let q ← points.Previous.of p
      let rest ← table q ps
      match rest with
      | none => ok none
      | some l => ok (some (s.val ++ l))

/-- `l` is the table of `ps`, after `prev`. -/
def Encodes (prev : points.Previous) : List points.Point → List U8 → Prop
  | [], l => l = []
  | p :: ps, l => ∃ e l', points.encode_point prev p = ok (Ok e) ∧ l = view e ++ l' ∧
      Encodes { host := p.host, guest := p.guest } ps l'

theorem table_spec (ps : List points.Point) (prev : points.Previous) :
    table prev ps ⦃ r => ∀ l, r = some l → Encodes prev ps l ⦄ := by
  induction ps generalizing prev with
  | nil => simp [table, Encodes]
  | cons p ps ih =>
    unfold table
    obtain ⟨r, hr, h⟩ := spec_imp_exists (encode_point_spec prev p)
    rw [hr]
    simp only [bind_ok]
    cases r with
    | Err x => simp
    | Ok e =>
      obtain ⟨_, _, _, h12, _⟩ := h
      red
      step with as_slice_spec as ⟨s, hs⟩
      simp only [points.Previous.of, bind_ok]
      step with ih as ⟨rest, hrest⟩
      cases rest with
      | none => simp
      | some l =>
        simp only [spec_ok, Option.some.injEq, forall_eq']
        exact ⟨e, l, hr, by rw [hs], hrest l rfl⟩

/-- The last point whose host offset isn't above `host`. -/
def lastAt (host : U32) (ps : List points.Point) : Option points.Point :=
  (ps.filter fun p => p.host.val ≤ host.val).getLast?

theorem encodes_ascend (ps : List points.Point) (prev : points.Previous) (l : List U8) (h : Encodes prev ps l) :
    ∀ p ∈ ps, prev.host.val ≤ p.host.val := by
  induction ps generalizing prev l with
  | nil => simp
  | cons p ps ih =>
    obtain ⟨e, l', he, _, hr⟩ := h
    have := encode_point_spec prev p
    rw [he] at this
    simp only [spec_ok] at this
    intro q hq
    rcases List.mem_cons.1 hq with rfl | hq
    · exact this.1
    · have := ih _ _ hr q hq
      simp only at this
      omega

/-- In a table `encode_point` wrote, `find_point` finds the last point whose host offset isn't above
`host`: the instruction a fault at `host` belongs to. `None` means there is none. -/
theorem find_point_spec (ps : List points.Point) (bytes : Slice U8) (host : U32)
    (h : table points.START ps = ok (some bytes.val)) :
    points.find_point bytes host ⦃ r => r = Ok (lastAt host ps) ⦄ := by
  have hbytes := table_spec ps points.START
  rw [h] at hbytes
  simp only [spec_ok, Option.some.injEq, forall_eq'] at hbytes
  unfold points.find_point points.find_point_loop
  apply loop.spec_decr_nat (measure := fun x => bytes.val.length - x.1.val)
    (inv := fun x => ∃ rest, Encodes x.2.1 rest (bytes.val.drop x.1.val) ∧
      (lastAt host rest).or x.2.2 = lastAt host ps)
  · rintro ⟨at', prev, found⟩ ⟨rest, hbytes, hlast⟩
    simp only at hbytes hlast ⊢
    unfold points.find_point_loop.body
    red
    split
    · rename_i hlt
      have hlt : at'.val < bytes.val.length := by scalar_tac
      cases rest with
      | nil =>
        have := congrArg List.length hbytes
        simp at this
        omega
      | cons p rest =>
        have hasc := encodes_ascend _ _ _ hbytes
        obtain ⟨e, l', he, hl, hr⟩ := hbytes
        have hs := encode_point_spec prev p
        rw [he] at hs
        simp only [spec_ok] at hs
        obtain ⟨_, _, h2, h12, _, hread⟩ := hs
        obtain ⟨m, hm, hmv⟩ := hread bytes at' l' hl
        rw [hm]
        simp only [bind_ok, uncurry_apply_pair]
        have hafter := encodes_ascend _ _ _ hr
        simp only at hafter
        split
        · rename_i hgt
          have hgt : host.val < p.host.val := (u32_gt _ _).1 hgt
          simp only [spec_ok]
          have : lastAt host (p :: rest) = none := by
            unfold lastAt
            rw [List.filter_eq_nil_iff.2]
            · rfl
            · intro q hq
              rcases List.mem_cons.1 hq with rfl | hq
              · simp; omega
              · have := hafter q hq
                simp; omega
          rw [this] at hlast
          simpa using hlast
        · rename_i hgt
          have hgt : p.host.val ≤ host.val := by rw [u32_gt] at hgt; omega
          simp only [points.Previous.of, bind_ok, spec_ok]
          have hd := drop_past _ _ _ _ hl
          rw [view_length e h12, ← hmv] at hd
          refine ⟨⟨rest, by rw [hd]; exact hr, ?_⟩, by omega⟩
          rw [← hlast]
          unfold lastAt
          simp only [List.filter_cons, hgt, decide_true, reduceIte, List.getLast?_cons]
          cases (rest.filter fun p => decide (p.host.val ≤ host.val)).getLast? <;> simp
    · rename_i hlt
      have hlt : bytes.val.length ≤ at'.val := by scalar_tac
      rw [List.drop_eq_nil_of_le hlt] at hbytes
      cases rest with
      | nil => simpa [lastAt] using hlast
      | cons p rest =>
        exfalso
        obtain ⟨e, l', he, hl, _⟩ := hbytes
        have hs := encode_point_spec prev p
        rw [he] at hs
        simp only [spec_ok] at hs
        have := congrArg List.length hl
        rw [List.length_append, view_length e hs.2.2.2.1] at this
        simp at this
        omega
  · exact ⟨ps, by simpa using hbytes, by simp⟩

end simee.x86math
