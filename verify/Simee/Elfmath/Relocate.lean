/-
Proofs about `crates/emu-elfmath`'s `relocate.rs`, relocations and what they lead to
(docs/verification.md).
-/
import Simee.Elfmath.Image

open Aeneas Aeneas.Std Result WP

namespace simee.elfmath

open image relocate

/-- `writes` never panics. It holds only when one writable segment has all 8 bytes. -/
@[step]
theorem writes_spec (segments : Slice Segment) (offset : U64) :
    writes segments offset ⦃ r => r = true →
      ∃ s ∈ segments.val, s.kind = .Variable ∧ Holds s offset.val 8 ⦄ := by
  unfold writes
  step as ⟨r, hr⟩
  split
  · simp
  · rename_i k
    obtain ⟨s, hs, hk, hh⟩ := hr
    cases k <;> simp only [spec_ok, Bool.false_eq_true, false_implies, forall_const]
    exact ⟨s, hs, hk, hh⟩

/-- A relocation that `writes` lets through, in an image that `plan` accepted and sized: its 8 bytes
are in the image, and none is on a page that has a byte of a segment of code or constants. So it
changes no instruction, no table that `table` accepted, and no page whose protection must not be
writable. -/
theorem write_safe (segments : Slice Segment) (n offset span : U64)
    (hp : plan segments n = ok (some span)) (hw : writes segments offset = ok true) :
    offset.val + 8 ≤ span.val ∧
      ∀ b < 8, ∀ t ∈ segments.val, t.kind ≠ .Variable → ∀ y, Holds t y 1 →
        (offset.val + b) / 16384 ≠ y / 16384 := by
  have h1 := plan_spec segments n
  rw [hp] at h1
  simp only [spec_ok] at h1
  obtain ⟨him, -, -, -, hin⟩ := h1
  have h2 := writes_spec segments offset
  rw [hw] at h2
  simp only [spec_ok, forall_const] at h2
  obtain ⟨s, hs, hk, hh⟩ := h2
  have hse := hin s hs
  unfold Holds at hh
  refine ⟨by omega, fun b hb t ht hkt y hy hpage => hkt ?_⟩
  rw [← hk]
  exact (him.one_kind_a_page hs ht (x := offset.val + b) (by unfold Holds; omega) hy hpage).symm

/-- `symbol` never panics. Its answer is entry `n` of the table, whole, where nothing writes. -/
theorem symbol_spec (segments : Slice Segment) (symtab : U64) (n : U32) :
    symbol segments symtab n ⦃ r => ∀ x, r = some x → x.val = symtab.val + 24 * n.val ∧
      ∃ s ∈ segments.val, s.kind ≠ .Variable ∧ Holds s x.val 24 ⦄ := by
  unfold symbol
  rw [max_image_eq]
  split
  · simp
  · have hn := n.hBounds
    simp only [UScalarTy.U32_numBits_eq] at hn
    step as ⟨m, hm⟩
    have hmv : m.val = n.val := by rw [hm]; simp
    step as ⟨k, hk⟩
    step as ⟨x, hx⟩
    step as ⟨b, hb⟩
    split
    · simp only [spec_ok, Option.some.injEq]
      rintro _ rfl
      exact ⟨by omega, hb (by assumption)⟩
    · simp

/-- `name` never panics. Its answer is byte `n` of the string table, all of which is where nothing
writes: a last byte that was 0 stays 0, so the string ends inside the table. -/
theorem name_spec (segments : Slice Segment) (strtab strsz : U64) (n : U32) :
    relocate.name segments strtab strsz n ⦃ r => ∀ x, r = some x →
      x.val = strtab.val + n.val ∧ x.val < strtab.val + strsz.val ∧
      ∃ s ∈ segments.val, s.kind ≠ .Variable ∧ Holds s strtab.val strsz.val ⦄ := by
  unfold relocate.name
  rw [max_image_eq]
  have hn := n.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hn
  step as ⟨m, hm⟩
  have hmv : m.val = n.val := by rw [hm]; simp
  split
  · simp
  · split
    · simp
    · step as ⟨b, hb⟩
      split
      · step as ⟨m', hm'⟩
        have hmv' : m'.val = n.val := by rw [hm']; simp
        step as ⟨x, hx⟩
        simp only [Option.some.injEq]
        rintro _ rfl
        exact ⟨by omega, by scalar_tac, hb (by assumption)⟩
      · simp

/-- `entry` never panics. Its answer is the place of `value` in an image mapped at `base`, and a
whole, aligned instruction of a segment of code is there. -/
theorem entry_spec (segments : Slice Segment) (base value : U64) :
    entry segments base value ⦃ r => ∀ x, r = some x → value.val = base.val + x.val ∧
      x.val % 4 = 0 ∧ ∃ s ∈ segments.val, s.kind = .Code ∧ Holds s x.val 4 ⦄ := by
  unfold entry
  split
  · simp
  · step as ⟨x, hx⟩
    step as ⟨b, hb⟩
    split
    · simp only [spec_ok, Option.some.injEq]
      rintro _ rfl
      exact ⟨by scalar_tac, hb (by assumption)⟩
    · simp

/-! ## The RELR walk -/

/-- At most `k` addresses are left of the word at hand, all below 4 GB and 512 bytes. -/
def Left (w : RelrWalk) (k : Nat) : Prop :=
  k ≤ 63 ∧ w.bits.val < 2 ^ k ∧ w.at.val + 8 * k ≤ 2 ^ 32 + 504

theorem start_spec : RelrWalk.start ⦃ w => Left w 0 ∧ w.next.val = 0 ⦄ := by
  unfold RelrWalk.start Left
  simp

/-- `word` never panics. An even word is an address to relocate; an odd one stands for the 63 words
after the last word's; one it refuses leaves the walk as it was. -/
theorem word_spec (w : RelrWalk) (x : U64) :
    w.word x ⦃ r w' =>
      if r then (∃ k, Left w' k) ∧
        (x.val % 2 = 0 → w'.at = x ∧ w'.bits.val = 1 ∧ w'.next.val = x.val + 8) ∧
        (x.val % 2 = 1 → w.next.val ≠ 0 ∧ w'.at = w.next ∧ w'.bits.val = x.val / 2 ∧
          w'.next.val = w.next.val + 504)
      else w' = w ⦄ := by
  unfold RelrWalk.word Left
  rw [max_image_eq]
  have hx := x.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hx
  step as ⟨i, hi⟩
  split
  · have : x.val % 2 = 0 := by scalar_tac
    split
    · simp
    · step as ⟨j, hj⟩
      simp only [ite_true]
      exact ⟨⟨1, by omega, by simp, by scalar_tac⟩, fun _ => by simp [hj], fun h => by omega⟩
  · have : x.val % 2 = 1 := by scalar_tac
    split
    · simp
    · split
      · simp
      · step as ⟨b, hb⟩
        step as ⟨c, hc⟩
        step as ⟨d, hd⟩
        simp only [ite_true]
        exact ⟨⟨63, by omega, by omega, by scalar_tac⟩, fun h => by omega,
          fun _ => by refine ⟨by scalar_tac, ?_⟩; simp [hb]; scalar_tac⟩

/-- `address` never panics and ends. It gives the address of the lowest bit still set, and drops
that bit and those below it; it gives none only when no bit is set. -/
theorem address_spec (w : RelrWalk) (k : Nat) (h : Left w k) :
    w.address ⦃ r w' => w'.next = w.next ∧ match r with
      | some a => ∃ i < k, w.bits.val.testBit i = true ∧ (∀ j < i, w.bits.val.testBit j = false) ∧
          a.val = w.at.val + 8 * i ∧ w'.at.val = a.val + 8 ∧
          w'.bits.val = w.bits.val / 2 ^ (i + 1) ∧ Left w' (k - (i + 1))
      | none => w.bits.val = 0 ⦄ := by
  obtain ⟨hk, hb, ha⟩ := h
  have loop_ok : RelrWalk.address_loop w ⦃ (o, x, a, b) => x = w.next ∧ match o with
      | some r => ∃ i < k, w.bits.val.testBit i = true ∧ (∀ j < i, w.bits.val.testBit j = false) ∧
          r.val = w.at.val + 8 * i ∧ a.val = r.val + 8 ∧ b.val = w.bits.val / 2 ^ (i + 1)
      | none => w.bits.val = 0 ⦄ := by
    unfold RelrWalk.address_loop
    refine loop.spec_decr_nat (fun s : RelrWalk => s.bits.val)
      (fun s => s.next = w.next ∧ ∃ i ≤ k, s.bits.val = w.bits.val / 2 ^ i ∧ s.at.val = w.at.val + 8 * i ∧
        ∀ j < i, w.bits.val.testBit j = false) _ _ _ ?_ ?_
    · rintro s ⟨hn, i, hik, hbits, hat, hlow⟩
      simp only [RelrWalk.address_loop.body]
      by_cases hz : s.bits = 0#u64
      · simp only [hz, bne_self_eq_false, Bool.false_eq_true, ite_false, spec_ok]
        refine ⟨hn, ?_⟩
        have h0 : w.bits.val / 2 ^ i = 0 := by rw [← hbits, hz]; rfl
        apply Nat.eq_of_testBit_eq
        intro j
        rw [Nat.zero_testBit]
        by_cases hj : j < i
        · exact hlow j hj
        · have hlt : w.bits.val < 2 ^ i := by
            rcases Nat.div_eq_zero_iff.mp h0 with h | h
            · exact absurd h (by positivity)
            · exact h
          exact Nat.testBit_lt_two_pow (lt_of_lt_of_le hlt (Nat.pow_le_pow_right (by decide) (by omega)))
      · have hz' : s.bits.val ≠ 0 := by scalar_tac
        have hik' : i < k := by
          by_contra hc
          have : k = i := by omega
          subst this
          rw [Nat.div_eq_of_lt hb] at hbits
          exact hz' hbits
        have hne : (s.bits != 0#u64) = true := by simp [hz]
        obtain ⟨m, hm, hmv⟩ := run_ok (U64.rem_spec s.bits (y := 2#u64) (by simp))
        obtain ⟨d, hd, hdv⟩ := run_ok (U64.div_spec s.bits (y := 2#u64) (by simp))
        obtain ⟨a, haa, hav⟩ := run_ok (U64.add_spec (x := s.at) (y := 8#u64) (by scalar_tac))
        have hmv' : m.val = w.bits.val / 2 ^ i % 2 := by rw [← hbits]; simpa using hmv
        have hdv' : d.val = w.bits.val / 2 ^ (i + 1) := by
          rw [Nat.pow_succ, ← Nat.div_div_eq_div_mul, ← hbits]; simpa using hdv
        have hav' : a.val = s.at.val + 8 := by simpa using hav
        simp only [hne, ite_true, hm, hd, haa, Aeneas.Std.bind_ok]
        by_cases h1 : m = 1#u64
        · have h1' : m.val = 1 := by simp [h1]
          simp only [h1, ite_true, spec_ok]
          refine ⟨hn, i, hik', ?_, hlow, hat, hav', hdv'⟩
          rw [Nat.testBit_eq_decide_div_mod_eq]
          simp only [decide_eq_true_eq]
          omega
        · have h1' : m.val ≠ 1 := by scalar_tac
          simp only [h1, ite_false, spec_ok]
          refine ⟨⟨hn, i + 1, hik', hdv', by omega, fun j hj => ?_⟩, ?_⟩
          · by_cases hji : j < i
            · exact hlow j hji
            · have : j = i := by omega
              subst this
              rw [Nat.testBit_eq_decide_div_mod_eq]
              simp only [decide_eq_false_iff_not]
              omega
          · have : d.val = s.bits.val / 2 := by simpa using hdv
            omega
    · exact ⟨rfl, 0, by omega, by simp, by simp, by simp⟩
  unfold RelrWalk.address
  obtain ⟨⟨o, x, a, b⟩, hr, hx, hm⟩ := run_ok loop_ok
  rw [hr, Aeneas.Std.bind_ok]
  simp only [spec_ok, Aeneas.Std.uncurry_apply_pair]
  refine ⟨hx, ?_⟩
  cases o with
  | none => exact hm
  | some r =>
    obtain ⟨i, hi, h1, h2, h3, h4, h5⟩ := hm
    refine ⟨i, hi, h1, h2, h3, h4, h5, by omega, ?_, by show a.val + 8 * (k - (i + 1)) ≤ _; omega⟩
    show b.val < _
    rw [h5]
    apply Nat.div_lt_of_lt_mul
    rw [← Nat.pow_add, show i + 1 + (k - (i + 1)) = k by omega]
    exact hb

/-- A loader's loop over one word: its addresses, until there are none. Running out of `fuel` is a
failure, so a theorem that `drain fuel` returns says the loop ends within that many calls. -/
def drain : Nat → RelrWalk → Result (List U64)
  | 0, _ => fail .panic
  | fuel + 1, w => do
    let (r, w1) ← w.address
    match r with
    | none => ok []
    | some a => do
      let rest ← drain fuel w1
      ok (a :: rest)

/-- One word gives at most 63 addresses, each above the one before and below 2^33, and the loop
over it ends. -/
theorem drain_spec (fuel : Nat) (w : RelrWalk) (k : Nat) (h : Left w k) (hf : k < fuel) :
    drain fuel w ⦃ l => l.length ≤ k ∧ l.Pairwise (fun a b => a.val < b.val) ∧
      ∀ a ∈ l, w.at.val ≤ a.val ∧ a.val < 2 ^ 33 ⦄ := by
  induction fuel generalizing w k with
  | zero => omega
  | succ fuel ih =>
    unfold drain
    obtain ⟨⟨r, w1⟩, hr, -, hm⟩ := run_ok (address_spec w k h)
    rw [hr, Aeneas.Std.bind_ok]
    simp only [Aeneas.Std.uncurry_apply_pair]
    cases r with
    | none => simp
    | some a =>
      obtain ⟨i, hi, -, -, h3, h4, -, h6⟩ := hm
      obtain ⟨l, hl, hlen, hp, hall⟩ := run_ok (ih w1 _ h6 (by omega))
      obtain ⟨hk, -, ha⟩ := h
      simp only [hl, Aeneas.Std.bind_ok, spec_ok, List.length_cons, List.pairwise_cons, List.mem_cons, forall_eq_or_imp]
      refine ⟨by omega, ⟨fun b hb => ?_, hp⟩, ⟨by omega, by omega⟩, fun b hb => ?_⟩
      · have := (hall b hb).1; omega
      · have := hall b hb; omega

/-- A loader's loop over a table: every address of every word, or `none` when `word` refuses one. -/
def addresses : List U64 → RelrWalk → Result (Option (List U64))
  | [], _ => ok (some [])
  | x :: rest, w => do
    let (good, w1) ← w.word x
    if good then do
      let here ← drain 64 w1
      -- `drain` works on a copy: the next word starts from `next`, which `address` never changes.
      let after ← addresses rest w1
      match after with
      | none => ok none
      | some l => ok (some (here ++ l))
    else ok none

/-- Whatever a table holds, the walk over it ends without a panic, with at most 63 addresses a word.
Each is below 2^33, so asking `writes` about it is exact, and `write_safe` covers what it allows. -/
theorem addresses_spec (table : List U64) (w : RelrWalk) :
    addresses table w ⦃ r => ∀ l, r = some l → l.length ≤ 63 * table.length ∧ ∀ a ∈ l, a.val < 2 ^ 33 ⦄ := by
  induction table generalizing w with
  | nil => simp [addresses]
  | cons x rest ih =>
    unfold addresses
    obtain ⟨⟨good, w1⟩, hr, hm⟩ := run_ok (word_spec w x)
    rw [hr, Aeneas.Std.bind_ok]
    simp only [Aeneas.Std.uncurry_apply_pair] at hm ⊢
    cases good with
    | false => simp
    | true =>
      simp only [ite_true] at hm ⊢
      obtain ⟨⟨k, hk⟩, -⟩ := hm
      have hk63 := hk.1
      obtain ⟨here, hh, hlen, -, hall⟩ := run_ok (drain_spec 64 w1 k hk (by omega))
      obtain ⟨o, ho, hrest⟩ := run_ok (ih w1)
      simp only [hh, ho, Aeneas.Std.bind_ok]
      cases o with
      | none => simp
      | some l =>
        obtain ⟨h1, h2⟩ := hrest l rfl
        simp only [spec_ok, Option.some.injEq]
        rintro _ rfl
        refine ⟨by simp only [List.length_append, List.length_cons]; omega, fun a ha => ?_⟩
        rcases List.mem_append.mp ha with ha | ha
        · exact (hall a ha).2
        · exact h2 a ha

end simee.elfmath
