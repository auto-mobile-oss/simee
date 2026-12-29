/-
Proofs about `crates/emu-elfmath`'s `image.rs`, where a library's segments go (docs/verification.md).
-/
import Aeneas
import Simee.Elfmath.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open image

/-- A result with a postcondition is a value that has it. -/
theorem run_ok {α : Type} {x : Result α} {P : α → Prop} (h : x ⦃ P ⦄) : ∃ y, x = ok y ∧ P y := by
  cases x with
  | ret r => exact ⟨r, rfl, by simpa using h⟩
  | vis i k => simp at h
  | div => simp at h

theorem page_eq : PAGE = 16384#u64 := by simp [PAGE]
theorem max_image_eq : MAX_IMAGE = 4294967296#u64 := by simp [MAX_IMAGE]

/-- The segment has all of the `len` bytes at `x`. -/
def Holds (s : Segment) (x len : Nat) : Prop :=
  s.vaddr.val ≤ x ∧ x + len ≤ s.vaddr.val + s.memsz.val

/-- The segment can be mapped by itself: not empty, its bytes inside a file of `n`, room for them,
and the room inside the largest image. -/
def Alone (n : Nat) (s : Segment) : Prop :=
  0 < s.memsz.val ∧ s.filesz.val ≤ s.memsz.val ∧ s.offset.val + s.filesz.val ≤ n ∧
    s.vaddr.val + s.memsz.val ≤ 2 ^ 32

/-- `b` comes after `a`, and on later pages unless both are written or neither is. -/
def After (a b : Segment) : Prop :=
  a.vaddr.val + a.memsz.val ≤ b.vaddr.val ∧
    ((a.kind = .Variable ↔ b.kind = .Variable) ∨ (a.vaddr.val + a.memsz.val - 1) / 16384 < b.vaddr.val / 16384)

/-- The segments make an image: some, each mappable, in order, no page with
bytes that are written beside ones that are not. -/
def Image (n : Nat) (l : List Segment) : Prop :=
  l ≠ [] ∧ (∀ s ∈ l, Alone n s) ∧ l.Pairwise After

@[step]
theorem fits_spec (x len bound : U64) :
    fits x len bound ⦃ r => r = true ↔ x.val + len.val ≤ bound.val ⦄ := by
  unfold fits
  step*

/-- `segment_kind` refuses exactly the flags that ask for both writing and execution, and never
calls a segment constant that is written or run. -/
theorem segment_kind_spec (flags : U32) :
    segment_kind flags ⦃ r =>
      (r = none ↔ flags.val % 2 = 1 ∧ flags.val / 2 % 2 = 1) ∧
      (r = some .Code ↔ flags.val % 2 = 1 ∧ flags.val / 2 % 2 = 0) ∧
      (r = some .Variable ↔ flags.val % 2 = 0 ∧ flags.val / 2 % 2 = 1) ⦄ := by
  unfold segment_kind
  step*
  all_goals simp_all

/-- `page_down` is the start of the page that holds `x`. -/
@[step]
theorem page_down_spec (x : U64) : page_down x ⦃ r => r.val = x.val / 16384 * 16384 ⦄ := by
  unfold page_down
  rw [page_eq]
  step*

/-- `page_up` never overflows: the least page boundary at or above `x`, up to the largest image. -/
@[step]
theorem page_up_spec (x : U64) :
    page_up x ⦃ r => r.val % 16384 = 0 ∧ r.val ≤ 2 ^ 32 ∧
      (x.val ≤ 2 ^ 32 → x.val ≤ r.val ∧ r.val < x.val + 16384 ∧ r.val = (x.val + 16383) / 16384 * 16384) ⦄ := by
  unfold page_up
  rw [page_eq, max_image_eq]
  step*
  simp_all
  scalar_tac

@[step]
theorem segment_ok_spec (s : Segment) (n : U64) :
    segment_ok s n ⦃ r => r = true ↔ Alone n.val s ⦄ := by
  unfold segment_ok Alone
  rw [max_image_eq]
  step*

@[step]
theorem may_share_spec (a b : SegmentKind) :
    may_share a b ⦃ r => r = true ↔ (a = .Variable ↔ b = .Variable) ⦄ := by
  unfold may_share
  cases a <;> cases b <;> simp

@[step]
theorem follows_spec (n : Nat) (a b : Segment) (ha : Alone n a) :
    follows a b ⦃ r => r = true ↔ After a b ⦄ := by
  unfold follows
  obtain ⟨h1, -, -, h4⟩ := ha
  unfold After
  step as ⟨e, he⟩
  step as ⟨k, hk⟩
  split
  · have := hk.mp (by assumption)
    simp only [spec_ok, decide_eq_true_eq]
    constructor
    · intro h; exact ⟨by scalar_tac, Or.inl this⟩
    · rintro ⟨h, -⟩; scalar_tac
  · have hne : ¬(a.kind = .Variable ↔ b.kind = .Variable) := fun h => by simp_all
    step as ⟨u, hu1, hu2, hu3⟩
    step as ⟨d, hd⟩
    obtain ⟨-, -, hu⟩ := hu3 (by omega)
    simp only [decide_eq_true_eq, hne, false_or]
    rw [show (u ≤ d) = (u.val ≤ d.val) from rfl, hu, hd]
    rw [he]
    constructor
    · intro h
      have : (a.vaddr.val + a.memsz.val + 16383) / 16384 ≤ b.vaddr.val / 16384 := by omega
      exact ⟨by omega, by omega⟩
    · rintro ⟨h, h'⟩
      omega

/-- Order carries over a segment between. -/
theorem After.trans {n : Nat} {a m b : Segment} (hm : Alone n m) (h1 : After a m) (h2 : After m b) :
    After a b := by
  obtain ⟨hm0, -⟩ := hm
  obtain ⟨h1, k1⟩ := h1
  obtain ⟨h2, k2⟩ := h2
  refine ⟨by omega, ?_⟩
  rcases k1 with k1 | k1 <;> rcases k2 with k2 | k2
  · exact Or.inl (k1.trans k2)
  · right; omega
  · right; omega
  · right; omega

/-- `plan` never panics and ends. It accepts exactly the segments that make an image, and its answer
is a whole number of pages, at most 4 GB, that holds every one of them. -/
theorem plan_spec (segments : Slice Segment) (n : U64) :
    plan segments n ⦃ r => match r with
      | some span => Image n.val segments.val ∧ span.val % 16384 = 0 ∧ 0 < span.val ∧ span.val ≤ 2 ^ 32 ∧
          ∀ s ∈ segments.val, s.vaddr.val + s.memsz.val ≤ span.val
      | none => ¬ Image n.val segments.val ⦄ := by
  unfold plan plan_loop
  refine loop.spec_decr_nat (fun s : Usize × U64 => segments.val.length - s.1.val)
    (fun s => s.1.val ≤ segments.val.length ∧
      (∀ x ∈ segments.val.take s.1.val, Alone n.val x ∧ x.vaddr.val + x.memsz.val ≤ s.2.val) ∧
      (segments.val.take s.1.val).Pairwise After ∧
      s.2.val % 16384 = 0 ∧ s.2.val ≤ 2 ^ 32 ∧ (s.2.val = 0 ↔ s.1.val = 0)) _ _ _ ?_ ?_
  · rintro ⟨i, span⟩ ⟨hi, hall, hpair, hs1, hs2, hs3⟩
    simp only at hi hall hpair hs1 hs2 hs3
    simp only [plan_loop.body]
    have hlen : (Slice.len segments).val = segments.val.length := Slice.len_val segments
    by_cases hc : i < Slice.len segments
    · have hc' : i.val < segments.val.length := by scalar_tac
      simp only [hc, ite_true]
      obtain ⟨s, hs, hsv⟩ := run_ok (Slice.index_usize_spec segments i (by scalar_tac))
      obtain ⟨b, hb, hbv⟩ := run_ok (segment_ok_spec s n)
      have hmem : s ∈ segments.val := by rw [hsv]; exact List.getElem_mem _
      have htake : segments.val.take (i.val + 1) = segments.val.take i.val ++ [s] := by
        rw [List.take_succ_eq_append_getElem hc', hsv]
      simp only [hs, hb, Aeneas.Std.bind_ok]
      cases b
      · simp only [Bool.false_eq_true, ite_false, spec_ok]
        rintro ⟨-, h, -⟩
        exact absurd (hbv.mpr (h s hmem)) (by simp)
      · have hal := hbv.mp rfl
        obtain ⟨hm0, -, -, hm4⟩ := id hal
        obtain ⟨e, he, hev⟩ := run_ok (U64.add_spec (x := s.vaddr) (y := s.memsz) (by scalar_tac))
        obtain ⟨u, hu, hu1, hu2, hu3⟩ := run_ok (page_up_spec e)
        obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
        have hiv' : i'.val = i.val + 1 := by simpa using hiv
        have heu := hu3 (by omega)
        -- What the next pass finds, once `s` is known to come after all before it.
        have next : (∀ x ∈ segments.val.take i.val, After x s) →
            i'.val ≤ segments.val.length ∧
            (∀ x ∈ segments.val.take i'.val, Alone n.val x ∧ x.vaddr.val + x.memsz.val ≤ u.val) ∧
            (segments.val.take i'.val).Pairwise After ∧ u.val % 16384 = 0 ∧ u.val ≤ 2 ^ 32 ∧
            (u.val = 0 ↔ i'.val = 0) := by
          intro haf
          refine ⟨by omega, ?_, ?_, hu1, hu2, by omega⟩
          · rw [hiv', htake]
            intro x hx
            rcases List.mem_append.mp hx with hx | hx
            · have := (haf x hx).1
              exact ⟨(hall x hx).1, by omega⟩
            · obtain rfl := List.mem_singleton.mp hx
              exact ⟨hal, by omega⟩
          · rw [hiv', htake, List.pairwise_append]
            exact ⟨hpair, by simp, fun a ha b hb => by
              obtain rfl := List.mem_singleton.mp hb; exact haf a ha⟩
        by_cases h0 : i > 0#usize
        · have h0' : 0 < i.val := by scalar_tac
          obtain ⟨j, hj, hjv⟩ := run_ok (Usize.sub_spec (x := i) (y := 1#usize) (by scalar_tac))
          have hjv' : j.val = i.val - 1 := by scalar_tac
          obtain ⟨p, hp, hpv⟩ := run_ok (Slice.index_usize_spec segments j (by scalar_tac))
          have hpt : p ∈ segments.val.take i.val := by
            rw [hpv, List.mem_take_iff_getElem]
            exact ⟨j.val, by omega, rfl⟩
          have hpal := (hall p hpt).1
          obtain ⟨f, hf, hfv⟩ := run_ok (follows_spec n.val p s hpal)
          simp only [ite_true, h0, hj, hp, hf, Aeneas.Std.bind_ok]
          cases f
          · simp only [Bool.false_eq_true, ite_false, spec_ok]
            rintro ⟨-, -, h⟩
            have h1 := List.pairwise_iff_getElem.mp h j.val i.val (by omega) hc' (by omega)
            rw [← hpv, ← hsv] at h1
            exact absurd (hfv.mpr h1) (by simp)
          · simp only [ite_true, he, hu, hi', Aeneas.Std.bind_ok, spec_ok]
            refine ⟨next fun x hx => ?_, by omega⟩
            have hps := hfv.mp rfl
            obtain ⟨k, hk, hkx⟩ := List.mem_take_iff_getElem.mp hx
            by_cases hkj : k = j.val
            · subst hkj; rw [← hkx, ← hpv]; exact hps
            · refine After.trans hpal ?_ hps
              have h1 := List.pairwise_iff_getElem.mp hpair k j.val (by simp; omega) (by simp; omega) (by omega)
              simp only [List.getElem_take] at h1
              rw [hkx, ← hpv] at h1
              exact h1
        · have h0' : i.val = 0 := by scalar_tac
          simp only [ite_true, h0, ite_false, he, hu, hi', Aeneas.Std.bind_ok, spec_ok]
          exact ⟨next (by simp [h0']), by omega⟩
    · have hie : i.val = segments.val.length := by scalar_tac
      rw [hie, List.take_length] at hall hpair
      simp only [hc, ite_false]
      by_cases hz : span = 0#u64
      · have : segments.val = [] := by
          apply List.eq_nil_of_length_eq_zero
          rw [← hie]; exact hs3.mp (by simp [hz])
        simp only [hz, ite_true, spec_ok]
        exact fun h => h.1 this
      · have hz' : span.val ≠ 0 := by scalar_tac
        simp only [hz, ite_false, spec_ok]
        refine ⟨⟨?_, fun s hs => (hall s hs).1, hpair⟩, hs1, by omega, hs2, fun s hs => (hall s hs).2⟩
        intro h
        exact hz' (hs3.mpr (by rw [hie, h]; rfl))
  · exact ⟨by simp, by simp, by simp, by simp, by simp, by simp⟩

/-- In an image, of two bytes on one page both are written or neither is: no page has to be both
written and run. -/
theorem Image.one_kind_a_page {n : Nat} {l : List Segment} (h : Image n l) {s t : Segment}
    (hs : s ∈ l) (ht : t ∈ l) {x y : Nat} (hx : Holds s x 1) (hy : Holds t y 1)
    (hp : x / 16384 = y / 16384) : s.kind = .Variable ↔ t.kind = .Variable := by
  obtain ⟨i, hi, rfl⟩ := List.getElem_of_mem hs
  obtain ⟨j, hj, rfl⟩ := List.getElem_of_mem ht
  obtain ⟨-, -, hpair⟩ := h
  rw [List.pairwise_iff_getElem] at hpair
  unfold Holds at hx hy
  rcases Nat.lt_trichotomy i j with hij | hij | hij
  · rcases (hpair i j hi hj hij).2 with h | h
    · exact h
    · omega
  · subst hij; rfl
  · rcases (hpair j i hj hi hij).2 with h | h
    · exact h.symm
    · omega

/-- In an image, no byte is in two segments. -/
theorem Image.disjoint {n : Nat} {l : List Segment} (h : Image n l) {i j : Nat} (hi : i < l.length)
    (hj : j < l.length) {x : Nat} (hx : Holds l[i] x 1) (hy : Holds l[j] x 1) : i = j := by
  obtain ⟨-, -, hpair⟩ := h
  rw [List.pairwise_iff_getElem] at hpair
  unfold Holds at hx hy
  rcases Nat.lt_trichotomy i j with hij | hij | hij
  · have := (hpair i j hi hj hij).1; omega
  · exact hij
  · have := (hpair j i hj hi hij).1; omega

/-- How many bytes the segment has: of the file with `file`, or of the image. -/
def Size (s : Segment) (file : Bool) : Nat := if file then s.filesz.val else s.memsz.val

/-- The segment has all of the `len` bytes at `x`, and with `file` so has the file. -/
def Has (s : Segment) (file : Bool) (x len : Nat) : Prop :=
  s.vaddr.val ≤ x ∧ x + len ≤ s.vaddr.val + Size s file

/-- `holder` never panics and ends, for any segments and any range, one whose end passes 2^64
included. It names a segment that has the whole range, or none when no segment has. -/
theorem holder_spec (segments : Slice Segment) (x len : U64) (file : Bool) :
    holder segments x len file ⦃ r => match r with
      | some i => ∃ h : i.val < segments.val.length, Has segments.val[i.val] file x.val len.val
      | none => ∀ s ∈ segments.val, ¬ Has s file x.val len.val ⦄ := by
  unfold holder holder_loop
  refine loop.spec_decr_nat (fun i : Usize => segments.val.length - i.val)
    (fun i => i.val ≤ segments.val.length ∧
      ∀ s ∈ segments.val.take i.val, ¬ Has s file x.val len.val) _ _ _ ?_ ?_
  · rintro i ⟨hi, hall⟩
    simp only [holder_loop.body]
    have hlen : (Slice.len segments).val = segments.val.length := Slice.len_val segments
    by_cases hc : i < Slice.len segments
    · have hc' : i.val < segments.val.length := by scalar_tac
      simp only [hc, ite_true]
      obtain ⟨s, hs, hsv⟩ := run_ok (Slice.index_usize_spec segments i (by scalar_tac))
      obtain ⟨i', hi', hiv⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
      have hiv' : i'.val = i.val + 1 := by simpa using hiv
      obtain ⟨size, hz, hzv⟩ : ∃ size : U64,
          (if file = true then ok s.filesz else ok s.memsz) = ok size ∧ size.val = Size s file := by
        cases file
        · exact ⟨s.memsz, by simp, by simp [Size]⟩
        · exact ⟨s.filesz, by simp, by simp [Size]⟩
      have next : ¬ Has s file x.val len.val → i'.val ≤ segments.val.length ∧
          ∀ s ∈ segments.val.take i'.val, ¬ Has s file x.val len.val := by
        intro hn
        refine ⟨by omega, ?_⟩
        rw [hiv', List.take_succ_eq_append_getElem hc', ← hsv]
        intro t ht
        rcases List.mem_append.mp ht with ht | ht
        · exact hall t ht
        · obtain rfl := List.mem_singleton.mp ht; exact hn
      simp only [hs, hz, Aeneas.Std.bind_ok]
      by_cases hge : x ≥ s.vaddr
      · have hge' : s.vaddr.val ≤ x.val := by scalar_tac
        obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := x) (y := s.vaddr) (by scalar_tac))
        have hdv' : d.val = x.val - s.vaddr.val := by scalar_tac
        obtain ⟨b, hb, hbv⟩ := run_ok (fits_spec d len size)
        simp only [hge, ite_true, hd, hb, Aeneas.Std.bind_ok]
        cases b
        · simp only [Bool.false_eq_true, ite_false, hi', Aeneas.Std.bind_ok, spec_ok]
          refine ⟨next fun h => ?_, by omega⟩
          obtain ⟨h1, h2⟩ := h
          exact absurd (hbv.mpr (by omega)) (by simp)
        · simp only [ite_true, spec_ok]
          have := hbv.mp rfl
          refine ⟨hc', ?_⟩
          rw [← hsv]
          exact ⟨hge', by omega⟩
      · simp only [hge, ite_false, hi', Aeneas.Std.bind_ok, spec_ok]
        exact ⟨next fun h => by have := h.1; scalar_tac, by omega⟩
    · have hie : i.val = segments.val.length := by scalar_tac
      rw [hie, List.take_length] at hall
      simp only [hc, ite_false, spec_ok]
      exact hall
  · exact ⟨by simp, by simp⟩

/-- What a caller of `holder` has: no segment, or one of them, read by its number. -/
theorem holder_run (segments : Slice Segment) (x len : U64) (file : Bool) :
    (holder segments x len file = ok none ∧ ∀ s ∈ segments.val, ¬ Has s file x.val len.val) ∨
    ∃ i s, holder segments x len file = ok (some i) ∧ Slice.index_usize segments i = ok s ∧
      s ∈ segments.val ∧ Has s file x.val len.val := by
  obtain ⟨r, hr, hm⟩ := run_ok (holder_spec segments x len file)
  cases r with
  | none => exact Or.inl ⟨hr, hm⟩
  | some i =>
    obtain ⟨h, hh⟩ := hm
    obtain ⟨s, hs, hsv⟩ := run_ok (Slice.index_usize_spec segments i (by scalar_tac))
    rw [← hsv] at hh
    exact Or.inr ⟨i, s, hr, hs, by rw [hsv]; exact List.getElem_mem _, hh⟩

/-- `kind_at` never panics. The kind it names is that of a segment which has the whole range, and it
answers `None` only when no segment has. -/
theorem kind_at_spec (segments : Slice Segment) (x len : U64) :
    kind_at segments x len ⦃ r => match r with
      | some k => ∃ s ∈ segments.val, s.kind = k ∧ Holds s x.val len.val
      | none => ∀ s ∈ segments.val, ¬ Holds s x.val len.val ⦄ := by
  unfold kind_at
  rcases holder_run segments x len false with ⟨hr, hm⟩ | ⟨i, s, hr, hs, hmem, hh⟩
  · simp only [hr, Aeneas.Std.bind_ok, spec_ok]
    exact hm
  · simp only [hr, hs, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨s, hmem, rfl, hh⟩

/-- An instruction that may run: aligned, and all of it bytes of the file in a segment of code. -/
def Runs (l : List Segment) (x : Nat) : Prop :=
  x % 4 = 0 ∧ ∃ s ∈ l, s.kind = .Code ∧ Has s true x 4

/-- `code` never panics, and holds only for an instruction that may run. -/
theorem code_spec (segments : Slice Segment) (x : U64) :
    image.code segments x ⦃ r => r = true → Runs segments.val x.val ⦄ := by
  unfold image.code
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := 4#u64) (by simp))
  have hmv' : m.val = x.val % 4 := by simpa using hmv
  simp only [hm, Aeneas.Std.bind_ok]
  by_cases h0 : m = 0#u64
  · have h4 : x.val % 4 = 0 := by rw [← hmv', h0]; rfl
    simp only [h0, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run segments x 4#u64 true with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh⟩
    · simp [hr]
    · simp only [hr, hs, Aeneas.Std.bind_ok]
      cases hk : s.kind <;> simp only [spec_ok, Bool.false_eq_true, false_implies, forall_const]
      exact ⟨h4, s, hmem, hk, by simpa using hh⟩
  · simp [h0]

end simee.elfmath
