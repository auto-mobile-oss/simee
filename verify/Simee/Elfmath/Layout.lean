/-
Proofs about `crates/emu-elfmath`'s `layout.rs`, what a loader may copy, protect, write and run
(docs/verification.md). A loader's unsafe code takes only the types proved about here.
-/
import Simee.Elfmath.Arm64

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open image layout

theorem largest_eq : LARGEST = 1073741824#u64 := by simp [LARGEST]

theorem reach_ok : ∃ r, REACH = ok r ∧ r.val = 133169152 := by
  unfold REACH
  exact ⟨133169152#u64, by rfl, by rfl⟩

/-- What `Layout.new` made of a file of `n` bytes: an image, and its size in whole pages. -/
def Good (n : U64) (l : Layout) : Prop :=
  Image n.val l.segments.val ∧ l.span.val % 16384 = 0 ∧ 0 < l.span.val ∧ l.span.val ≤ 2 ^ 30 ∧
    ∀ s ∈ l.segments.val, s.vaddr.val + s.memsz.val ≤ l.span.val

/-- `Layout.new` never panics and ends. It refuses only segments that make no image, or one over 1 GB. -/
theorem new_spec (segments : Slice Segment) (n : U64) :
    Layout.new segments n ⦃ r => match r with
      | some l => l.segments = segments ∧ Good n l
      | none => ¬ Image n.val segments.val ∨ ∃ span, plan segments n = ok (some span) ∧ 2 ^ 30 < span.val ⦄ := by
  unfold Layout.new
  rw [largest_eq]
  obtain ⟨o, ho, hm⟩ := run_ok (plan_spec segments n)
  rw [ho, Aeneas.Std.bind_ok]
  cases o with
  | none => simp only [spec_ok]; exact Or.inl hm
  | some span =>
    obtain ⟨h1, h2, h3, h4, h5⟩ := hm
    by_cases hc : span ≤ 1073741824#u64
    · simp only [hc, ite_true, spec_ok]
      exact ⟨trivial, h1, h2, h3, by scalar_tac, h5⟩
    · simp only [hc, ite_false, spec_ok]
      exact Or.inr ⟨span, rfl, by scalar_tac⟩

section
variable {n : U64} {l : Layout}

/-- What a layout knows of a segment: it is in the file and in the image, and the sums don't overflow. -/
theorem Good.segment (h : Good n l) {s : Segment} (hs : s ∈ l.segments.val) :
    0 < s.memsz.val ∧ s.filesz.val ≤ s.memsz.val ∧ s.offset.val + s.filesz.val ≤ n.val ∧
      s.vaddr.val + s.memsz.val ≤ l.span.val ∧ l.span.val ≤ 2 ^ 30 := by
  obtain ⟨h1, h2, h3, -⟩ := h.1.2.1 s hs
  exact ⟨h1, h2, h3, h.2.2.2.2 s hs, h.2.2.2.1⟩

theorem size_file (s : Segment) : Size s true = s.filesz.val := rfl
theorem size_room (s : Segment) : Size s false = s.memsz.val := rfl

/-- Of a page that has a byte of `s`, all bytes are written or none is, as `s` is. -/
theorem Good.one_kind (h : Good n l) {s t : Segment} (hs : s ∈ l.segments.val) (ht : t ∈ l.segments.val)
    {y : Nat} (h1 : s.vaddr.val / 16384 ≤ y / 16384)
    (h2 : y / 16384 ≤ (s.vaddr.val + s.memsz.val - 1) / 16384) (hy : Holds t y 1) :
    t.kind = .Variable ↔ s.kind = .Variable := by
  obtain ⟨h0, -⟩ := h.segment hs
  refine (h.1.one_kind_a_page hs ht (x := max s.vaddr.val (y / 16384 * 16384)) ?_ hy ?_).symm
  · unfold Holds
    rcases Nat.le_total s.vaddr.val (y / 16384 * 16384) with hm | hm
    · rw [Nat.max_eq_right hm]; omega
    · rw [Nat.max_eq_left hm]; omega
  · rcases Nat.le_total s.vaddr.val (y / 16384 * 16384) with hm | hm
    · rw [Nat.max_eq_right hm]; omega
    · rw [Nat.max_eq_left hm]; omega

/-- `fill` never panics. What it copies is inside the file and inside the image. -/
theorem fill_spec (h : Good n l) (i : Usize) :
    l.fill i ⦃ r => match r with
      | some f => f.part.offset.val + f.part.len.val ≤ n.val ∧ f.to.val + f.part.len.val ≤ l.span.val ∧
          ∃ s ∈ l.segments.val, f.part.offset = s.offset ∧ f.part.len = s.filesz ∧ f.to = s.vaddr
      | none => l.segments.val.length ≤ i.val ⦄ := by
  unfold Layout.fill
  have hlen : (Slice.len l.segments).val = l.segments.val.length := Slice.len_val l.segments
  by_cases hc : i < Slice.len l.segments
  · obtain ⟨s, hs, hsv⟩ := run_ok (Slice.index_usize_spec l.segments i (by scalar_tac))
    have hmem : s ∈ l.segments.val := by rw [hsv]; exact List.getElem_mem _
    have := h.segment hmem
    simp only [hc, ite_true, hs, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨by omega, by omega, s, hmem, rfl, rfl, rfl⟩
  · simp only [hc, ite_false, spec_ok]
    scalar_tac

/-- `pages` never panics. The pages are whole, inside the image, and hold the segment. All their
bytes are written if it is, and none otherwise: no page is protected for writing and for running,
and protecting them for `kind` takes writing from no segment. -/
theorem pages_spec (h : Good n l) (i : Usize) :
    l.pages i ⦃ r => match r with
      | some p => p.start.val % 16384 = 0 ∧ p.len.val % 16384 = 0 ∧ p.start.val + p.len.val ≤ l.span.val ∧
          (∃ s ∈ l.segments.val, s.kind = p.kind ∧ p.start.val ≤ s.vaddr.val ∧
            s.vaddr.val + s.memsz.val ≤ p.start.val + p.len.val) ∧
          ∀ y, p.start.val ≤ y → y < p.start.val + p.len.val → ∀ t ∈ l.segments.val, Holds t y 1 →
            (t.kind = .Variable ↔ p.kind = .Variable)
      | none => l.segments.val.length ≤ i.val ⦄ := by
  unfold Layout.pages
  have hlen : (Slice.len l.segments).val = l.segments.val.length := Slice.len_val l.segments
  by_cases hc : i < Slice.len l.segments
  · obtain ⟨s, hs, hsv⟩ := run_ok (Slice.index_usize_spec l.segments i (by scalar_tac))
    have hmem : s ∈ l.segments.val := by rw [hsv]; exact List.getElem_mem _
    obtain ⟨h0, -, -, hin, hsp⟩ := h.segment hmem
    have hpg := h.2.1
    obtain ⟨d, hd, hdv⟩ := run_ok (page_down_spec s.vaddr)
    obtain ⟨e, he, hev⟩ := run_ok (U64.add_spec (x := s.vaddr) (y := s.memsz) (by scalar_tac))
    have hev' : e.val = s.vaddr.val + s.memsz.val := by simpa using hev
    obtain ⟨u, hu, -, -, hu3⟩ := run_ok (page_up_spec e)
    obtain ⟨-, -, huv⟩ := hu3 (by omega)
    obtain ⟨w, hw, hwv⟩ := run_ok (U64.sub_spec (x := u) (y := d) (by scalar_tac))
    have hwv' : w.val = u.val - d.val := by scalar_tac
    simp only [hc, ite_true, hs, hd, he, hu, hw, Aeneas.Std.bind_ok, spec_ok]
    refine ⟨by omega, by omega, by omega, ⟨s, hmem, rfl, by omega, by omega⟩, fun y h1 h2 t ht hy => ?_⟩
    exact h.one_kind hmem ht (by omega) (by omega) hy
  · simp only [hc, ite_false, spec_ok]
    scalar_tac

/-- `sealed` never panics. The pages it takes writing from hold the range asked for, are inside the
image, and have bytes of writable segments only. -/
theorem sealed_spec (h : Good n l) (x len : U64) :
    l.sealed x len ⦃ r => ∀ p, r = some p → p.kind = .Constant ∧ p.start.val % 16384 = 0 ∧
      p.len.val % 16384 = 0 ∧ p.start.val ≤ x.val ∧ x.val + len.val ≤ p.start.val + p.len.val ∧
      p.start.val + p.len.val ≤ l.span.val ∧
      ∀ y, p.start.val ≤ y → y < p.start.val + p.len.val → ∀ t ∈ l.segments.val, Holds t y 1 → t.kind = .Variable ⦄ := by
  unfold Layout.sealed
  rw [largest_eq]
  by_cases h0 : len = 0#u64
  · simp [h0]
  by_cases hb : len > 1073741824#u64
  · simp [h0, hb]
  have h0' : 0 < len.val := by scalar_tac
  have hb' : len.val ≤ 2 ^ 30 := by scalar_tac
  simp only [h0, hb, ite_false]
  rcases holder_run l.segments x 1#u64 false with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh⟩
  · simp [hr]
  · obtain ⟨hh1, hh2⟩ := hh
    rw [size_room] at hh2
    have hone : (1#u64 : U64).val = 1 := rfl
    rw [hone] at hh2
    obtain ⟨hz, -, -, hin, hsp⟩ := h.segment hmem
    have hpg := h.2.1
    obtain ⟨d, hd, hdv⟩ := run_ok (page_down_spec x)
    obtain ⟨e, he, hev⟩ := run_ok (U64.add_spec (x := x) (y := len) (by scalar_tac))
    have hev' : e.val = x.val + len.val := by simpa using hev
    obtain ⟨u, hu, -, -, hu3⟩ := run_ok (page_up_spec e)
    obtain ⟨-, -, huv⟩ := hu3 (by omega)
    obtain ⟨g, hg, hgv⟩ := run_ok (U64.add_spec (x := s.vaddr) (y := s.memsz) (by scalar_tac))
    have hgv' : g.val = s.vaddr.val + s.memsz.val := by simpa using hgv
    obtain ⟨v, hv, -, -, hv3⟩ := run_ok (page_up_spec g)
    obtain ⟨-, -, hvv⟩ := hv3 (by omega)
    simp only [hr, hs, hd, he, hu, Aeneas.Std.bind_ok]
    cases hk : s.kind <;> simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false, ite_true, spec_ok,
      reduceCtorEq, false_implies, implies_true]
    simp only [hg, hv, Aeneas.Std.bind_ok]
    by_cases hc : u ≤ v
    · have hc' : u.val ≤ v.val := by scalar_tac
      obtain ⟨w, hw, hwv⟩ := run_ok (U64.sub_spec (x := u) (y := d) (by scalar_tac))
      have hwv' : w.val = u.val - d.val := by scalar_tac
      simp only [hc, ite_true, hw, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
      rintro _ rfl
      dsimp only
      refine ⟨rfl, by omega, by omega, by omega, by omega, by omega, fun y h1 h2 t ht hy => ?_⟩
      exact (h.one_kind hmem ht (by omega) (by omega) hy).mpr hk
    · simp [hc]

/-- `part` never panics. What it answers is all of `len` bytes inside the file, the ones that the
image has at `x`, which is a multiple of `align`. -/
theorem part_spec (h : Good n l) (x len align : U64) :
    l.part x len align ⦃ r => ∀ p, r = some p → p.len = len ∧ p.offset.val + len.val ≤ n.val ∧
      align.val ≠ 0 ∧ x.val % align.val = 0 ∧
      ∃ s ∈ l.segments.val, Has s true x.val len.val ∧ p.offset.val = s.offset.val + (x.val - s.vaddr.val) ⦄ := by
  unfold Layout.part
  by_cases h0 : align = 0#u64
  · simp [h0]
  have h0' : align.val ≠ 0 := by scalar_tac
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := align) h0')
  simp only [h0, ite_false, hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : x.val % align.val = 0 := by rw [← hmv, hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run l.segments x len true with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh⟩
    · simp [hr]
    · have hh' := hh
      obtain ⟨hh1, hh2⟩ := hh'
      rw [size_file] at hh2
      obtain ⟨-, -, hfile, -, -⟩ := h.segment hmem
      have hn := n.hBounds
      obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := x) (y := s.vaddr) (by scalar_tac))
      have hdv' : d.val = x.val - s.vaddr.val := by scalar_tac
      obtain ⟨o, ho, hov⟩ := run_ok (U64.add_spec (x := s.offset) (y := d) (by scalar_tac))
      have hov' : o.val = s.offset.val + d.val := by simpa using hov
      simp only [hr, hs, hd, ho, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
      rintro _ rfl
      exact ⟨rfl, by show o.val + _ ≤ _; omega, h0', hz', s, hmem, hh, by show o.val = _; omega⟩
  · simp [hz]

/-- `rest` never panics. What it answers is inside the file: not empty, and up to the end of what the
file has of the segment. -/
theorem rest_spec (h : Good n l) (x align : U64) :
    l.rest x align ⦃ r => ∀ p, r = some p → p.offset.val + p.len.val ≤ n.val ∧ 0 < p.len.val ∧
      align.val ≠ 0 ∧ x.val % align.val = 0 ∧
      ∃ s ∈ l.segments.val, s.vaddr.val ≤ x.val ∧ x.val + p.len.val = s.vaddr.val + s.filesz.val ∧
        p.offset.val = s.offset.val + (x.val - s.vaddr.val) ⦄ := by
  unfold Layout.rest
  by_cases h0 : align = 0#u64
  · simp [h0]
  have h0' : align.val ≠ 0 := by scalar_tac
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := align) h0')
  simp only [h0, ite_false, hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : x.val % align.val = 0 := by rw [← hmv, hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run l.segments x 1#u64 true with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh1, hh2⟩
    · simp [hr]
    · rw [size_file] at hh2
      have hone : (1#u64 : U64).val = 1 := rfl
      rw [hone] at hh2
      obtain ⟨-, -, hfile, -, -⟩ := h.segment hmem
      have hn := n.hBounds
      obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := x) (y := s.vaddr) (by scalar_tac))
      have hdv' : d.val = x.val - s.vaddr.val := by scalar_tac
      obtain ⟨o, ho, hov⟩ := run_ok (U64.add_spec (x := s.offset) (y := d) (by scalar_tac))
      have hov' : o.val = s.offset.val + d.val := by simpa using hov
      obtain ⟨w, hw, hwv⟩ := run_ok (U64.sub_spec (x := s.filesz) (y := d) (by scalar_tac))
      have hwv' : w.val = s.filesz.val - d.val := by scalar_tac
      simp only [hr, hs, hd, ho, hw, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
      rintro _ rfl
      dsimp only
      exact ⟨by omega, by omega, h0', hz', s, hmem, hh1, by omega, by omega⟩
  · simp [hz]

/-- `slot` never panics. A relocation's 8 bytes are aligned and in the image, and none is on a page
that has a byte of a segment of code or constants: it changes no instruction, and no page whose
protection must not be writable. -/
theorem slot_spec (h : Good n l) (x : U64) :
    l.slot x ⦃ r => ∀ t, r = some t → t.at = x ∧ x.val % 8 = 0 ∧ x.val + 8 ≤ l.span.val ∧
      ∀ b < 8, ∀ u ∈ l.segments.val, u.kind ≠ .Variable → ∀ y, Holds u y 1 →
        (x.val + b) / 16384 ≠ y / 16384 ⦄ := by
  unfold Layout.slot
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := 8#u64) (by simp))
  have hmv' : m.val = x.val % 8 := by simpa using hmv
  simp only [hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : x.val % 8 = 0 := by rw [← hmv', hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run l.segments x 8#u64 false with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh1, hh2⟩
    · simp [hr]
    · rw [size_room] at hh2
      have h8 : (8#u64 : U64).val = 8 := rfl
      rw [h8] at hh2
      obtain ⟨-, -, -, hin, -⟩ := h.segment hmem
      simp only [hr, hs, Aeneas.Std.bind_ok]
      cases hk : s.kind <;> simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false, ite_true, spec_ok,
        reduceCtorEq, false_implies, implies_true, Option.some.injEq]
      rintro _ rfl
      refine ⟨rfl, hz', by omega, fun b hb u hu hku y hy hpage => hku ?_⟩
      exact (h.1.one_kind_a_page hmem hu (x := x.val + b) (by unfold Holds; omega) hy hpage).mp hk
  · simp [hz]

/-- `array` never panics. Its words are aligned and all in one segment. -/
theorem array_spec (h : Good n l) (x size : U64) :
    l.array x size ⦃ r => ∀ a, r = some a → a.at = x ∧ a.count.val = size.val / 8 ∧ x.val % 8 = 0 ∧
      x.val + 8 * a.count.val ≤ l.span.val ∧ ∃ s ∈ l.segments.val, Holds s x.val (8 * a.count.val) ⦄ := by
  unfold Layout.array
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := 8#u64) (by simp))
  have hmv' : m.val = x.val % 8 := by simpa using hmv
  simp only [hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : x.val % 8 = 0 := by rw [← hmv', hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run l.segments x size false with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh1, hh2⟩
    · simp [hr]
    · rw [size_room] at hh2
      obtain ⟨-, -, -, hin, -⟩ := h.segment hmem
      obtain ⟨c, hc, hcv⟩ := run_ok (U64.div_spec size (y := 8#u64) (by simp))
      have hcv' : c.val = size.val / 8 := by simpa using hcv
      simp only [hr, hc, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
      rintro _ rfl
      dsimp only
      exact ⟨rfl, hcv', hz', by omega, s, hmem, hh1, by omega⟩
  · simp [hz]

/-- `item` never panics for an array that ends inside an image. Each word is one of the array's. -/
theorem item_spec (a : layout.Array) (k : U64) (ha : a.at.val + 8 * a.count.val ≤ 2 ^ 30) :
    a.item k ⦃ r => match r with
      | some i => k.val < a.count.val ∧ i.at.val = a.at.val + 8 * k.val
      | none => a.count.val ≤ k.val ⦄ := by
  unfold layout.Array.item
  by_cases hc : k < a.count
  · have hc' : k.val < a.count.val := by scalar_tac
    obtain ⟨m, hm, hmv⟩ := run_ok (U64.mul_spec (x := k) (y := 8#u64) (by scalar_tac))
    have hmv' : m.val = k.val * 8 := by simpa using hmv
    obtain ⟨e, he, hev⟩ := run_ok (U64.add_spec (x := a.at) (y := m) (by scalar_tac))
    have hev' : e.val = a.at.val + m.val := by simpa using hev
    simp only [hc, ite_true, hm, he, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨hc', by omega⟩
  · simp only [hc, ite_false, spec_ok]
    scalar_tac

/-- `function` never panics, and its answer may be called. -/
theorem function_spec (l : Layout) (x : U64) :
    l.function x ⦃ r => ∀ f, r = some f → f.at = x ∧ Runs l.segments.val x.val ⦄ := by
  unfold Layout.function
  obtain ⟨b, hb, hbv⟩ := run_ok (code_spec l.segments x)
  rw [hb, Aeneas.Std.bind_ok]
  cases b
  · simp
  · simp only [ite_true, spec_ok, Option.some.injEq]
    rintro _ rfl
    exact ⟨rfl, hbv rfl⟩

/-- `mapped` never panics, and its answer is the function at `value` in an image mapped at `base`. -/
theorem mapped_spec (l : Layout) (base value : U64) :
    l.mapped base value ⦃ r => ∀ f, r = some f → value.val = base.val + f.at.val ∧ Runs l.segments.val f.at.val ⦄ := by
  unfold Layout.mapped
  by_cases hc : value < base
  · simp [hc]
  · have hc' : base.val ≤ value.val := by scalar_tac
    obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := value) (y := base) (by scalar_tac))
    have hdv' : d.val = value.val - base.val := by scalar_tac
    obtain ⟨r, hr, hrv⟩ := run_ok (function_spec l d)
    simp only [hc, ite_false, hd, hr, Aeneas.Std.bind_ok, spec_ok]
    intro f hf
    obtain ⟨h1, h2⟩ := hrv f hf
    rw [h1]
    exact ⟨by omega, h2⟩

/-- `words` never panics. Its bytes are inside the file, and every one of its instructions may run. -/
theorem words_spec (h : Good n l) (x len : U64) :
    l.words x len ⦃ r => ∀ w, r = some w → w.at = x ∧ w.part.len.val = 4 * w.count.val ∧
      w.count.val = len.val / 4 ∧ w.part.offset.val + w.part.len.val ≤ n.val ∧
      x.val + 4 * w.count.val ≤ l.span.val ∧ ∀ k < w.count.val, Runs l.segments.val (x.val + 4 * k) ⦄ := by
  unfold Layout.words
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec x (y := 4#u64) (by simp))
  have hmv' : m.val = x.val % 4 := by simpa using hmv
  simp only [hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : x.val % 4 = 0 := by rw [← hmv', hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    rcases holder_run l.segments x len true with ⟨hr, -⟩ | ⟨i, s, hr, hs, hmem, hh1, hh2⟩
    · simp [hr]
    · rw [size_file] at hh2
      obtain ⟨-, hfm, hfile, hin, -⟩ := h.segment hmem
      have hn := n.hBounds
      simp only [hr, hs, Aeneas.Std.bind_ok]
      cases hk : s.kind <;> simp only [Aeneas.Std.bind_ok, Bool.false_eq_true, ite_false, ite_true, spec_ok,
        reduceCtorEq, false_implies, implies_true]
      obtain ⟨d, hd, hdv⟩ := run_ok (U64.sub_spec (x := x) (y := s.vaddr) (by scalar_tac))
      have hdv' : d.val = x.val - s.vaddr.val := by scalar_tac
      obtain ⟨o, ho, hov⟩ := run_ok (U64.add_spec (x := s.offset) (y := d) (by scalar_tac))
      have hov' : o.val = s.offset.val + d.val := by simpa using hov
      obtain ⟨q, hq, hqv⟩ := run_ok (U64.rem_spec len (y := 4#u64) (by simp))
      have hqv' : q.val = len.val % 4 := by simpa using hqv
      obtain ⟨w, hw, hwv⟩ := run_ok (U64.sub_spec (x := len) (y := q) (by scalar_tac))
      have hwv' : w.val = len.val - q.val := by scalar_tac
      obtain ⟨c, hc, hcv⟩ := run_ok (U64.div_spec len (y := 4#u64) (by simp))
      have hcv' : c.val = len.val / 4 := by simpa using hcv
      simp only [hd, ho, hq, hw, hc, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
      rintro _ rfl
      dsimp only
      refine ⟨rfl, by omega, hcv', by omega, by omega, fun k hk' => ⟨by omega, s, hmem, hk, by omega, ?_⟩⟩
      rw [size_file]; omega
  · simp [hz]

/-- `site` never panics for words that end inside an image. Each is one of them. -/
theorem site_spec (w : Words) (k : U64) (hw : w.at.val + 4 * w.count.val ≤ 2 ^ 30) :
    w.site k ⦃ r => match r with
      | some t => k.val < w.count.val ∧ t.at.val = w.at.val + 4 * k.val
      | none => w.count.val ≤ k.val ⦄ := by
  unfold Words.site
  by_cases hc : k < w.count
  · have hc' : k.val < w.count.val := by scalar_tac
    obtain ⟨m, hm, hmv⟩ := run_ok (U64.mul_spec (x := k) (y := 4#u64) (by scalar_tac))
    have hmv' : m.val = k.val * 4 := by simpa using hmv
    obtain ⟨e, he, hev⟩ := run_ok (U64.add_spec (x := w.at) (y := m) (by scalar_tac))
    have hev' : e.val = w.at.val + m.val := by simpa using hev
    simp only [hc, ite_true, hm, he, Aeneas.Std.bind_ok, spec_ok]
    exact ⟨hc', by omega⟩
  · simp only [hc, ite_false, spec_ok]
    scalar_tac

/-- `room` never panics, for any count and size. Its pages are whole, begin where the image ends, have
room for all the pieces, and end within 127 MB of `first`, the first instruction that branches there. -/
theorem room_spec (l : Layout) (first count each : U64) :
    l.room first count each ⦃ r => ∀ m, r = some m → m.at = l.span ∧ m.len.val % 16384 = 0 ∧
      count.val * each.val ≤ m.len.val ∧
      (m.len.val = 0 ∨ m.at.val + m.len.val ≤ first.val + 133169152) ⦄ := by
  unfold Layout.room
  obtain ⟨g, hg, hgv⟩ := reach_ok
  rw [page_eq]
  by_cases h0 : count = 0#u64
  · simp only [h0, ite_true, spec_ok, Option.some.injEq]
    rintro _ rfl
    simp
  simp only [h0, ite_false, hg, Aeneas.Std.bind_ok]
  by_cases h1 : count > g
  · simp [h1]
  by_cases h2 : each > 16384#u64
  · simp [h1, h2]
  by_cases h3 : first > l.span
  · simp [h1, h2, h3]
  obtain ⟨b, hb, hbv⟩ := run_ok (U64.sub_spec (x := l.span) (y := first) (by scalar_tac))
  have hbv' : b.val = l.span.val - first.val := by scalar_tac
  by_cases h4 : b > g
  · have h4' : g.val < b.val := by scalar_tac
    simp [h1, h2, h3, hb, h4']
  have h1' : count.val ≤ 133169152 := by scalar_tac
  have h2' : each.val ≤ 16384 := by scalar_tac
  have h3' : first.val ≤ l.span.val := by scalar_tac
  have h4' : b.val ≤ 133169152 := by scalar_tac
  have hmul : count.val * each.val ≤ 133169152 * 16384 := Nat.mul_le_mul h1' h2'
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.mul_spec (x := count) (y := each) (by scalar_tac))
  have hmv' : m.val = count.val * each.val := by simpa using hmv
  -- Past the largest image `page_up` answers its size, which is too long for a room.
  obtain ⟨u, hu, hu1, hu2⟩ : ∃ u, page_up m = ok u ∧ u.val % 16384 = 0 ∧
      (m.val ≤ u.val ∨ u.val = 2 ^ 32) := by
    by_cases hbig : m.val ≤ 2 ^ 32
    · obtain ⟨u, hu, hu1, -, hu3⟩ := run_ok (page_up_spec m)
      exact ⟨u, hu, hu1, Or.inl (hu3 hbig).1⟩
    · refine ⟨MAX_IMAGE, ?_, by rw [max_image_eq]; rfl, Or.inr (by rw [max_image_eq]; rfl)⟩
      unfold page_up
      have : m > MAX_IMAGE := by rw [max_image_eq]; scalar_tac
      simp [this]
  obtain ⟨w, hw, hwv⟩ := run_ok (U64.sub_spec (x := g) (y := b) (by scalar_tac))
  have hwv' : w.val = g.val - b.val := by scalar_tac
  simp only [h1, h2, h3, h4, ite_false, hb, hm, hu, hw, Aeneas.Std.bind_ok]
  by_cases hc : u > w
  · simp [hc]
  · have hc' : u.val ≤ w.val := by scalar_tac
    simp only [hc, ite_false, spec_ok, Option.some.injEq]
    rintro _ rfl
    dsimp only
    rw [← hmv']
    exact ⟨rfl, hu1, by omega, Or.inr (by omega)⟩

/-- An instruction of the image at `first` or after it and a piece of the room behind the image can branch to
each other, wherever the image is mapped: `branch` never refuses such a pair, in either direction. -/
theorem room_reach {m : Room} (hat : m.at = l.span) (first : Nat)
    (hr : m.len.val = 0 ∨ m.at.val + m.len.val ≤ first + 133169152) (src dst : U64) (base x y : Nat)
    (hsrc : src.val = base + x) (hdst : dst.val = base + y) (hb : base % 4 = 0) (hx : x % 4 = 0) (hy : y % 4 = 0)
    (hfx : first ≤ x) (hxs : x < l.span.val) (hym : m.at.val ≤ y) (hye : y < m.at.val + m.len.val) :
    (∃ w, arm64.branch src dst = ok (some w)) ∧ ∃ w, arm64.branch dst src = ok (some w) := by
  rw [hat] at hr hym hye
  constructor
  · obtain ⟨r, hr', hm⟩ := run_ok (branch_spec src dst)
    cases r with
    | some w => exact ⟨w, hr'⟩
    | none => exfalso; simp only at hm; omega
  · obtain ⟨r, hr', hm⟩ := run_ok (branch_spec dst src)
    cases r with
    | some w => exact ⟨w, hr'⟩
    | none => exfalso; simp only at hm; omega

/-- `template` never panics. What a thread's variables start as is inside the file and no longer than
they are, and they are aligned to a power of two up to a page. -/
theorem template_spec (h : Good n l) (x filesz memsz align : U64) :
    l.template x filesz memsz align ⦃ r => ∀ t, r = some t → t.at = x ∧ t.size = memsz ∧
      t.part.len.val ≤ t.size.val ∧ t.part.len = filesz ∧ t.part.offset.val + t.part.len.val ≤ n.val ∧
      t.size.val ≤ 2 ^ 32 ∧ t.align.val ∣ 2 ^ 14 ∧ x.val % t.align.val = 0 ⦄ := by
  unfold Layout.template
  rw [page_eq, max_image_eq]
  obtain ⟨a, ha, ha0⟩ : ∃ a : U64, (if align = 0#u64 then ok 1#u64 else ok align) = ok a ∧ a.val ≠ 0 := by
    by_cases hz : align = 0#u64
    · exact ⟨1#u64, by simp [hz], by simp⟩
    · exact ⟨align, by simp [hz], by scalar_tac⟩
  obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec 16384#u64 (y := a) ha0)
  have hmv' : m.val = 16384 % a.val := by simpa using hmv
  simp only [ha, hm, Aeneas.Std.bind_ok]
  by_cases hz : m = 0#u64
  · have hz' : 16384 % a.val = 0 := by rw [← hmv', hz]; rfl
    simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false]
    by_cases h1 : filesz > memsz
    · simp [h1]
    by_cases h2 : memsz > 4294967296#u64
    · simp [h1, h2]
    obtain ⟨o, ho, hov⟩ := run_ok (part_spec h x filesz a)
    simp only [h1, h2, ite_false, ho, Aeneas.Std.bind_ok]
    cases o with
    | none => simp
    | some p =>
      obtain ⟨hp1, hp2, -, hp4, -⟩ := hov p rfl
      simp only [spec_ok, Option.some.injEq]
      rintro _ rfl
      dsimp only
      rw [hp1]
      exact ⟨rfl, rfl, by scalar_tac, rfl, hp2, by scalar_tac, Nat.dvd_of_mod_eq_zero hz', hp4⟩
  · simp [hz]

end

end simee.elfmath
