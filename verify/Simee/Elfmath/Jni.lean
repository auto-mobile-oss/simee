/-
Proofs about `crates/emu-elfmath`'s `jni.rs`, what a JNI signature passes in registers
(docs/verification.md).
-/
import Simee.Elfmath.Image

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open jni

/-- A type in a JNI signature. -/
inductive Ty where
  /-- `F` or `D`. -/
  | floating (c : U8) (h : c = 70#u8 ∨ c = 68#u8)
  /-- `Z`, `B`, `C`, `S`, `I` or `J`. -/
  | whole (c : U8) (h : c = 90#u8 ∨ c = 66#u8 ∨ c = 67#u8 ∨ c = 83#u8 ∨ c = 73#u8 ∨ c = 74#u8)
  /-- `L`, a name without a `;`, and a `;`. -/
  | named (letters : List U8) (h : 59#u8 ∉ letters)
  /-- `[` and its elements' type. -/
  | array (element : Ty)

/-- How a type is written. -/
def Ty.text : Ty → List U8
  | .floating c _ => [c]
  | .whole c _ => [c]
  | .named letters _ => 76#u8 :: (letters ++ [59#u8])
  | .array t => 91#u8 :: t.text

/-- Whether an argument of this type goes in a floating-point register. -/
def Ty.fp : Ty → Bool
  | .floating _ _ => true
  | _ => false

/-- A reader's state, with its counts as numbers. -/
abbrev Reading := SignaturePart × Nat × Nat

def begins (c : U8) : SignaturePart :=
  if c = 91#u8 then .Element else if c = 76#u8 then .ClassName
  else if c = 70#u8 ∨ c = 68#u8 then .Next
  else if c = 90#u8 ∨ c = 66#u8 ∨ c = 67#u8 ∨ c = 83#u8 ∨ c = 73#u8 ∨ c = 74#u8 then .Next else .Malformed

def next : SignaturePart → U8 → SignaturePart
  | .Next, c => if c = 41#u8 then .Closed else begins c
  | .Element, c => begins c
  | .ClassName, c => if c = 59#u8 then .Next else .ClassName
  | .Closed, _ => .Closed
  | .Malformed, _ => .Malformed

/-- Whether the next byte begins an argument, or is the `)`. -/
def expects : SignaturePart → Bool
  | .Next => true
  | _ => false

/-- One byte read. -/
def read (r : Reading) (c : U8) : Reading :=
  (next r.1 c,
    if expects r.1 = true ∧ c ≠ 41#u8 then
      (if c = 70#u8 ∨ c = 68#u8 then (r.2.1, r.2.2 + 1) else (r.2.1 + 1, r.2.2))
    else r.2)

theorem fraction_eq (c : U8) : fraction c = ok (decide (c = 70#u8 ∨ c = 68#u8)) := by
  unfold fraction
  split <;> simp_all

theorem whole_eq (c : U8) : whole c =
    ok (decide (c = 90#u8 ∨ c = 66#u8 ∨ c = 67#u8 ∨ c = 83#u8 ∨ c = 73#u8 ∨ c = 74#u8)) := by
  unfold whole
  repeat' split
  all_goals simp_all

theorem started_eq (c : U8) : started c = ok (begins c) := by
  unfold started begins
  rw [fraction_eq, whole_eq]
  simp only [Aeneas.Std.bind_ok, decide_eq_true_eq]
  repeat' split
  all_goals rfl

theorem after_eq (p : SignaturePart) (c : U8) : after p c = ok (next p c) := by
  unfold after next
  cases p <;> simp only [started_eq] <;> split <;> rfl

/-- The loop reads every byte after the first `i`, and its counts can't overflow. -/
theorem loop_spec (signature : Slice U8) (len : Usize) (hlen : len = Slice.len signature)
    (p : SignaturePart) (g f i : Usize) (hi : i.val ≤ signature.val.length) (hgf : g.val + f.val ≤ i.val) :
    arguments_loop signature len p g f i ⦃ (p', g', f') =>
      (p', g'.val, f'.val) = (signature.val.drop i.val).foldl read (p, g.val, f.val) ⦄ := by
  unfold arguments_loop
  refine loop.spec_decr_nat (fun s : SignaturePart × Usize × Usize × Usize => signature.val.length - s.2.2.2.val)
    (fun s => s.2.2.2.val ≤ signature.val.length ∧ s.2.1.val + s.2.2.1.val ≤ s.2.2.2.val ∧
      (signature.val.drop s.2.2.2.val).foldl read (s.1, s.2.1.val, s.2.2.1.val) =
        (signature.val.drop i.val).foldl read (p, g.val, f.val)) _ _ _ ?_ ?_
  · rintro ⟨q, a, b, j⟩ ⟨hj, hab, hf⟩
    simp only at hj hab hf
    simp only [arguments_loop.body]
    have hl : len.val = signature.val.length := by rw [hlen]; exact Slice.len_val signature
    by_cases hc : j < len
    · have hc' : j.val < signature.val.length := by scalar_tac
      obtain ⟨c, hcv, hce⟩ := run_ok (Slice.index_usize_spec signature j (by scalar_tac))
      obtain ⟨j', hj', hjv⟩ := run_ok (Usize.add_spec (x := j) (y := 1#usize) (by scalar_tac))
      obtain ⟨a', ha', hav⟩ := run_ok (Usize.add_spec (x := a) (y := 1#usize) (by scalar_tac))
      obtain ⟨b', hb', hbv⟩ := run_ok (Usize.add_spec (x := b) (y := 1#usize) (by scalar_tac))
      have hjv' : j'.val = j.val + 1 := by simpa using hjv
      have hav' : a'.val = a.val + 1 := by simpa using hav
      have hbv' : b'.val = b.val + 1 := by simpa using hbv
      rw [List.drop_eq_getElem_cons hc', ← hce, List.foldl_cons, ← hjv'] at hf
      simp only [hc, ite_true, hcv, hj', ha', hb', after_eq, fraction_eq, Aeneas.Std.bind_ok]
      unfold read at hf
      cases q <;> simp only [Aeneas.Std.bind_ok, ite_true, ite_false, Bool.false_eq_true, expects,
        false_and, true_and, Aeneas.Std.uncurry_apply_pair, spec_ok] at hf ⊢
      · by_cases h41 : c = 41#u8
        · simp only [h41, ne_eq, not_true_eq_false, ite_false, bne_self_eq_false, Bool.false_eq_true,
            Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok] at hf ⊢
          exact ⟨⟨by omega, by omega, hf⟩, by omega⟩
        · have hne : (c != 41#u8) = true := by simp [h41]
          by_cases hfr : c = 70#u8 ∨ c = 68#u8
          · simp only [h41, hne, hfr, ne_eq, not_false_eq_true, ite_true, decide_true,
              Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok] at hf ⊢
            exact ⟨⟨by omega, by omega, by rw [hbv']; exact hf⟩, by omega⟩
          · simp only [h41, hne, hfr, ne_eq, not_false_eq_true, ite_true, ite_false, decide_false,
              Bool.false_eq_true, Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok] at hf ⊢
            exact ⟨⟨by omega, by omega, by rw [hav']; exact hf⟩, by omega⟩
      all_goals exact ⟨⟨by omega, by omega, hf⟩, by omega⟩
    · have hje : j.val = signature.val.length := by scalar_tac
      rw [hje, List.drop_length] at hf
      simp only [hc, ite_false, spec_ok]
      exact hf
  · exact ⟨hi, hgf, rfl⟩

/-- Once closed, or malformed, a reader stays so. -/
theorem stays (l : List U8) (n : Nat × Nat) :
    l.foldl read (.Closed, n) = (.Closed, n) ∧ l.foldl read (.Malformed, n) = (.Malformed, n) := by
  induction l with
  | nil => simp
  | cons c l ih => simpa [read, next, expects] using ih

theorem read_name (letters : List U8) (h : 59#u8 ∉ letters) (n : Nat × Nat) :
    letters.foldl read (.ClassName, n) = (.ClassName, n) := by
  induction letters with
  | nil => rfl
  | cons c l ih =>
    have h1 : c ≠ 59#u8 := fun e => h (by simp [e])
    have h2 : 59#u8 ∉ l := fun e => h (by simp [e])
    simpa [read, next, expects, h1] using ih h2

/-- An element's type counts nothing: its array did. -/
theorem read_element (t : Ty) (n : Nat × Nat) : t.text.foldl read (.Element, n) = (.Next, n) := by
  induction t with
  | floating c h => rcases h with rfl | rfl <;> simp [Ty.text, read, next, expects, begins]
  | whole c h => rcases h with rfl | rfl | rfl | rfl | rfl | rfl <;> simp [Ty.text, read, next, expects, begins]
  | named letters h =>
    simp only [Ty.text, List.foldl_cons, List.foldl_append, List.foldl_nil]
    rw [show read (.Element, n) 76#u8 = (.ClassName, n) by simp [read, next, expects, begins], read_name letters h]
    simp [read, next, expects]
  | array t ih =>
    simp only [Ty.text, List.foldl_cons]
    rw [show read (.Element, n) 91#u8 = (.Element, n) by simp [read, next, expects, begins]]
    exact ih

/-- An argument is counted once, in the registers of its type. -/
theorem read_argument (t : Ty) (g f : Nat) :
    t.text.foldl read (.Next, g, f) = (.Next, if t.fp then (g, f + 1) else (g + 1, f)) := by
  cases t with
  | floating c h => rcases h with rfl | rfl <;> simp [Ty.text, Ty.fp, read, next, expects, begins]
  | whole c h => rcases h with rfl | rfl | rfl | rfl | rfl | rfl <;> simp [Ty.text, Ty.fp, read, next, expects, begins]
  | named letters h =>
    simp only [Ty.text, List.foldl_cons, List.foldl_append, List.foldl_nil]
    rw [show read (.Next, g, f) 76#u8 = (.ClassName, g + 1, f) by simp [read, next, expects, begins], read_name letters h]
    simp [read, next, expects, Ty.fp]
  | array t =>
    simp only [Ty.text, List.foldl_cons]
    rw [show read (.Next, g, f) 91#u8 = (.Element, g + 1, f) by simp [read, next, expects, begins], read_element]
    simp [Ty.fp]

theorem read_arguments (ts : List Ty) (g f : Nat) :
    (ts.flatMap Ty.text).foldl read (.Next, g, f) =
      (.Next, g + ts.countP (fun t => !t.fp), f + ts.countP Ty.fp) := by
  induction ts generalizing g f with
  | nil => simp
  | cons t ts ih =>
    rw [List.flatMap_cons, List.foldl_append, read_argument]
    cases h : t.fp <;> simp [ih, h] <;> omega

/-- `arguments` on a signature's text, `(`, the arguments' types, `)` and anything: how many are in
general registers and how many in floating-point ones. -/
theorem arguments_counts (signature : Slice U8) (ts : List Ty) (rest : List U8)
    (h : signature.val = 40#u8 :: (ts.flatMap Ty.text ++ 41#u8 :: rest)) :
    arguments signature ⦃ r => ∃ a, r = some a ∧ a.general.val = ts.countP (fun t => !t.fp) ∧
      a.floating.val = ts.countP Ty.fp ⦄ := by
  have hpos : 0 < signature.val.length := by rw [h]; simp
  unfold arguments
  have hl : (Slice.len signature).val = signature.val.length := Slice.len_val signature
  have h0 : ¬ Slice.len signature = 0#usize := by scalar_tac
  obtain ⟨c, hc, hcv⟩ := run_ok (Slice.index_usize_spec signature 0#usize (by scalar_tac))
  have hc40 : c = 40#u8 := by
    rw [hcv]; simp [h]
  obtain ⟨⟨p, g, f⟩, hr, hrv⟩ := run_ok (loop_spec signature (Slice.len signature) rfl .Next 0#usize 0#usize 1#usize
    (by scalar_tac) (by simp))
  have hrun : (p, g.val, f.val) = (SignaturePart.Closed, ts.countP (fun t => !t.fp), ts.countP Ty.fp) := by
    rw [hrv, h]
    simp only [UScalar.ofNatCore_val_eq, List.drop_succ_cons, List.drop_zero, List.foldl_append, read_arguments]
    rw [List.foldl_cons, show ∀ n, read (.Next, n) 41#u8 = (.Closed, n) by intro n; simp [read, next, expects], (stays _ _).1]
    simp
  obtain ⟨rfl, hg, hf⟩ : p = .Closed ∧ g.val = _ ∧ f.val = _ := by simpa using hrun
  simp only [h0, ite_false, hc, hc40, bne_self_eq_false, Bool.false_eq_true, hr, Aeneas.Std.bind_ok,
    Aeneas.Std.uncurry_apply_pair, ite_true, spec_ok]
  exact ⟨_, rfl, hg, hf⟩

/-- `arguments` never panics and ends, whatever the bytes. -/
theorem arguments_total (signature : Slice U8) : arguments signature ⦃ _r => True ⦄ := by
  unfold arguments
  have hl : (Slice.len signature).val = signature.val.length := Slice.len_val signature
  by_cases h0 : Slice.len signature = 0#usize
  · simp [h0]
  · obtain ⟨c, hc, -⟩ := run_ok (Slice.index_usize_spec signature 0#usize (by scalar_tac))
    obtain ⟨⟨p, g, f⟩, hr, -⟩ := run_ok (loop_spec signature (Slice.len signature) rfl .Next 0#usize 0#usize 1#usize
      (by scalar_tac) (by simp))
    simp only [h0, ite_false, hc, Aeneas.Std.bind_ok]
    split
    · simp
    · simp only [hr, Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair]
      cases p <;> simp

/-- What is left to read from each state, when the reader ends closed. -/
theorem closes (l : List U8) :
    (∀ n m, l.foldl read (.Next, n) = (.Closed, m) → ∃ (ts : List Ty) (rest : List U8), l = ts.flatMap Ty.text ++ 41#u8 :: rest) ∧
    (∀ n m, l.foldl read (.Element, n) = (.Closed, m) →
      ∃ (t : Ty) (ts : List Ty) (rest : List U8), l = t.text ++ (ts.flatMap Ty.text ++ 41#u8 :: rest)) ∧
    (∀ n m, l.foldl read (.ClassName, n) = (.Closed, m) →
      ∃ (letters : List U8) (ts : List Ty) (rest : List U8), 59#u8 ∉ letters ∧
        l = letters ++ 59#u8 :: (ts.flatMap Ty.text ++ 41#u8 :: rest)) := by
  induction l with
  | nil => simp
  | cons c l ih =>
    obtain ⟨i1, i2, i3⟩ := ih
    -- A type's first byte, read where one may begin.
    have type_at : ∀ n m, l.foldl read (begins c, n) = (.Closed, m) →
        ∃ (t : Ty) (ts : List Ty) (rest : List U8), c :: l = t.text ++ (ts.flatMap Ty.text ++ 41#u8 :: rest) := by
      intro n m h
      unfold begins at h
      split at h
      · rename_i hc
        obtain ⟨t, ts, rest, rfl⟩ := i2 n m h
        exact ⟨.array t, ts, rest, by simp [Ty.text, hc]⟩
      · split at h
        · rename_i hc
          obtain ⟨letters, ts, rest, hn, rfl⟩ := i3 n m h
          exact ⟨.named letters hn, ts, rest, by simp [Ty.text, hc]⟩
        · split at h
          · rename_i hc
            obtain ⟨ts, rest, rfl⟩ := i1 n m h
            exact ⟨.floating c hc, ts, rest, by simp [Ty.text]⟩
          · split at h
            · rename_i hc
              obtain ⟨ts, rest, rfl⟩ := i1 n m h
              exact ⟨.whole c hc, ts, rest, by simp [Ty.text]⟩
            · rw [(stays l n).2] at h
              simp at h
    refine ⟨fun n m h => ?_, fun n m h => ?_, fun n m h => ?_⟩
    · rw [List.foldl_cons] at h
      by_cases hc : c = 41#u8
      · exact ⟨[], l, by simp [hc]⟩
      · obtain ⟨t, ts, rest, he⟩ := type_at _ m (by simpa only [read, next, expects, hc, ite_false] using h)
        exact ⟨t :: ts, rest, by rw [he]; simp⟩
    · rw [List.foldl_cons] at h
      exact type_at n m (by simpa only [read, next, expects, expects, Bool.false_eq_true, false_and, ite_false] using h)
    · rw [List.foldl_cons] at h
      by_cases hc : c = 59#u8
      · obtain ⟨ts, rest, rfl⟩ := i1 n m (by simpa [read, next, expects, hc] using h)
        exact ⟨[], ts, rest, by simp, by simp [hc]⟩
      · obtain ⟨letters, ts, rest, hn, rfl⟩ := i3 n m (by simpa [read, next, expects, hc] using h)
        exact ⟨c :: letters, ts, rest, by simp [hn, Ne.symm hc], by simp⟩

/-- `arguments` accepts nothing else: what it counted was `(`, types, and `)`. -/
theorem arguments_well_formed (signature : Slice U8) (a : Arguments)
    (h : arguments signature = ok (some a)) :
    ∃ (ts : List Ty) (rest : List U8), signature.val = 40#u8 :: (ts.flatMap Ty.text ++ 41#u8 :: rest) := by
  unfold arguments at h
  have hl : (Slice.len signature).val = signature.val.length := Slice.len_val signature
  by_cases h0 : Slice.len signature = 0#usize
  · simp [h0] at h
  · obtain ⟨c, hc, hcv⟩ := run_ok (Slice.index_usize_spec signature 0#usize (by scalar_tac))
    obtain ⟨⟨p, g, f⟩, hr, hrv⟩ := run_ok (loop_spec signature (Slice.len signature) rfl .Next 0#usize 0#usize 1#usize
      (by scalar_tac) (by simp))
    simp only [h0, ite_false, hc, Aeneas.Std.bind_ok] at h
    split at h
    · simp at h
    · rename_i hc40
      have hc40' : c = 40#u8 := by
        apply UScalar.eq_of_val_eq
        simpa using hc40
      simp only [hr, Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair] at h
      cases p <;> simp at h
      obtain ⟨ts, rest, hd⟩ := (closes _).1 _ _ hrv.symm
      refine ⟨ts, rest, ?_⟩
      have hpos : 0 < signature.val.length := by scalar_tac
      rw [← hd, ← hc40', hcv]
      have := List.drop_eq_getElem_cons hpos
      simpa using this

/-- `in_registers` never panics, for any `before`. When it holds the signature is well formed, and
with `before` registers taken every argument has one of its kind: at most 8 of each. -/
theorem in_registers_spec (signature : Slice U8) (before : Usize) :
    in_registers signature before ⦃ r => r = true → ∃ (ts : List Ty) (rest : List U8),
      signature.val = 40#u8 :: (ts.flatMap Ty.text ++ 41#u8 :: rest) ∧
      before.val + ts.countP (fun t => !t.fp) ≤ 8 ∧ ts.countP Ty.fp ≤ 8 ⦄ := by
  unfold in_registers
  obtain ⟨o, ho, -⟩ := run_ok (arguments_total signature)
  rw [ho, Aeneas.Std.bind_ok]
  cases o with
  | none => simp
  | some a =>
    obtain ⟨ts, rest, hs⟩ := arguments_well_formed signature a ho
    have hcount := arguments_counts signature ts rest hs
    rw [ho] at hcount
    simp only [spec_ok, Option.some.injEq] at hcount
    obtain ⟨_, rfl, hg, hf⟩ := hcount
    dsimp only
    split
    · step as ⟨i, hi⟩
      split
      · simp only [spec_ok, decide_eq_true_eq]
        intro h
        exact ⟨ts, rest, hs, by scalar_tac, by scalar_tac⟩
      · simp
    · simp

/-- Where an argument passed in memory goes: `Reader.step` never panics. It moves as `arguments`
does, and gives a size, one of 1, 2, 4 and 8, for exactly the bytes that `arguments` counts. -/
theorem reader_step_spec (r : jni.Reader) (c : U8) (g f : Nat) :
    r.step c ⦃ o r' => r'.part = next r.part c ∧
      (∀ n, o = some n → n.val = 1 ∨ n.val = 2 ∨ n.val = 4 ∨ n.val = 8) ∧
      (read (r.part, g, f) c).2.1 + (read (r.part, g, f) c).2.2 = g + f + (if o.isSome then 1 else 0) ⦄ := by
  obtain ⟨n, hn, hnv⟩ : ∃ n, jni.size c = ok n ∧ (n.val = 1 ∨ n.val = 2 ∨ n.val = 4 ∨ n.val = 8) := by
    unfold jni.size
    repeat' split
    all_goals exact ⟨_, rfl, by simp⟩
  unfold jni.Reader.step
  obtain ⟨p⟩ := r
  cases p <;> simp only [Aeneas.Std.bind_ok, Aeneas.Std.uncurry_apply_pair, after_eq, hn, ite_true,
    Bool.false_eq_true, ite_false, read, expects, true_and, false_and]
  · by_cases h41 : c = 41#u8
    · simp [h41]
    · by_cases hf : c = 70#u8 ∨ c = 68#u8
      · simp [h41, hf, hnv]; omega
      · simp [h41, hf, hnv]; omega
  all_goals simp

/-- `packed` never panics. The place it gives, counted in `size`s, is the first at or after `last`. -/
theorem packed_spec (last size : U64) :
    packed last size ⦃ r => match r with
      | some k => last.val ≤ k.val * size.val ∧ k.val * size.val < last.val + size.val ∧ k.val ≤ 2040
      | none => size.val = 0 ∨ 2040 < last.val ⦄ := by
  unfold packed
  simp only [jni.MOST_ARGUMENTS]
  by_cases h0 : size = 0#u64
  · simp [h0]
  · have h0' : size.val ≠ 0 := by scalar_tac
    obtain ⟨m, hm, hmv⟩ := run_ok (U64.mul_spec (x := 8#u64) (y := 255#u64) (by scalar_tac))
    have hmv' : m.val = 2040 := by simpa using hmv
    simp only [h0, ite_false, hm, Aeneas.Std.bind_ok]
    by_cases hb : last > m
    · simp only [hb, ite_true, spec_ok]
      right; scalar_tac
    · have hb' : last.val ≤ 2040 := by scalar_tac
      obtain ⟨q, hq, hqv⟩ := run_ok (U64.div_spec last (y := size) h0')
      obtain ⟨t, ht, htv⟩ := run_ok (U64.rem_spec last (y := size) h0')
      have hdm := Nat.div_add_mod last.val size.val
      have hlt := Nat.mod_lt last.val (Nat.pos_of_ne_zero h0')
      have hle : last.val / size.val ≤ last.val := Nat.div_le_self _ _
      simp only [hb, ite_false, hq, ht, Aeneas.Std.bind_ok]
      by_cases hz : t = 0#u64
      · have hz' : last.val % size.val = 0 := by rw [← htv, hz]; rfl
        obtain ⟨k, hk, hkv⟩ := run_ok (U64.add_spec (x := q) (y := 0#u64) (by scalar_tac))
        have hkv' : k.val = last.val / size.val := by rw [hkv, hqv]; simp
        simp only [hz, ite_true, hk, Aeneas.Std.bind_ok, spec_ok]
        rw [hkv', Nat.mul_comm]
        exact ⟨by omega, by omega, by omega⟩
      · have hz' : last.val % size.val ≠ 0 := by rw [← htv]; scalar_tac
        have hqb : last.val / size.val < last.val ∨ size.val = 1 := by
          by_cases h1 : size.val = 1
          · exact Or.inr h1
          · exact Or.inl (Nat.div_lt_self (by by_contra h; simp [Nat.eq_zero_of_not_pos h] at hz') (by omega))
        have hs1 : size.val ≠ 1 := fun h => hz' (by rw [h, Nat.mod_one])
        obtain ⟨k, hk, hkv⟩ := run_ok (U64.add_spec (x := q) (y := 1#u64) (by scalar_tac))
        have hkv' : k.val = last.val / size.val + 1 := by rw [hkv, hqv]; simp
        simp only [hz, ite_false, hk, Aeneas.Std.bind_ok, spec_ok]
        rw [hkv', Nat.add_mul, Nat.mul_comm, Nat.one_mul]
        exact ⟨by omega, by omega, by omega⟩

end simee.elfmath
