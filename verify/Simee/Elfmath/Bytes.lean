/-
Proofs about `crates/emu-elfmath`'s `bytes.rs`, the file's numbers and symbol counts
(docs/verification.md).
-/
import Simee.Elfmath.Image

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open bytes

/-- A length as a 64-bit number is the length: a machine has no wider addresses. -/
theorem len_cast (data : Slice U8) : (UScalar.cast .U64 (Slice.len data)).val = data.val.length := by
  rw [UScalar.cast_val_mod_pow_greater_numBits_eq]
  · exact Slice.len_val data
  · rcases System.Platform.numBits_eq with h | h <;> simp [UScalarTy.numBits, h]

/-- A place in a file is one in memory. -/
theorem place_cast (data : Slice U8) (x : U64) (h : x.val ≤ data.val.length) :
    (UScalar.cast .Usize x).val = x.val := by
  apply UScalar.cast_val_mod_pow_of_inBounds_eq
  have hl : (Slice.len data).val = data.val.length := Slice.len_val data
  have := (Slice.len data).hBounds
  omega

/-- `u32_at` never panics, for any place. It reads the 4 bytes there, and only when they all are. -/
theorem u32_at_spec (data : Slice U8) (x : U64) :
    u32_at data x ⦃ r => match r with
      | some v => ∃ h : x.val + 4 ≤ data.val.length, v.val = data.val[x.val].val + 2 ^ 8 * data.val[x.val + 1].val +
          2 ^ 16 * data.val[x.val + 2].val + 2 ^ 24 * data.val[x.val + 3].val
      | none => data.val.length < x.val + 4 ⦄ := by
  unfold u32_at
  have hl : (Slice.len data).val = data.val.length := Slice.len_val data
  have hmax := data.property
  have hc : (UScalar.cast .U64 (Slice.len data)).val = data.val.length := len_cast data
  obtain ⟨b, hb, hbv⟩ := run_ok (fits_spec x 4#u64 (UScalar.cast .U64 (Slice.len data)))
  simp only [lift, hb, Aeneas.Std.bind_ok]
  cases b
  · simp only [Bool.false_eq_true, ite_false, spec_ok]
    have : ¬ (x.val + (4#u64 : U64).val ≤ (UScalar.cast .U64 (Slice.len data)).val) := fun h => by simpa using hbv.mpr h
    scalar_tac
  · have hin : x.val + 4 ≤ data.val.length := by
      have := hbv.mp rfl
      scalar_tac
    simp only [ite_true]
    have hi : (UScalar.cast .Usize x).val = x.val := place_cast data x (by omega)
    generalize hig : (UScalar.cast .Usize x : Usize) = i at *
    obtain ⟨i1, h1, h1v⟩ := run_ok (Usize.add_spec (x := i) (y := 1#usize) (by scalar_tac))
    obtain ⟨i2, h2, h2v⟩ := run_ok (Usize.add_spec (x := i) (y := 2#usize) (by scalar_tac))
    obtain ⟨i3, h3, h3v⟩ := run_ok (Usize.add_spec (x := i) (y := 3#usize) (by scalar_tac))
    have h1v' : i1.val = x.val + 1 := by scalar_tac
    have h2v' : i2.val = x.val + 2 := by scalar_tac
    have h3v' : i3.val = x.val + 3 := by scalar_tac
    obtain ⟨a, ha, hav⟩ := run_ok (Slice.index_usize_spec data i (by scalar_tac))
    obtain ⟨b, hb', hbv'⟩ := run_ok (Slice.index_usize_spec data i1 (by scalar_tac))
    obtain ⟨c, hc', hcv⟩ := run_ok (Slice.index_usize_spec data i2 (by scalar_tac))
    obtain ⟨d, hd, hdv⟩ := run_ok (Slice.index_usize_spec data i3 (by scalar_tac))
    simp only [ha, h1, hb', h2, hc', h3, hd, Aeneas.Std.bind_ok]
    have ea : data.val[x.val] = a := by rw [hav]; simp [hi]
    have eb : data.val[x.val + 1] = b := by rw [hbv']; simp [h1v']
    have ec : data.val[x.val + 2] = c := by rw [hcv]; simp [h2v']
    have ed : data.val[x.val + 3] = d := by rw [hdv]; simp [h3v']
    step*

/-- `u64_at` never panics, for any place, and answers exactly when the 8 bytes are there. -/
theorem u64_at_spec (data : Slice U8) (x : U64) :
    u64_at data x ⦃ r => match r with
      | some v => x.val + 8 ≤ data.val.length ∧ ∃ low high : U32, u32_at data x = ok (some low) ∧
          (∃ y : U64, y.val = x.val + 4 ∧ u32_at data y = ok (some high)) ∧ v.val = low.val + 2 ^ 32 * high.val
      | none => data.val.length < x.val + 8 ⦄ := by
  unfold u64_at
  have hl : (Slice.len data).val = data.val.length := Slice.len_val data
  have hmax := data.property
  have hc : (UScalar.cast .U64 (Slice.len data)).val = data.val.length := len_cast data
  obtain ⟨b, hb, hbv⟩ := run_ok (fits_spec x 8#u64 (UScalar.cast .U64 (Slice.len data)))
  simp only [lift, hb, Aeneas.Std.bind_ok]
  cases b
  · simp only [Bool.false_eq_true, ite_false, spec_ok]
    have : ¬ (x.val + (8#u64 : U64).val ≤ (UScalar.cast .U64 (Slice.len data)).val) := fun h => by simpa using hbv.mpr h
    scalar_tac
  · have hin : x.val + 8 ≤ data.val.length := by
      have := hbv.mp rfl
      scalar_tac
    obtain ⟨y, hy, hyv⟩ := run_ok (U64.add_spec (x := x) (y := 4#u64) (by scalar_tac))
    have hyv' : y.val = x.val + 4 := by simpa using hyv
    obtain ⟨o, ho, hov⟩ := run_ok (u32_at_spec data x)
    obtain ⟨o', ho', hov'⟩ := run_ok (u32_at_spec data y)
    simp only [ite_true, ho, hy, ho', Aeneas.Std.bind_ok]
    cases o with
    | none => simp only at hov; omega
    | some low =>
      cases o' with
      | none => simp only at hov'; omega
      | some high =>
        have hlow := low.hBounds
        have hhigh := high.hBounds
        simp only
        step*

/-- `largest` never panics and ends. -/
theorem largest_spec (table : Slice U8) (start count : U64) (hs : start.val ≤ 2 ^ 36) (hc : count.val < 2 ^ 32) :
    largest table start count ⦃ r => ∀ m, r = some m → m.val < 2 ^ 32 ⦄ := by
  unfold largest largest_loop
  refine loop.spec_decr_nat (fun s : U64 × U64 => count.val - s.2.val)
    (fun s => s.2.val ≤ count.val ∧ s.1.val < 2 ^ 32) _ _ _ ?_ ?_
  · rintro ⟨last, i⟩ ⟨hi, hl⟩
    simp only at hi hl
    simp only [largest_loop.body]
    by_cases h : i < count
    · have h' : i.val < count.val := by scalar_tac
      obtain ⟨a, ha, hav⟩ := run_ok (U64.mul_spec (x := 4#u64) (y := i) (by scalar_tac))
      have hav' : a.val = 4 * i.val := by simpa using hav
      obtain ⟨b, hb, -⟩ := run_ok (U64.add_spec (x := start) (y := a) (by scalar_tac))
      obtain ⟨o, ho, -⟩ := run_ok (u32_at_spec table b)
      obtain ⟨j, hj, hjv⟩ := run_ok (U64.add_spec (x := i) (y := 1#u64) (by scalar_tac))
      have hjv' : j.val = i.val + 1 := by simpa using hjv
      simp only [h, ite_true, ha, hb, ho, Aeneas.Std.bind_ok]
      cases o with
      | none => simp
      | some w =>
        have hw := w.hBounds
        have hwc : (UScalar.cast .U64 w).val = w.val := by scalar_tac
        simp only [lift, Aeneas.Std.bind_ok]
        by_cases hg : UScalar.cast .U64 w > last
        · simp only [hg, ite_true, hj, Aeneas.Std.bind_ok, spec_ok]
          exact ⟨⟨by omega, by rw [hwc]; simpa using hw⟩, by omega⟩
        · simp only [hg, ite_false, hj, Aeneas.Std.bind_ok, spec_ok]
          exact ⟨⟨by omega, hl⟩, by omega⟩
    · simp only [h, ite_false, spec_ok, Option.some.injEq]
      rintro _ rfl
      exact hl
  · exact ⟨by simp, by simp⟩

/-- `chain_end` never panics and ends, and counts at least the symbol it began with. -/
theorem chain_end_spec (table : Slice U8) (chains first last : U64) (hc : chains.val ≤ 2 ^ 37)
    (hf : first.val ≤ last.val) (hl : last.val < 2 ^ 32) :
    chain_end table chains first last ⦃ r => ∀ m, r = some m → last.val < m.val ⦄ := by
  unfold chain_end chain_end_loop
  refine loop.spec_decr_nat (fun s : U64 => 2 ^ 32 - s.val) (fun s => last.val ≤ s.val ∧ s.val < 2 ^ 32) _ _ _ ?_ ?_
  · rintro s ⟨h1, h2⟩
    simp only [chain_end_loop.body]
    by_cases h : s < 4294967295#u64
    · have h' : s.val < 4294967295 := by scalar_tac
      obtain ⟨a, ha, hav⟩ := run_ok (U64.sub_spec (x := s) (y := first) (by scalar_tac))
      have hav' : a.val = s.val - first.val := by scalar_tac
      obtain ⟨b, hb, hbv⟩ := run_ok (U64.mul_spec (x := 4#u64) (y := a) (by scalar_tac))
      have hbv' : b.val = 4 * a.val := by simpa using hbv
      obtain ⟨c, hc', -⟩ := run_ok (U64.add_spec (x := chains) (y := b) (by scalar_tac))
      obtain ⟨o, ho, -⟩ := run_ok (u32_at_spec table c)
      obtain ⟨j, hj, hjv⟩ := run_ok (U64.add_spec (x := s) (y := 1#u64) (by scalar_tac))
      have hjv' : j.val = s.val + 1 := by simpa using hjv
      simp only [h, ite_true, ha, hb, hc', ho, Aeneas.Std.bind_ok]
      cases o with
      | none => simp
      | some w =>
        obtain ⟨m, hm, -⟩ := run_ok (U32.rem_spec w (y := 2#u32) (by simp))
        simp only [hm, Aeneas.Std.bind_ok]
        by_cases h1' : m = 1#u32
        · have hsc : (UScalar.cast .U32 s).val = s.val := by scalar_tac
          obtain ⟨e, he, hev⟩ := run_ok (U32.add_spec (x := UScalar.cast .U32 s) (y := 1#u32) (by scalar_tac))
          have hev' : e.val = s.val + 1 := by rw [← hsc]; simpa using hev
          simp only [h1', ite_true, lift, he, Aeneas.Std.bind_ok, spec_ok, Option.some.injEq]
          rintro _ rfl
          omega
        · simp only [h1', ite_false, hj, Aeneas.Std.bind_ok, spec_ok]
          exact ⟨⟨by omega, by omega⟩, by omega⟩
    · simp [h]
  · exact ⟨le_refl _, hl⟩

/-- `gnu_symbols` never panics and ends, whatever the table says of itself. -/
theorem gnu_symbols_total (table : Slice U8) : gnu_symbols table ⦃ _r => True ⦄ := by
  unfold gnu_symbols
  obtain ⟨o, ho, -⟩ := run_ok (u32_at_spec table 0#u64)
  obtain ⟨o1, ho1, -⟩ := run_ok (u32_at_spec table 4#u64)
  obtain ⟨o2, ho2, -⟩ := run_ok (u32_at_spec table 8#u64)
  simp only [ho, ho1, ho2, Aeneas.Std.bind_ok]
  rcases o with _ | a
  · simp
  rcases o1 with _ | b
  · simp
  rcases o2 with _ | c
  · simp
  have ha := a.hBounds
  have hb := b.hBounds
  have hc := c.hBounds
  simp only [UScalarTy.U32_numBits_eq] at ha hb hc
  have hac : (UScalar.cast .U64 a).val = a.val := by scalar_tac
  have hbc : (UScalar.cast .U64 b).val = b.val := by scalar_tac
  have hcc : (UScalar.cast .U64 c).val = c.val := by scalar_tac
  simp only [lift, Aeneas.Std.bind_ok]
  obtain ⟨i, hi, hiv⟩ := run_ok (U64.mul_spec (x := 8#u64) (y := UScalar.cast .U64 c) (by scalar_tac))
  have hiv' : i.val = 8 * c.val := by rw [← hcc]; simpa using hiv
  obtain ⟨start, hs, hsv⟩ := run_ok (U64.add_spec (x := 16#u64) (y := i) (by scalar_tac))
  have hsv' : start.val = 16 + i.val := by simpa using hsv
  obtain ⟨o3, ho3, h3⟩ := run_ok (largest_spec table start (UScalar.cast .U64 a) (by omega) (by omega))
  simp only [hi, hs, ho3, Aeneas.Std.bind_ok]
  rcases o3 with _ | last
  · simp
  have hlast := h3 last rfl
  by_cases hlt : last < UScalar.cast .U64 b
  · simp [hlt]
  · have hlt' : b.val ≤ last.val := by rw [← hbc]; scalar_tac
    obtain ⟨j, hj, hjv⟩ := run_ok (U64.mul_spec (x := 4#u64) (y := UScalar.cast .U64 a) (by scalar_tac))
    have hjv' : j.val = 4 * a.val := by rw [← hac]; simpa using hjv
    obtain ⟨k, hk, hkv⟩ := run_ok (U64.add_spec (x := start) (y := j) (by scalar_tac))
    have hkv' : k.val = start.val + j.val := by simpa using hkv
    obtain ⟨r, hr, -⟩ := run_ok (chain_end_spec table k (UScalar.cast .U64 b) last (by omega) (by omega) hlast)
    simp only [hlt, ite_false, hj, hk, hr, Aeneas.Std.bind_ok, spec_ok]

/-- `strings_end` never panics. When it holds, a 0 follows every byte of the table or is that byte:
no string runs out of it. -/
theorem strings_end_spec (names : Slice U8) :
    strings_end names ⦃ r => r = true → ∀ i < names.val.length, ∃ j, i ≤ j ∧ ∃ h : j < names.val.length,
      names.val[j].val = 0 ⦄ := by
  unfold strings_end
  have hl : (Slice.len names).val = names.val.length := Slice.len_val names
  by_cases h0 : Slice.len names = 0#usize
  · simp [h0]
  · have h0' : 0 < names.val.length := by scalar_tac
    obtain ⟨i, hi, hiv⟩ := run_ok (Usize.sub_spec (x := Slice.len names) (y := 1#usize) (by scalar_tac))
    have hiv' : i.val = names.val.length - 1 := by scalar_tac
    obtain ⟨c, hc, hcv⟩ := run_ok (Slice.index_usize_spec names i (by scalar_tac))
    simp only [h0, ite_false, hi, hc, Aeneas.Std.bind_ok, spec_ok, decide_eq_true_eq]
    intro hz k hk
    refine ⟨i.val, by omega, by omega, ?_⟩
    have : names.val[i.val]'(by omega) = c := by rw [hcv]
    rw [this, hz]; rfl

end simee.elfmath
