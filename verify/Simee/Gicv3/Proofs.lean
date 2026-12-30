/-
Proofs about `crates/emu-gicv3`, the GICv3 and generic timer of simee's software arm64 CPU
(docs/verification.md). `Simee/Gicv3/Code/` is Aeneas's translation of that crate: scripts/verify.sh
regenerates it and fails when the committed copy is stale.

The guest writes the registers, so no theorem assumes anything of a state, a value or a count. A
theorem of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what
it returns.
-/
import Aeneas
import Simee.Gicv3.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.gicv3

instance : Inhabited bank.Bank :=
  ⟨⟨0#u32, 0#u32, 0#u32, 0#u32, 0#u32, 0#u32, Array.repeat 32#usize 0#u8⟩⟩

/-- A specification names the value a function returns. -/
theorem ok_of_spec {α} {x : Result α} {p : α → Prop} (h : spec x p) : ∃ v, x = ok v ∧ p v := by
  cases x <;> simp_all

/-! ## Words, by their bits -/

/-- Bit `i` of a word. -/
def bit (w : U32) (i : Nat) : Bool := w.bv.getLsbD i

theorem bit_or (a b : U32) (i : Nat) : bit (a ||| b) i = (bit a i || bit b i) := by simp [bit]
theorem bit_and (a b : U32) (i : Nat) : bit (a &&& b) i = (bit a i && bit b i) := by simp [bit]
theorem bit_not (a : U32) (i : Nat) (h : i < 32) : bit (~~~a) i = !bit a i := by simp [bit, h]
theorem bit_testBit (a : U32) (i : Nat) : bit a i = a.val.testBit i := rfl
@[simp] theorem bit_zero (i : Nat) : bit 0#u32 i = false := by simp [bit_testBit]

/-- A word is 0 exactly when no bit of it is set. -/
theorem zero_iff (w : U32) : w = 0#u32 ↔ ∀ i < 32, bit w i = false := by
  constructor
  · rintro rfl i -; simp
  · intro h
    apply UScalar.eq_of_val_eq
    apply Nat.eq_of_testBit_eq
    intro i
    by_cases hi : i < 32
    · simpa [bit_testBit] using h i hi
    · have : w.val < 2 ^ i := Nat.lt_of_lt_of_le (by scalar_tac : w.val < 2 ^ 32) (Nat.pow_le_pow_right (by decide) (by omega))
      simp [Nat.testBit_lt_two_pow this]

/-- A one-bit word, as `1 << s` makes it. -/
theorem one_bit (s : U32) (h : s.val < 32) :
    (1#u32 <<< s : Result U32) ⦃ m => ∀ i < 32, bit m i = decide (i = s.val) ⦄ := by
  step as ⟨m, hm, hb⟩
  rename_i i hi
  rw [bit_testBit, hm, U32.size_eq, show (4294967296 : Nat) = 2 ^ 32 by rfl, Nat.testBit_mod_two_pow,
    Nat.one_shiftLeft, Nat.testBit_two_pow]
  simp [hi, eq_comm]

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
      have := key n hn
      rw [h0] at this
      simp [hg] at this
    simp [this]

theorem one_bit8 (s : U8) (h : s.val < 32) :
    (1#u32 <<< s : Result U32) ⦃ m => ∀ i < 32, bit m i = decide (i = s.val) ⦄ := by
  step as ⟨m, hm, hb⟩
  rename_i i hi
  rw [bit_testBit, hm, U32.size_eq, show (4294967296 : Nat) = 2 ^ 32 by rfl, Nat.testBit_mod_two_pow,
    Nat.one_shiftLeft, Nat.testBit_two_pow]
  simp [hi, eq_comm]

theorem usize_val (x : U32) : (UScalar.cast .Usize x).val = x.val := by
  rw [UScalar.cast_val_eq]
  have := x.hBounds
  rcases System.Platform.numBits_eq with h | h <;> simp [UScalarTy.numBits, h] at * <;> omega

/-! ## The bank -/

/-- Pending, as `GICD_ISPENDR` reads it: latched, or level-sensitive with its line up. -/
def pendingBit (b : bank.Bank) (i : Nat) : Bool := bit b.latched i || (bit b.line i && !bit b.edge i)

/-- Interrupt `i` of the bank can be taken: pending, enabled, not active, of an enabled group. -/
def takable (b : bank.Bank) (g0 g1 : Bool) (i : Nat) : Bool :=
  pendingBit b i && bit b.enabled i && !bit b.active i && ((g0 && !bit b.group i) || (g1 && bit b.group i))

@[step]
theorem pending_spec (b : bank.Bank) :
    bank.Bank.pending b ⦃ m => ∀ i < 32, bit m i = pendingBit b i ⦄ := by
  unfold bank.Bank.pending
  simp only [lift, Aeneas.Std.bind_ok, spec_ok]
  intro i hi
  rw [bit_or, bit_and, bit_not _ _ hi]
  rfl

@[step]
theorem candidates_spec (b : bank.Bank) (g0 g1 : Bool) :
    bank.Bank.candidates b g0 g1 ⦃ m => ∀ i < 32, bit m i = takable b g0 g1 i ⦄ := by
  unfold bank.Bank.candidates
  cases g0 <;> cases g1 <;> simp only [lift, Aeneas.Std.bind_ok, Bool.false_eq_true, ite_true, ite_false] <;>
    step as ⟨p, hp⟩ <;> intro i hi <;>
    simp [bit_and, bit_or, bit_not _ _ hi, takable, hp i hi]

@[step]
theorem bank_set_line_spec (b : bank.Bank) (n : U32) (high : Bool) :
    bank.Bank.set_line b n high ⦃ r => r.enabled = b.enabled ∧ r.active = b.active ∧ r.edge = b.edge ⦄ := by
  unfold bank.Bank.set_line
  step as ⟨i, hi⟩
  have : i.val < 32 := by rw [hi]; exact Nat.mod_lt _ (by decide)
  step with one_bit as ⟨m, hm⟩
  split
  · simp only [lift, Aeneas.Std.bind_ok]
    split <;> simp
  · simp [lift]

@[step]
theorem bank_read_spec (b : bank.Bank) (f : bank.BankField) : bank.Bank.read b f ⦃ _ => True ⦄ := by
  unfold bank.Bank.read
  cases f <;> simp only [spec_ok] <;> step

@[step]
theorem bank_write_spec (b : bank.Bank) (f : bank.BankField) (v : U32) :
    bank.Bank.write b f v ⦃ _ => True ⦄ := by
  unfold bank.Bank.write
  cases f <;> simp [lift]

@[step]
theorem field_at_spec (offset : U32) : bank.field_at offset ⦃ _ => True ⦄ := by
  unfold bank.field_at
  step
  repeat' split
  all_goals simp

@[step]
theorem read_priority_spec (b : bank.Bank) (n : U32) (size : U8) :
    bank.Bank.read_priority b n size ⦃ _ => True ⦄ := by
  unfold bank.Bank.read_priority
  step*

@[step]
theorem write_priority_spec (b : bank.Bank) (n : U32) (size : U8) (v : U32) :
    bank.Bank.write_priority b n size v ⦃ _ => True ⦄ := by
  unfold bank.Bank.write_priority
  step*

@[step]
theorem read_config_spec (b : bank.Bank) (high : Bool) : bank.Bank.read_config b high ⦃ _ => True ⦄ := by
  have loop : ∀ half : U32, bank.Bank.read_config_loop half 0#u32 0#u32 ⦃ _ => True ⦄ := by
    intro half
    unfold bank.Bank.read_config_loop
    apply loop.spec_decr_nat (measure := fun p : U32 × U32 => 16 - p.2.val) (inv := fun p => p.2.val ≤ 16)
    · rintro ⟨out, i⟩ hi
      dsimp only at hi ⊢
      unfold bank.Bank.read_config_loop.body
      split
      · step as ⟨one, _⟩
        simp only [lift, Aeneas.Std.bind_ok]
        refine spec_bind (Pₘ := fun _ => True) ?_ (fun o _ => ?_)
        · split
          · step*
          · simp
        · step as ⟨k, hk⟩
          exact ⟨by scalar_tac, by scalar_tac⟩
      · simp
    · exact Nat.zero_le _
  unfold bank.Bank.read_config
  cases high
  · simp only [Bool.false_eq_true, ite_false, Aeneas.Std.bind_ok]; exact loop _
  · simp only [ite_true]
    step
    exact loop _

@[step]
theorem write_config_spec (b : bank.Bank) (high : Bool) (v : U32) :
    bank.Bank.write_config b high v ⦃ _ => True ⦄ := by
  have loop : bank.Bank.write_config_loop v 0#u32 0#u32 ⦃ _ => True ⦄ := by
    unfold bank.Bank.write_config_loop
    apply loop.spec_decr_nat (measure := fun p : U32 × U32 => 16 - p.2.val) (inv := fun p => p.2.val ≤ 16)
    · rintro ⟨half, i⟩ hi
      dsimp only at hi ⊢
      unfold bank.Bank.write_config_loop.body
      split
      · step as ⟨a, ha⟩
        step as ⟨b', hb'⟩
        step as ⟨one, _⟩
        simp only [lift, Aeneas.Std.bind_ok]
        refine spec_bind (Pₘ := fun _ => True) ?_ (fun o _ => ?_)
        · split
          · step*
          · simp
        · step as ⟨k, hk⟩
          exact ⟨by scalar_tac, by scalar_tac⟩
      · simp
    · exact Nat.zero_le _
  unfold bank.Bank.write_config
  refine spec_bind loop ?_
  intro half _
  step*

/-! ## The highest priority interrupt of a bank -/

/-- The candidate that bit `i` of a bank whose bit 0 is INTID `base` is. -/
def Is (b : bank.Bank) (base i : Nat) (c : bank.Candidate) : Prop :=
  c.intid.val = base + i ∧ c.priority = b.priority.val[i]! ∧ c.group1 = bit b.group i

/-- What the search knows: `out` is what it started with or one of the bits it has seen, and no
worse than either. -/
def Found (b : bank.Bank) (base : Nat) (mask : U32) (found : Option bank.Candidate) (n : Nat)
    (out : Option bank.Candidate) : Prop :=
  (∀ c, out = some c → found = some c ∨ ∃ i < 32, bit mask i = true ∧ Is b base i c) ∧
  (∀ c, found = some c → ∃ o, out = some o ∧ o.priority.val ≤ c.priority.val) ∧
  (∀ i < n, bit mask i = true → ∃ o, out = some o ∧ o.priority.val ≤ (b.priority.val[i]!).val)

@[step]
theorem best_spec (b : bank.Bank) (base mask : U32) (found : Option bank.Candidate) (hb : base.val ≤ 992) :
    bank.best b base mask found ⦃ r => Found b base.val mask found 32 r ⦄ := by
  unfold bank.best bank.best_loop
  apply loop.spec_decr_nat (measure := fun p : bank.Bank × Option bank.Candidate × U32 => 32 - p.2.2.val)
    (inv := fun p => p.1 = b ∧ p.2.2.val ≤ 32 ∧ Found b base.val mask found p.2.2.val p.2.1)
  · rintro ⟨b1, out, i⟩ ⟨h1, hi, hf1, hf2, hf3⟩
    dsimp only at h1 hi hf1 hf2 hf3 ⊢
    subst b1
    unfold bank.best_loop.body
    split
    · have hi32 : i.val < 32 := by scalar_tac
      step with one_bit as ⟨m, hm⟩
      simp only [lift, Aeneas.Std.bind_ok, test_bit mask m i.val hm hi32]
      -- A step over a bit that changes nothing keeps what is known.
      have keep : (bit mask i.val = true → ∃ o, out = some o ∧ o.priority.val ≤ (b.priority.val[i.val]!).val) →
          Found b base.val mask found (i.val + 1) out := by
        intro h
        refine ⟨hf1, hf2, fun j hj hm' => ?_⟩
        by_cases hji : j = i.val
        · subst hji; exact h hm'
        · exact hf3 j (by omega) hm'
      cases hbit : bit mask i.val
      · simp only [Bool.false_eq_true, ite_false, Aeneas.Std.bind_ok]
        step as ⟨k, hk⟩
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        rw [hk]; exact keep (by simp [hbit])
      · simp only [ite_true]
        have hlen : b.priority.val.length = 32 := by simp
        step as ⟨p, hp⟩
        have hp' : p = b.priority.val[i.val]! := by
          rw [hp]; simp [hlen, hi32]
        -- Taking bit `i`, when it is better than what there was.
        have take : ∀ c, Is b base.val i.val c → (∀ o, out = some o → c.priority.val ≤ o.priority.val) →
            Found b base.val mask found (i.val + 1) (some c) := by
          intro c hc hbetter
          refine ⟨?_, ?_, ?_⟩
          · intro c' h'
            cases h'
            exact Or.inr ⟨i.val, hi32, hbit, hc⟩
          · intro c' h'
            obtain ⟨o, ho, hle⟩ := hf2 c' h'
            exact ⟨c, rfl, Nat.le_trans (hbetter o ho) hle⟩
          · intro j hj hm'
            refine ⟨c, rfl, ?_⟩
            by_cases hji : j = i.val
            · subst hji; rw [hc.2.1]
            · obtain ⟨o, ho, hle⟩ := hf3 j (by omega) hm'
              exact Nat.le_trans (hbetter o ho) hle
        cases hout : out with
        | none =>
          simp only [Aeneas.Std.bind_ok, ite_true]
          step as ⟨x, hx⟩
          try simp only [Aeneas.Std.bind_ok]
          step as ⟨k, hk⟩
          refine ⟨by scalar_tac, ?_, by scalar_tac⟩
          rw [hk]
          exact take _ ⟨hx, hp', test_bit b.group m i.val hm hi32⟩ (by simp [hout])
        | some c =>
          simp only [Aeneas.Std.bind_ok]
          by_cases hlt : p < c.priority
          · simp only [hlt, decide_true, ite_true]
            step as ⟨x, hx⟩
            try simp only [Aeneas.Std.bind_ok]
            step as ⟨k, hk⟩
            refine ⟨by scalar_tac, ?_, by scalar_tac⟩
            rw [hk]
            refine take _ ⟨hx, hp', test_bit b.group m i.val hm hi32⟩ ?_
            intro o ho
            rw [hout] at ho; cases ho
            exact Nat.le_of_lt (by scalar_tac)
          · simp only [hlt, decide_false, Bool.false_eq_true, ite_false, Aeneas.Std.bind_ok]
            step as ⟨k, hk⟩
            refine ⟨by scalar_tac, ?_, by scalar_tac⟩
            rw [← hout, hk]
            exact keep (fun _ => ⟨c, hout, by rw [← hp']; scalar_tac⟩)
    · have : i.val = 32 := by scalar_tac
      simp only [spec_ok]
      rw [this] at hf3
      exact ⟨hf1, hf2, hf3⟩
  · exact ⟨rfl, by simp, fun c h => Or.inl h, fun c h => ⟨c, h, Nat.le_refl _⟩, fun i hi => by simp at hi⟩

/-! ## The distributor -/

/-- The route that names the vCPU with this affinity. -/
def routeOf (affinity : U32) : Nat := (affinity.val / 2 ^ 24) * 2 ^ 32 + affinity.val % 2 ^ 24

/-- SPI `32 + n` goes to this vCPU: its route names it, or says any. -/
def routedTo (d : distributor.Distributor) (affinity : U32) (n : Nat) : Prop :=
  (d.route.val[n]!).bv.getLsbD 31 = true ∨ ∃ own : U64, distributor.route_of affinity = ok own ∧ d.route.val[n]! = own

@[step]
theorem route_of_spec (affinity : U32) : distributor.route_of affinity ⦃ _ => True ⦄ := by
  unfold distributor.route_of
  step*

theorem route_any : distributor.ROUTE_ANY ⦃ m => m.bv = BitVec.twoPow 64 31 ⦄ := by
  unfold distributor.ROUTE_ANY
  step as ⟨m, hm, hb⟩
  apply BitVec.eq_of_toNat_eq
  simp [hm, BitVec.toNat_twoPow, U64.size_eq]

theorem any_bit (r m : U64) (h : m.bv = BitVec.twoPow 64 31) : ((r &&& m) != 0#u64) = r.bv.getLsbD 31 := by
  have hz : ((r &&& m) = 0#u64) ↔ r.bv &&& m.bv = 0#64 := by
    constructor
    · intro hc; have := congrArg UScalar.bv hc; simpa using this
    · intro h0; apply UScalar.eq_of_val_eq; simp only [UScalar.val, UScalar.bv_and, h0]; rfl
  rw [h, BitVec.and_twoPow] at hz
  cases hg : r.bv.getLsbD 31
  · rw [hg] at hz
    simp only [Bool.false_eq_true, ite_false] at hz
    have := hz.mpr trivial
    simp [this]
  · rw [hg] at hz
    simp only [ite_true] at hz
    have h2 : BitVec.twoPow 64 31 ≠ 0#64 := by decide
    have : ¬ (r &&& m) = 0#u64 := fun hc => h2 (hz.mp hc)
    simp [this]

@[step]
theorem routed_spec (d : distributor.Distributor) (w affinity : U32) :
    distributor.Distributor.routed d w affinity ⦃ r => ∀ i < 32, bit r i = true ↔
      w.val < 8 ∧ routedTo d affinity (32 * w.val + i) ⦄ := by
  unfold distributor.Distributor.routed
  split
  · rename_i hw
    have : ¬ w.val < 8 := by scalar_tac
    simp [this]
  rename_i hw
  have hw : w.val < 8 := by scalar_tac
  obtain ⟨own, hown, -⟩ := ok_of_spec (route_of_spec affinity)
  rw [hown, Aeneas.Std.bind_ok]
  -- After `n` inputs.
  let Inv (n : Nat) (out : U32) : Prop :=
    ∀ j < 32, bit out j = true ↔ (j < n ∧ routedTo d affinity (32 * w.val + j))
  unfold distributor.Distributor.routed_loop
  apply loop.spec_decr_nat (measure := fun p : U32 × U32 => 32 - p.2.val)
    (inv := fun p => p.2.val ≤ 32 ∧ Inv p.2.val p.1)
  · rintro ⟨out, i⟩ ⟨hi, hz⟩
    dsimp only at hi hz ⊢
    unfold distributor.Distributor.routed_loop.body
    split
    · have hi32 : i.val < 32 := by scalar_tac
      step as ⟨a, ha⟩
      step as ⟨n, hn⟩
      simp only [lift, Aeneas.Std.bind_ok]
      have hnv : (UScalar.cast .Usize n).val = 32 * w.val + i.val := by
        rw [usize_val]; scalar_tac
      have hlen : d.route.val.length = 256 := by simp
      step as ⟨r, hr⟩
      have hr' : r = d.route.val[32 * w.val + i.val]! := by
        rw [← hnv, getElem!_pos d.route.val (UScalar.cast .Usize n).val (by omega)]; exact hr
      obtain ⟨m, hm, hmv⟩ := ok_of_spec route_any
      rw [hm, Aeneas.Std.bind_ok]
      simp only [any_bit r m hmv]
      have here : routedTo d affinity (32 * w.val + i.val) ↔ r.bv.getLsbD 31 = true ∨ r = own := by
        unfold routedTo
        rw [← hr', hown]
        constructor
        · rintro (h | ⟨o, ho, h⟩)
          · exact Or.inl h
          · have : own = o := by simpa using ho
            exact Or.inr (this ▸ h)
        · rintro (h | h)
          · exact Or.inl h
          · exact Or.inr ⟨own, rfl, h⟩
      have set : routedTo d affinity (32 * w.val + i.val) →
          (do
            let s ← (1#u32 <<< i : Result U32)
            ok (out ||| s)) ⦃ o => Inv (i.val + 1) o ⦄ := by
        intro yes
        step with one_bit as ⟨s, hs⟩
        intro j hj
        rw [bit_or, hs j hj, Bool.or_eq_true, hz j hj, decide_eq_true_eq]
        constructor
        · rintro (⟨h1, h2⟩ | h)
          · exact ⟨by omega, h2⟩
          · exact ⟨by omega, h ▸ yes⟩
        · rintro ⟨h1, h2⟩
          by_cases hji : j = i.val
          · exact Or.inr hji
          · exact Or.inl ⟨by omega, h2⟩
      have skip : ¬ routedTo d affinity (32 * w.val + i.val) → Inv (i.val + 1) out := by
        intro no j hj
        rw [hz j hj]
        constructor
        · rintro ⟨h1, h2⟩; exact ⟨by omega, h2⟩
        · rintro ⟨h1, h2⟩
          refine ⟨?_, h2⟩
          by_cases hji : j = i.val
          · exact absurd (hji ▸ h2) no
          · omega
      have next : ∀ o : U32, Inv (i.val + 1) o →
          (do
            let i2 ← i + 1#u32
            ok (ControlFlow.cont (o, i2) : ControlFlow (U32 × U32) U32)) ⦃ x =>
              match x with
              | .done r => ∀ j < 32, bit r j = true ↔ w.val < 8 ∧ routedTo d affinity (32 * w.val + j)
              | .cont p => p.2.val ≤ 32 ∧ Inv p.2.val p.1 ∧ 32 - p.2.val < 32 - i.val ⦄ := by
        intro o ho
        step as ⟨k, hk⟩
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        show Inv k.val o
        rw [hk]; exact ho
      cases hany : r.bv.getLsbD 31
      · simp only [Bool.false_eq_true, ite_false]
        split
        · rename_i heq
          refine spec_bind (set (here.mpr (Or.inr heq))) ?_
          intro o ho; exact spec_mono (next o ho) (fun x h => by cases x <;> exact h)
        · rename_i hne
          try simp only [Aeneas.Std.bind_ok]
          refine spec_mono (next out (skip fun h => ?_)) (fun x h => by cases x <;> exact h)
          rcases here.mp h with h | h
          · rw [hany] at h; cases h
          · exact hne h
      · simp only [ite_true]
        refine spec_bind (set (here.mpr (Or.inl hany))) ?_
        intro o ho; exact spec_mono (next o ho) (fun x h => by cases x <;> exact h)
    · have : i.val = 32 := by scalar_tac
      simp only [spec_ok]
      intro j hj
      rw [hz j hj]
      simp [this, hj, hw]
  · exact ⟨by simp, fun j _ => by simp⟩

/-! ## What a vCPU is offered -/

/-- `c` is an interrupt this vCPU could take from the distributor and redistributor: an SGI or PPI of
its own, or an SPI routed to it; pending, enabled, not active, in a group enabled in both places. -/
def Offered (a : cpuif.Cpu) (d : distributor.Distributor) (g0 g1 : Bool) (c : bank.Candidate) : Prop :=
  (∃ i < 32, takable a.«private» g0 g1 i = true ∧ Is a.«private» 0 i c) ∨
  (∃ w < 8, ∃ i < 32, takable (d.spis.val[w]!) g0 g1 i = true ∧ routedTo d a.affinity (32 * w + i) ∧
    Is (d.spis.val[w]!) (32 + 32 * w) i c)

/-- Whether group `g` is enabled: in the CPU interface and in `GICD_CTLR`. -/
def groupOn (igrpen : Bool) (ctlr : U32) (g : Nat) : Bool := igrpen && bit ctlr g

theorem ctlr_group0 : distributor.CTLR_GROUP0 ⦃ m => ∀ i < 32, bit m i = decide (i = 0) ⦄ := by
  unfold distributor.CTLR_GROUP0
  step as ⟨m, hm, hb⟩
  rename_i i hi
  rw [bit_testBit, hm]
  rw [show 1 <<< 0 % U32.size = 2 ^ 0 by simp [U32.size_eq], Nat.testBit_two_pow]
  simp [eq_comm]

theorem ctlr_group1 : distributor.CTLR_GROUP1 ⦃ m => ∀ i < 32, bit m i = decide (i = 1) ⦄ := by
  unfold distributor.CTLR_GROUP1
  step as ⟨m, hm, hb⟩
  rename_i i hi
  rw [bit_testBit, hm]
  rw [show 1 <<< 1 % U32.size = 2 ^ 1 by simp [U32.size_eq], Nat.testBit_two_pow]
  simp [eq_comm]

/-- What `highest_pending` returns: nothing while asleep, else one of those offered with no other of a
higher priority (a lower number), and something whenever anything is offered. -/
def HighestPending (a : cpuif.Cpu) (d : distributor.Distributor) (r : Option bank.Candidate) : Prop :=
  let g0 := groupOn a.igrpen0 d.ctlr 0
  let g1 := groupOn a.igrpen1 d.ctlr 1
  if a.asleep then r = none
  else (∀ c, r = some c → Offered a d g0 g1 c) ∧
    (∀ c, Offered a d g0 g1 c → ∃ o, r = some o ∧ o.priority.val ≤ c.priority.val)

@[step]
theorem highest_pending_spec (a : cpuif.Cpu) (d : distributor.Distributor) :
    cpuif.Cpu.highest_pending a d ⦃ r => HighestPending a d r ⦄ := by
  unfold cpuif.Cpu.highest_pending HighestPending
  cases hs : a.asleep
  swap
  · simp
  simp only [Bool.false_eq_true, ite_false]
  obtain ⟨m0, hm0, hb0⟩ := ok_of_spec ctlr_group0
  obtain ⟨m1, hm1, hb1⟩ := ok_of_spec ctlr_group1
  have rest : ∀ g0 g1 : Bool, (do
      let i ← bank.Bank.candidates a.«private» g0 g1
      let found ← bank.best a.«private» 0#u32 i none
      cpuif.Cpu.highest_pending_loop a.affinity d g0 g1 found 0#u32)
      ⦃ r => (∀ c, r = some c → Offered a d g0 g1 c) ∧
        (∀ c, Offered a d g0 g1 c → ∃ o, r = some o ∧ o.priority.val ≤ c.priority.val) ⦄ := by
    intro g0 g1
    step as ⟨mask, hmask⟩
    step with best_spec as ⟨found, hfound⟩
    obtain ⟨hf1, hf2, hf3⟩ := hfound
    -- After `n` banks of SPIs: what is found is offered, and no worse than any offered so far.
    let Inv (n : Nat) (out : Option bank.Candidate) : Prop :=
      (∀ c, out = some c → Offered a d g0 g1 c) ∧
      (∀ i < 32, takable a.«private» g0 g1 i = true →
        ∃ o, out = some o ∧ o.priority.val ≤ (a.«private».priority.val[i]!).val) ∧
      (∀ w < n, ∀ i < 32, takable (d.spis.val[w]!) g0 g1 i = true → routedTo d a.affinity (32 * w + i) →
        ∃ o, out = some o ∧ o.priority.val ≤ ((d.spis.val[w]!).priority.val[i]!).val)
    have start : Inv 0 found := by
      refine ⟨fun c hc => ?_, fun i hi ht => hf3 i hi (by rw [hmask i hi]; exact ht), fun w hw => by omega⟩
      rcases hf1 c hc with h | ⟨i, hi, hm, his⟩
      · cases h
      · exact Or.inl ⟨i, hi, by rw [← hmask i hi]; exact hm, by simpa using his⟩
    unfold cpuif.Cpu.highest_pending_loop
    apply loop.spec_decr_nat (measure := fun p : Option bank.Candidate × U32 => 8 - p.2.val)
      (inv := fun p => p.2.val ≤ 8 ∧ Inv p.2.val p.1)
    · rintro ⟨out, w⟩ ⟨hw, ho, hp, hq⟩
      dsimp only at hw ho hp hq ⊢
      unfold cpuif.Cpu.highest_pending_loop.body
      split
      · have hw8 : w.val < 8 := by scalar_tac
        simp only [lift, Aeneas.Std.bind_ok]
        have hlen : d.spis.val.length = 8 := by simp
        have hcv : (UScalar.cast .Usize w).val = w.val := by rw [usize_val]
        step as ⟨b, hb⟩
        have hb' : b = d.spis.val[w.val]! := by
          rw [← hcv, getElem!_pos d.spis.val (UScalar.cast .Usize w).val (by omega)]; exact hb
        step as ⟨cm, hcm⟩
        step as ⟨rm, hrm⟩
        step as ⟨x, hx⟩
        step as ⟨y, hy⟩
        have hyv : y.val = 32 + 32 * w.val := by scalar_tac
        step with best_spec as ⟨next, hnext⟩
        obtain ⟨n1, n2, n3⟩ := hnext
        step as ⟨k, hk⟩
        refine ⟨by scalar_tac, ⟨?_, ?_, ?_⟩, by scalar_tac⟩
        · intro c hc
          rcases n1 c hc with h | ⟨i, hi, hm, his⟩
          · exact ho c h
          · rw [bit_and, Bool.and_eq_true] at hm
            rw [hcm i hi] at hm
            refine Or.inr ⟨w.val, hw8, i, hi, hb' ▸ hm.1, ((hrm i hi).mp hm.2).2, ?_⟩
            rw [← hb', ← hyv]; exact his
        · intro i hi ht
          obtain ⟨o, h, hle⟩ := hp i hi ht
          obtain ⟨o', h', hle'⟩ := n2 o h
          exact ⟨o', h', Nat.le_trans hle' hle⟩
        · intro v hv i hi ht hr
          by_cases hvw : v = w.val
          · subst hvw
            have hrb : bit rm i = true := (hrm i hi).mpr ⟨hw8, hr⟩
            rw [← hb'] at ht ⊢
            exact n3 i hi (by rw [bit_and, hcm i hi, ht, hrb]; rfl)
          · obtain ⟨o, h, hle⟩ := hq v (by scalar_tac) i hi ht hr
            obtain ⟨o', h', hle'⟩ := n2 o h
            exact ⟨o', h', Nat.le_trans hle' hle⟩
      · have : w.val = 8 := by scalar_tac
        simp only [spec_ok]
        refine ⟨ho, fun c hc => ?_⟩
        rcases hc with ⟨i, hi, ht, his⟩ | ⟨v, hv, i, hi, ht, hr, his⟩
        · obtain ⟨o, h, hle⟩ := hp i hi ht
          exact ⟨o, h, by rw [his.2.1]; exact hle⟩
        · obtain ⟨o, h, hle⟩ := hq v (by omega) i hi ht hr
          exact ⟨o, h, by rw [his.2.1]; exact hle⟩
    · exact ⟨by simp, start⟩
  have t0 := test_bit d.ctlr m0 0 hb0 (by decide)
  have t1 := test_bit d.ctlr m1 1 hb1 (by decide)
  have := rest (groupOn a.igrpen0 d.ctlr 0) (groupOn a.igrpen1 d.ctlr 1)
  unfold groupOn at this ⊢
  cases h0 : a.igrpen0 <;> cases h1 : a.igrpen1 <;>
    simpa [h0, h1, hm0, hm1, lift, t0, t1] using this


/-! ## Priorities, acknowledge and end of interrupt -/

/-- `n` is the number of `word`'s lowest set bit, or 32 when it has none. -/
def Lowest (word : U32) (n : Nat) : Prop :=
  n ≤ 32 ∧ (∀ i < n, bit word i = false) ∧ (n < 32 → bit word n = true)

theorem Lowest.unique {w : U32} {m n : Nat} (hm : Lowest w m) (hn : Lowest w n) : m = n := by
  rcases Nat.lt_trichotomy m n with h | h | h
  · have := hm.2.2 (Nat.lt_of_lt_of_le h hn.1)
    rw [hn.2.1 m h] at this; cases this
  · exact h
  · have := hn.2.2 (Nat.lt_of_lt_of_le h hm.1)
    rw [hm.2.1 n h] at this; cases this

@[step]
theorem lowest_bit_spec (word : U32) : cpuif.lowest_bit word ⦃ n => Lowest word n.val ⦄ := by
  unfold cpuif.lowest_bit cpuif.lowest_bit_loop
  apply loop.spec_decr_nat (measure := fun i : U32 => 32 - i.val)
    (inv := fun i => i.val ≤ 32 ∧ ∀ j < i.val, bit word j = false)
  · rintro i ⟨hi, hz⟩
    unfold cpuif.lowest_bit_loop.body
    split
    · have hi32 : i.val < 32 := by scalar_tac
      step with one_bit as ⟨m, hm⟩
      simp only [lift, Aeneas.Std.bind_ok, test_bit word m i.val hm hi32]
      cases hbit : bit word i.val
      · simp only [Bool.false_eq_true, ite_false]
        step as ⟨k, hk⟩
        refine ⟨by scalar_tac, fun j hj => ?_, by scalar_tac⟩
        by_cases hji : j = i.val
        · rw [hji]; exact hbit
        · exact hz j (by omega)
      · simp only [ite_true, spec_ok]
        exact ⟨by omega, hz, fun _ => hbit⟩
    · have : i.val = 32 := by scalar_tac
      simp only [spec_ok]
      exact ⟨by simp, by rw [this] at hz; simpa using hz, by simp⟩
  · exact ⟨by simp, fun j hj => by simp at hj⟩

/-- The running priority: 8 times the lowest active priority's number, 255 when none is active. -/
@[step]
theorem running_priority_spec (a : cpuif.Cpu) :
    cpuif.Cpu.running_priority a ⦃ r => ∃ n, Lowest (a.ap0r ||| a.ap1r) n ∧
      r.val = if n < 32 then 8 * n else 255 ⦄ := by
  unfold cpuif.Cpu.running_priority
  simp only [lift, Aeneas.Std.bind_ok]
  step as ⟨n, hn⟩
  split
  · have : ¬ n.val < 32 := by scalar_tac
    simp only [spec_ok]
    exact ⟨n.val, hn, by simp [this]⟩
  · have h : n.val < 32 := by scalar_tac
    have hc : (UScalar.cast .U8 n).val = n.val := by simp [UScalar.cast_val_eq]; scalar_tac
    step as ⟨r, hr⟩
    exact ⟨n.val, hn, by simp [h]; omega⟩

theorem priority_mask : bank.PRIORITY_MASK = 248#u8 := by unfold bank.PRIORITY_MASK; rfl

theorem masked_multiple (x : U8) : (x &&& 248#u8).val % 8 = 0 := by
  have : ∀ y : BitVec 8, (y &&& 248#8).toNat % 8 = 0 := by decide
  exact this x.bv

@[step]
theorem above_point_spec (point : U8) : cpuif.above_point point ⦃ _ => True ⦄ := by
  unfold cpuif.above_point
  step*

/-- A group priority is a multiple of 8, one of the 32 levels. -/
@[step]
theorem group_priority_spec (a : cpuif.Cpu) (priority : U8) (group1 : Bool) :
    cpuif.Cpu.group_priority a priority group1 ⦃ r => r.val % 8 = 0 ∧ r.val ≤ 248 ⦄ := by
  unfold cpuif.Cpu.group_priority
  have last : ∀ mask : U8, (do
      let i ← lift (priority &&& mask)
      ok (i &&& bank.PRIORITY_MASK)) ⦃ r => r.val % 8 = 0 ∧ r.val ≤ 248 ⦄ := by
    intro mask
    simp only [lift, Aeneas.Std.bind_ok, spec_ok, priority_mask]
    refine ⟨masked_multiple _, ?_⟩
    have : ∀ y : BitVec 8, (y &&& 248#8).toNat ≤ 248 := by decide
    exact this (priority &&& mask).bv
  refine spec_bind (Pₘ := fun _ => True) ?_ (fun mask _ => last mask)
  split
  · split
    · step*
    · exact above_point_spec _
  · step*

/-- `admits` is exactly: under the priority mask, and its group priority under the running one. -/
@[step]
theorem admits_spec (a : cpuif.Cpu) (c : bank.Candidate) :
    cpuif.Cpu.admits a c ⦃ r => r = true ↔ c.priority.val < a.pmr.val ∧
      ∃ g running, cpuif.Cpu.group_priority a c.priority c.group1 = ok g ∧
        cpuif.Cpu.running_priority a = ok running ∧ g.val < running.val ⦄ := by
  unfold cpuif.Cpu.admits
  obtain ⟨g, hg, -⟩ := ok_of_spec (group_priority_spec a c.priority c.group1)
  obtain ⟨p, hp, -⟩ := ok_of_spec (running_priority_spec a)
  split
  · rename_i h
    rw [hg, Aeneas.Std.bind_ok, hp, Aeneas.Std.bind_ok]
    simp only [spec_ok, hg, hp, decide_eq_true_eq]
    constructor
    · intro hlt
      exact ⟨by scalar_tac, g, p, rfl, rfl, by scalar_tac⟩
    · rintro ⟨-, g', p', h1, h2, h3⟩
      have e1 : g = g' := by simpa using h1
      have e2 : p = p' := by simpa using h2
      subst e1 e2; scalar_tac
  · rename_i h
    simp only [spec_ok, Bool.false_eq_true, false_iff, not_and]
    intro h'; exact absurd (show c.priority < a.pmr by scalar_tac) h

/-- What `signal` returns: a highest pending interrupt, under the priority mask and with a group
priority under the running priority. -/
@[step]
theorem signal_spec (a : cpuif.Cpu) (d : distributor.Distributor) :
    cpuif.Cpu.signal a d ⦃ r => ∀ c, r = some c →
      HighestPending a d (some c) ∧ cpuif.Cpu.admits a c = ok true ⦄ := by
  unfold cpuif.Cpu.signal
  step as ⟨o, ho⟩
  cases o with
  | none => simp
  | some c =>
    obtain ⟨b, hb, -⟩ := ok_of_spec (admits_spec a c)
    try dsimp only
    rw [hb, Aeneas.Std.bind_ok]
    cases b
    · simp
    · simp only [ite_true, spec_ok]
      intro c' h
      cases h
      exact ⟨ho, hb⟩

/-- An offered interrupt is one of the 288, and is not active. -/
theorem HighestPending.offered {a d c} (h : HighestPending a d (some c)) :
    a.asleep = false ∧ Offered a d (groupOn a.igrpen0 d.ctlr 0) (groupOn a.igrpen1 d.ctlr 1) c ∧
      c.intid.val < 288 := by
  unfold HighestPending at h
  dsimp only at h
  cases hs : a.asleep
  · simp only [hs, Bool.false_eq_true, ite_false] at h
    have ho := h.1 c rfl
    refine ⟨rfl, ho, ?_⟩
    rcases ho with ⟨i, hi, -, his⟩ | ⟨w, hw, i, hi, -, -, his⟩
    · rw [his.1]; omega
    · rw [his.1]; omega
  · simp [hs] at h

/-- Whether INTID `n` is active. -/
def isActive (a : cpuif.Cpu) (d : distributor.Distributor) (n : Nat) : Bool :=
  if n < 32 then bit a.«private».active n else bit (d.spis.val[(n - 32) / 32]!).active (n % 32)

@[simp] theorem spi_count : SPI_COUNT = 256#u32 := by unfold SPI_COUNT; rfl
theorem intid_limit : INTID_LIMIT = ok 288#u32 := by
  unfold INTID_LIMIT; rw [spi_count]; rfl
@[simp] theorem spurious_eq : SPURIOUS = 1023#u32 := by unfold SPURIOUS; rfl

theorem get_set_bank (s : Array bank.Bank 8#usize) (w : Usize) (b : bank.Bank) (hw : w.val < 8) :
    (s.set w b).val[w.val]! = b := by
  have hl : s.val.length = 8 := by simp
  rw [Array.set_val_eq]
  simp [hl, hw]

/-- `activate` never panics, and makes an SPI active. -/
@[step]
theorem activate_spec (d : distributor.Distributor) (intid : U32) :
    distributor.Distributor.activate d intid ⦃ r => r.ctlr = d.ctlr ∧ r.route = d.route ∧
      (32 ≤ intid.val → intid.val < 288 →
        bit (r.spis.val[(intid.val - 32) / 32]!).active (intid.val % 32) = true) ⦄ := by
  unfold distributor.Distributor.activate
  split
  swap
  · rename_i h
    simp only [spec_ok, true_and]
    intro h'; exact absurd (show intid >= 32#u32 by scalar_tac) h
  rename_i h
  rw [intid_limit, Aeneas.Std.bind_ok]
  split
  swap
  · rename_i h'
    simp only [spec_ok, true_and]
    intro _ h''; exact absurd (show intid < 288#u32 by scalar_tac) h'
  rename_i h'
  have h32 : 32 ≤ intid.val := by scalar_tac
  have h288 : intid.val < 288 := by scalar_tac
  step as ⟨x, hx⟩
  step as ⟨y, hy⟩
  simp only [lift, Aeneas.Std.bind_ok]
  have hwv : (UScalar.cast .Usize y).val = (intid.val - 32) / 32 := by
    rw [usize_val]; scalar_tac
  have hlen : d.spis.val.length = 8 := by simp
  step as ⟨b, hb⟩
  step as ⟨m, hm⟩
  have : m.val < 32 := by rw [hm]; exact Nat.mod_lt _ (by decide)
  step with one_bit as ⟨one, hone⟩
  try simp only [lift, Aeneas.Std.bind_ok]
  step as ⟨u, hu⟩
  intro _ _
  rw [hu, ← hwv, get_set_bank _ _ _ (by omega)]
  simp only [bit_or, hone m.val this, ← hm]
  simp

/-- `deactivate` never panics, and ends an SPI's active state. -/
@[step]
theorem dist_deactivate_spec (d : distributor.Distributor) (intid : U32) :
    distributor.Distributor.deactivate d intid ⦃ r => r.ctlr = d.ctlr ∧ r.route = d.route ∧
      (32 ≤ intid.val → intid.val < 288 →
        bit (r.spis.val[(intid.val - 32) / 32]!).active (intid.val % 32) = false) ⦄ := by
  unfold distributor.Distributor.deactivate
  split
  swap
  · rename_i h
    simp only [spec_ok, true_and]
    intro h'; exact absurd (show intid >= 32#u32 by scalar_tac) h
  rename_i h
  rw [intid_limit, Aeneas.Std.bind_ok]
  split
  swap
  · rename_i h'
    simp only [spec_ok, true_and]
    intro _ h''; exact absurd (show intid < 288#u32 by scalar_tac) h'
  rename_i h'
  have h32 : 32 ≤ intid.val := by scalar_tac
  have h288 : intid.val < 288 := by scalar_tac
  step as ⟨x, hx⟩
  step as ⟨y, hy⟩
  simp only [lift, Aeneas.Std.bind_ok]
  have hwv : (UScalar.cast .Usize y).val = (intid.val - 32) / 32 := by
    rw [usize_val]; scalar_tac
  have hlen : d.spis.val.length = 8 := by simp
  step as ⟨b, hb⟩
  step as ⟨m, hm⟩
  have : m.val < 32 := by rw [hm]; exact Nat.mod_lt _ (by decide)
  step with one_bit as ⟨one, hone⟩
  try simp only [lift, Aeneas.Std.bind_ok]
  step as ⟨u, hu⟩
  intro _ _
  rw [hu, ← hwv, get_set_bank _ _ _ (by omega)]
  rw [← hm, bit_and, bit_not _ _ this, hone _ this]
  simp

/-- `acknowledge` never panics. Either there is nothing of that group to signal, it reads 1023 and
nothing changes; or it takes the signaled interrupt, which becomes active, and the running priority
becomes its group priority, recorded in this group's active priorities alone. -/
@[step]
theorem acknowledge_spec (a : cpuif.Cpu) (d : distributor.Distributor) (group1 : Bool) :
    cpuif.Cpu.acknowledge a d group1 ⦃ id a' d' =>
      (id = 1023#u32 ∧ a' = a ∧ d' = d) ∨
      ∃ c g bit_, cpuif.Cpu.signal a d = ok (some c) ∧ c.group1 = group1 ∧ id = c.intid ∧ id.val < 288 ∧
        cpuif.Cpu.group_priority a c.priority group1 = ok g ∧ isActive a' d' id.val = true ∧
        (∀ i < 32, bit bit_ i = decide (i = g.val / 8)) ∧ Lowest (a'.ap0r ||| a'.ap1r) (g.val / 8) ∧
        bit (a.ap0r ||| a.ap1r) (g.val / 8) = false ∧
        a'.ap0r = (if group1 then a.ap0r else a.ap0r ||| bit_) ∧
        a'.ap1r = (if group1 then a.ap1r ||| bit_ else a.ap1r) ∧
        a'.eoimode = a.eoimode ⦄ := by
  unfold cpuif.Cpu.acknowledge
  obtain ⟨o, ho, hsig⟩ := ok_of_spec (signal_spec a d)
  rw [ho, Aeneas.Std.bind_ok]
  cases o with
  | none => simp
  | some c =>
    obtain ⟨hhp, hadm⟩ := hsig c rfl
    have h288 := hhp.offered.2.2
    try dsimp only
    split
    · simp
    rename_i hne
    have hg : c.group1 = group1 := by simpa using hne
    obtain ⟨g, hgp, hg8, hg248⟩ := ok_of_spec (group_priority_spec a c.priority group1)
    -- What `admits` said of the running priority.
    have hrun : ∃ n, Lowest (a.ap0r ||| a.ap1r) n ∧ g.val / 8 < n := by
      obtain ⟨b, hb, hiff⟩ := ok_of_spec (admits_spec a c)
      rw [hadm] at hb
      have : true = b := by simpa using hb
      subst this
      obtain ⟨-, g', p, h1, h2, h3⟩ := hiff.mp rfl
      rw [hg, hgp] at h1
      have e1 : g = g' := by simpa using h1
      subst e1
      obtain ⟨p', hp', n, hn, hv⟩ := ok_of_spec (running_priority_spec a)
      rw [h2] at hp'
      have e2 : p = p' := by simpa using hp'
      subst e2
      refine ⟨n, hn, ?_⟩
      have := hn.1
      split at hv <;> omega
    obtain ⟨n, hn, hlt⟩ := hrun
    have hk : g.val / 8 < 32 := by omega
    rw [hgp, Aeneas.Std.bind_ok]
    step as ⟨k, hkv⟩
    have hkv' : k.val = g.val / 8 := by simp [hkv]
    step with one_bit8 as ⟨m, hm⟩
    rw [hkv'] at hm
    have low : ∀ x : U32, (∀ i < 32, bit x i = (bit (a.ap0r ||| a.ap1r) i || bit m i)) →
        Lowest x (g.val / 8) := by
      intro x hx
      refine ⟨by omega, fun i hi => ?_, fun _ => ?_⟩
      · rw [hx i (by omega), hn.2.1 i (by omega), hm i (by omega)]
        simp; omega
      · rw [hx _ hk, hm _ hk]; simp
    have old : bit (a.ap0r ||| a.ap1r) (g.val / 8) = false := hn.2.1 _ hlt
    have pair : (if group1 = true then do
          let i3 ← lift (a.ap1r ||| m)
          ok (a.ap0r, i3)
        else do
          let i3 ← lift (a.ap0r ||| m)
          ok (i3, a.ap1r)) = ok ((if group1 then a.ap0r else a.ap0r ||| m), (if group1 then a.ap1r ||| m else a.ap1r)) := by
      cases group1 <;> simp [lift]
    rw [pair, Aeneas.Std.bind_ok]
    try dsimp only
    have apr : Lowest ((if group1 then a.ap0r else a.ap0r ||| m) ||| (if group1 then a.ap1r ||| m else a.ap1r))
        (g.val / 8) := by
      apply low
      intro i _
      cases group1 <;> simp only [Bool.false_eq_true, ite_true, ite_false, bit_or] <;>
        cases bit a.ap0r i <;> cases bit a.ap1r i <;> cases bit m i <;> rfl
    split
    · rename_i hsmall
      have hs : c.intid.val < 32 := by scalar_tac
      step with one_bit as ⟨own, hown⟩
      simp only [lift, Aeneas.Std.bind_ok, spec_ok]
      refine Or.inr ⟨c, g, m, rfl, hg, rfl, h288, hgp, ?_, hm, apr, old, rfl, rfl, rfl⟩
      simp [isActive, hs, bit_or, hown _ hs]
    · rename_i hbig
      have hb : 32 ≤ c.intid.val := by scalar_tac
      step as ⟨d1, _, _, hact⟩
      refine Or.inr ⟨c, g, m, rfl, hg, rfl, h288, hgp, ?_, hm, apr, old, rfl, rfl⟩
      simp only [isActive, show ¬ c.intid.val < 32 by omega, ite_false]
      exact hact hb h288

/-- `deactivate` never panics, ends that interrupt's active state and keeps the active priorities. -/
@[step]
theorem deactivate_spec (a : cpuif.Cpu) (d : distributor.Distributor) (intid : U32) :
    cpuif.Cpu.deactivate a d intid ⦃ a' d' => a'.ap0r = a.ap0r ∧ a'.ap1r = a.ap1r ∧
      (intid.val < 288 → isActive a' d' intid.val = false) ⦄ := by
  unfold cpuif.Cpu.deactivate
  split
  · rename_i h
    have hs : intid.val < 32 := by scalar_tac
    step with one_bit as ⟨own, hown⟩
    simp only [lift, Aeneas.Std.bind_ok, spec_ok]
    refine ⟨rfl, rfl, fun _ => ?_⟩
    simp [isActive, hs, bit_and, bit_not _ _ hs, hown _ hs]
  · rename_i h
    have hb : 32 ≤ intid.val := by scalar_tac
    step as ⟨d1, _, _, hde⟩
    intro h288
    simp only [isActive, show ¬ intid.val < 32 by omega, ite_false]
    exact hde hb h288

/-- An end of interrupt changes the active priorities only by clearing the lowest active bit in its
own group's, and then, with `EOImode` 0, ends the interrupt's active state. -/
def Ended_ (a : cpuif.Cpu) (d : distributor.Distributor) (intid : U32) (group1 : Bool)
    (a' : cpuif.Cpu) (d' : distributor.Distributor) : Prop :=
  (a' = a ∧ d' = d ∧ ((1020 ≤ intid.val ∧ intid.val < 1024) ∨
    ∃ n, Lowest (a.ap0r ||| a.ap1r) n ∧ (32 ≤ n ∨ bit (if group1 then a.ap1r else a.ap0r) n = false))) ∨
  (∃ n, Lowest (a.ap0r ||| a.ap1r) n ∧ n < 32 ∧ ¬ (1020 ≤ intid.val ∧ intid.val < 1024) ∧
    bit (if group1 then a.ap1r else a.ap0r) n = true ∧
    (∀ i < 32, bit a'.ap0r i = (bit a.ap0r i && (group1 || !decide (i = n)))) ∧
    (∀ i < 32, bit a'.ap1r i = (bit a.ap1r i && (!group1 || !decide (i = n)))) ∧
    (a.eoimode = true → a'.«private» = a.«private» ∧ d' = d) ∧
    (a.eoimode = false → intid.val < 288 → isActive a' d' intid.val = false))

theorem unchanged (a : cpuif.Cpu) (d : distributor.Distributor) (intid : U32) (group1 : Bool)
    (why : (1020 ≤ intid.val ∧ intid.val < 1024) ∨
      ∃ n, Lowest (a.ap0r ||| a.ap1r) n ∧ (32 ≤ n ∨ bit (if group1 then a.ap1r else a.ap0r) n = false)) :
    Ended_ a d intid group1 a d := Or.inl ⟨rfl, rfl, why⟩

/-- `end_of_interrupt` never panics. -/
@[step]
theorem end_of_interrupt_spec (a : cpuif.Cpu) (d : distributor.Distributor) (intid : U32) (group1 : Bool) :
    cpuif.Cpu.end_of_interrupt a d intid group1 ⦃ a' d' => Ended_ a d intid group1 a' d' ⦄ := by
  have rest : ¬ (1020 ≤ intid.val ∧ intid.val < 1024) → (do
      let i ← lift (a.ap0r ||| a.ap1r)
      let n ← cpuif.lowest_bit i
      if n >= 32#u32
      then ok (a, d)
      else
        let bit ← 1#u32 <<< n
        if group1
        then
          let i1 ← lift (a.ap1r &&& bit)
          if i1 = 0#u32
          then ok (a, d)
          else
            let i2 ← lift (~~~ bit)
            let i3 ← lift (a.ap1r &&& i2)
            if a.eoimode
            then ok ({ a with ap1r := i3 }, d)
            else cpuif.Cpu.deactivate { a with ap1r := i3 } d intid
        else
          let i1 ← lift (a.ap0r &&& bit)
          if i1 = 0#u32
          then ok (a, d)
          else
            let i2 ← lift (~~~ bit)
            let i3 ← lift (a.ap0r &&& i2)
            if a.eoimode
            then ok ({ a with ap0r := i3 }, d)
            else cpuif.Cpu.deactivate { a with ap0r := i3 } d intid)
      ⦃ a' d' => Ended_ a d intid group1 a' d' ⦄ := by
    intro special
    simp only [lift, Aeneas.Std.bind_ok]
    step as ⟨n, hn⟩
    split
    · rename_i h32
      simp only [spec_ok]
      exact unchanged _ _ _ _ (Or.inr ⟨n.val, hn, Or.inl (by scalar_tac)⟩)
    rename_i h32
    have hn32 : n.val < 32 := by scalar_tac
    step with one_bit as ⟨m, hm⟩
    have has : ∀ x : U32, x &&& m ≠ 0#u32 → bit x n.val = true := by
      intro x hx
      rw [← test_bit x m n.val hm hn32]
      simpa using hx
    have clear : ∀ x : U32, ∀ i < 32, bit (x &&& ~~~m) i = (bit x i && !decide (i = n.val)) := by
      intro x i hi
      rw [bit_and, bit_not _ _ hi, hm i hi]
    have no : ∀ x : U32, x &&& m = 0#u32 → bit x n.val = false := by
      intro x hx
      rw [← test_bit x m n.val hm hn32, hx]; rfl
    cases group1
    · simp only [Bool.false_eq_true, ite_false]
      split
      · rename_i hz
        simp only [spec_ok]
        exact unchanged _ _ _ _ (Or.inr ⟨n.val, hn, Or.inr (by simpa using no _ hz)⟩)
      rename_i hne
      have hb := has _ hne
      split
      · rename_i he
        simp only [spec_ok]
        refine Or.inr ⟨n.val, hn, hn32, special, hb, fun i hi => by simp [clear a.ap0r i hi],
          fun i _ => by simp, fun _ => ⟨rfl, rfl⟩, fun h => by rw [he] at h; cases h⟩
      · rename_i he
        refine spec_mono (deactivate_spec _ d intid) ?_
        rintro ⟨a', d'⟩ ⟨h0, h1, h2⟩
        exact Or.inr ⟨n.val, hn, hn32, special, hb, fun i hi => by simp [h0, clear a.ap0r i hi],
          fun i _ => by simp [h1], fun h => absurd h he, fun _ => h2⟩
    · simp only [ite_true]
      split
      · rename_i hz
        simp only [spec_ok]
        exact unchanged _ _ _ _ (Or.inr ⟨n.val, hn, Or.inr (by simpa using no _ hz)⟩)
      rename_i hne
      have hb := has _ hne
      split
      · rename_i he
        simp only [spec_ok]
        refine Or.inr ⟨n.val, hn, hn32, special, hb, fun i _ => by simp,
          fun i hi => by simp [clear a.ap1r i hi], fun _ => ⟨rfl, rfl⟩, fun h => by rw [he] at h; cases h⟩
      · rename_i he
        refine spec_mono (deactivate_spec _ d intid) ?_
        rintro ⟨a', d'⟩ ⟨h0, h1, h2⟩
        exact Or.inr ⟨n.val, hn, hn32, special, hb, fun i _ => by simp [h0],
          fun i hi => by simp [h1, clear a.ap1r i hi], fun h => absurd h he, fun _ => h2⟩
  unfold cpuif.Cpu.end_of_interrupt
  split
  · rename_i h
    split
    · rename_i h'
      simp only [spec_ok]
      exact unchanged _ _ _ _ (Or.inl (by scalar_tac))
    · rename_i h'
      exact rest (by scalar_tac)
  · rename_i h
    exact rest (by scalar_tac)

/-- No EOI is lost or doubled: the end of interrupt after an acknowledge, for the same group and
INTID, puts the active priorities back exactly as they were and, with `EOImode` 0, leaves the
interrupt no longer active. -/
theorem acknowledge_then_end (a : cpuif.Cpu) (d : distributor.Distributor) (group1 : Bool) :
    cpuif.Cpu.acknowledge a d group1 ⦃ id a' d' => id ≠ 1023#u32 →
      cpuif.Cpu.end_of_interrupt a' d' id group1 ⦃ a'' d'' =>
        a''.ap0r = a.ap0r ∧ a''.ap1r = a.ap1r ∧ (a.eoimode = false → isActive a'' d'' id.val = false) ⦄ ⦄ := by
  refine spec_mono (acknowledge_spec a d group1) ?_
  rintro ⟨id, a', d'⟩ h hne
  rcases h with ⟨h, -⟩ | ⟨c, g, m, -, -, -, h288, hgp, -, hm, hlow, hold, h0, h1, hmode⟩
  · exact absurd h hne
  have hk : g.val / 8 < 32 := by
    obtain ⟨g', hg', -, h248⟩ := ok_of_spec (group_priority_spec a c.priority group1)
    rw [hgp] at hg'
    have e : g = g' := by simpa using hg'
    subst e; omega
  have setbit : bit (if group1 then a'.ap1r else a'.ap0r) (g.val / 8) = true := by
    cases group1 <;> simp [h0, h1, bit_or, hm _ hk]
  have words : ∀ x y : U32, (∀ i < 32, bit x i = bit y i) → x = y := by
    intro x y h
    apply UScalar.eq_of_val_eq
    apply Nat.eq_of_testBit_eq
    intro i
    by_cases hi : i < 32
    · exact h i hi
    · have : ∀ z : U32, z.val.testBit i = false := fun z =>
        Nat.testBit_lt_two_pow (Nat.lt_of_lt_of_le (by scalar_tac : z.val < 2 ^ 32)
          (Nat.pow_le_pow_right (by decide) (by omega)))
      rw [this x, this y]
  refine spec_mono (end_of_interrupt_spec a' d' id group1) ?_
  rintro ⟨a'', d''⟩ he
  have special : ¬ (1020 ≤ id.val ∧ id.val < 1024) := by omega
  have off : bit a.ap0r (g.val / 8) = false ∧ bit a.ap1r (g.val / 8) = false := by
    simpa [bit_or, Bool.or_eq_false_iff] using hold
  rcases he with ⟨-, -, why⟩ | ⟨n, hn, -, -, -, e0, e1, -, hde⟩
  swap
  · have hn' := hn.unique hlow
    subst hn'
    refine ⟨words _ _ fun i hi => ?_, words _ _ fun i hi => ?_, fun h => hde (by rw [hmode]; exact h) h288⟩
    · rw [e0 i hi]
      cases group1 <;> simp [h0, bit_or, hm i hi] <;> by_cases h : i = g.val / 8 <;> simp [h, off.1]
    · rw [e1 i hi]
      cases group1 <;> simp [h1, bit_or, hm i hi] <;> by_cases h : i = g.val / 8 <;> simp [h, off.2]
  · exfalso
    rcases why with h | ⟨n, hn, h | h⟩
    · exact special h
    · have := hn.unique hlow; omega
    · rw [hn.unique hlow, setbit] at h; cases h

/-! ## The timers -/

@[simp] theorem ctl_enable : timer.CTL_ENABLE = ok 1#u32 := by unfold timer.CTL_ENABLE; rfl
@[simp] theorem ctl_imask : timer.CTL_IMASK = ok 2#u32 := by unfold timer.CTL_IMASK; rfl
@[simp] theorem ctl_istatus : timer.CTL_ISTATUS = ok 4#u32 := by unfold timer.CTL_ISTATUS; rfl

/-- `CNTx_CTL_EL0.ENABLE` and `.IMASK`. -/
def enabledT (t : timer.Timer) : Bool := bit t.ctl 0
def maskedT (t : timer.Timer) : Bool := bit t.ctl 1
/-- The interrupt line at a count: enabled, not masked, and the compare value reached. -/
def lineAt (t : timer.Timer) (count : Nat) : Bool := enabledT t && !maskedT t && decide (t.cval.val ≤ count)

theorem and_one (x : U32) : (x &&& 1#u32 ≠ 0#u32) ↔ bit x 0 = true := by
  have h := test_bit x 1#u32 0 (by
    intro i hi
    rw [bit_testBit, show (1#u32 : U32).val = 2 ^ 0 by rfl, Nat.testBit_two_pow]
    simp [eq_comm]) (by decide)
  simp [← h]

theorem and_two (x : U32) : (x &&& 2#u32 = 0#u32) ↔ bit x 1 = false := by
  have h := test_bit x 2#u32 1 (by
    intro i hi
    rw [bit_testBit, show (2#u32 : U32).val = 2 ^ 1 by rfl, Nat.testBit_two_pow]
    simp [eq_comm]) (by decide)
  rw [← h]; simp

@[step]
theorem status_spec (t : timer.Timer) (count : U64) :
    timer.Timer.status t count ⦃ r => r = (enabledT t && decide (t.cval.val ≤ count.val)) ⦄ := by
  unfold timer.Timer.status enabledT
  simp only [ctl_enable, lift, Aeneas.Std.bind_ok]
  split
  · rename_i h
    have h : t.ctl &&& 1#u32 ≠ 0#u32 := by simpa using h
    rw [(and_one _).mp h]
    simp only [spec_ok, Bool.true_and]
    congr 1
  · rename_i h
    have h : bit t.ctl 0 = false := by
      cases hb : bit t.ctl 0
      · rfl
      · exact absurd ((and_one _).mpr hb) (by simpa using h)
    simp [h]

/-- The line is up exactly when the timer is enabled, unmasked and due. -/
@[step]
theorem line_spec (t : timer.Timer) (count : U64) :
    timer.Timer.line t count ⦃ r => r = lineAt t count.val ⦄ := by
  unfold timer.Timer.line lineAt
  step as ⟨b, hb⟩
  cases b
  · simp only [Bool.false_eq_true, ite_false, spec_ok]
    cases h1 : enabledT t <;> cases h2 : maskedT t <;> simp_all
  · simp only [ite_true, ctl_imask, lift, Aeneas.Std.bind_ok, spec_ok]
    have he : enabledT t = true ∧ t.cval.val ≤ count.val := by
      simpa using hb.symm
    unfold maskedT
    cases hm : bit t.ctl 1
    · simp [(and_two _).mpr hm, he]
    · have : ¬ t.ctl &&& 2#u32 = 0#u32 := fun h => by rw [(and_two _).mp h] at hm; cases hm
      simp [this]

/-- `ticks_until_line` gives exactly when the line rises: down now, up after that many counts and at
none before. -/
@[step]
theorem ticks_until_line_spec (t : timer.Timer) (count : U64) :
    timer.Timer.ticks_until_line t count ⦃ r => ∀ n, r = some n →
      count.val + n.val = t.cval.val ∧ lineAt t (count.val + n.val) = true ∧
      ∀ k < n.val, lineAt t (count.val + k) = false ⦄ := by
  unfold timer.Timer.ticks_until_line
  simp only [ctl_enable, ctl_imask, lift, Aeneas.Std.bind_ok]
  split
  swap
  · simp
  rename_i h
  have hctl : bit t.ctl 0 = true ∧ bit t.ctl 1 = false := by
    have h0 := congrArg (fun x : U32 => bit x 0) h
    have h1 := congrArg (fun x : U32 => bit x 1) h
    have m0 : bit (1#u32 ||| 2#u32) 0 = true := by decide
    have m1 : bit (1#u32 ||| 2#u32) 1 = true := by decide
    have o0 : bit 1#u32 0 = true := by decide
    have o1 : bit 1#u32 1 = false := by decide
    simp only [bit_and, m0, m1, o0, o1, Bool.and_true] at h0 h1
    exact ⟨h0, h1⟩
  split
  swap
  · simp
  rename_i hlt
  have hlt : count.val < t.cval.val := by scalar_tac
  step as ⟨x, hx⟩
  intro n hn
  cases hn
  have hsum : count.val + x.val = t.cval.val := by scalar_tac
  refine ⟨hsum, by simp [lineAt, enabledT, maskedT, hctl, hsum], fun k hk => ?_⟩
  have : ¬ t.cval.val ≤ count.val + k := by omega
  simp [lineAt, this]

/-! ## No guest access panics -/

theorem spec_ite {α} {c : Prop} [Decidable c] {x y : Result α} {p : α → Prop}
    (h1 : c → spec x p) (h2 : ¬ c → spec y p) : spec (if c then x else y) p := by
  by_cases h : c
  · rw [if_pos h]; exact h1 h
  · rw [if_neg h]; exact h2 h

/-- Steps through every branch of a register access. -/
macro "accesses" : tactic =>
  `(tactic| repeat' (first
    | step
    | refine spec_ite (fun _ => ?_) (fun _ => ?_)
    | refine spec_bind (Pₘ := fun _ => True) ?_ (fun _ _ => ?_)
    | split
    | simp only [Aeneas.Std.bind_ok, lift, spec_ok]))

@[step]
theorem ctlr0_total : distributor.CTLR_GROUP0 ⦃ _ => True ⦄ := by
  unfold distributor.CTLR_GROUP0
  step*

@[step]
theorem ctlr1_total : distributor.CTLR_GROUP1 ⦃ _ => True ⦄ := by
  unfold distributor.CTLR_GROUP1
  step*

@[step]
theorem dist_ctlr_fixed : distributor.CTLR_FIXED ⦃ _ => True ⦄ := by
  unfold distributor.CTLR_FIXED
  step*

@[step]
theorem typer_total : distributor.TYPER ⦃ _ => True ⦄ := by
  unfold distributor.TYPER
  step*

@[step]
theorem cpu_ctlr_fixed : cpuif.CTLR_FIXED ⦃ _ => True ⦄ := by
  unfold cpuif.CTLR_FIXED
  step*

@[step]
theorem sleep_total : redistributor.WAKER_PROCESSOR_SLEEP ⦃ _ => True ⦄ := by
  unfold redistributor.WAKER_PROCESSOR_SLEEP
  step*

@[step]
theorem children_total : redistributor.WAKER_CHILDREN_ASLEEP ⦃ _ => True ⦄ := by
  unfold redistributor.WAKER_CHILDREN_ASLEEP
  step*

@[simp] theorem sgi_base : redistributor.SGI_BASE = 65536#u32 := by unfold redistributor.SGI_BASE; rfl


@[step]
theorem virtual_count_spec (t : timer.GenericTimers) (count : U64) :
    timer.GenericTimers.virtual_count t count ⦃ _ => True ⦄ := by
  unfold timer.GenericTimers.virtual_count
  simp

@[step]
theorem read_ctl_spec (t : timer.Timer) (count : U64) : timer.Timer.read_ctl t count ⦃ _ => True ⦄ := by
  unfold timer.Timer.read_ctl
  step
  split <;> simp [lift]

@[step]
theorem write_ctl_spec (t : timer.Timer) (v : U32) : timer.Timer.write_ctl t v ⦃ _ => True ⦄ := by
  unfold timer.Timer.write_ctl
  simp [lift]

@[step]
theorem read_tval_spec (t : timer.Timer) (count : U64) : timer.Timer.read_tval t count ⦃ _ => True ⦄ := by
  unfold timer.Timer.read_tval
  simp [lift]

@[step]
theorem write_tval_spec (t : timer.Timer) (count : U64) (v : U32) :
    timer.Timer.write_tval t count v ⦃ _ => True ⦄ := by
  unfold timer.Timer.write_tval
  simp [lift]

@[step]
theorem timer_decode_spec (op0 op1 crn crm op2 : U8) :
    timer.TimerReg.decode op0 op1 crn crm op2 ⦃ _ => True ⦄ := by
  unfold timer.TimerReg.decode
  repeat' split
  all_goals simp

@[step]
theorem timer_read_spec (t : timer.GenericTimers) (reg : timer.TimerReg) (count : U64) (frequency : U32) :
    timer.GenericTimers.read t reg count frequency ⦃ _ => True ⦄ := by
  unfold timer.GenericTimers.read
  step
  cases reg <;> step*

@[step]
theorem timer_write_spec (t : timer.GenericTimers) (reg : timer.TimerReg) (count value : U64) :
    timer.GenericTimers.write t reg count value ⦃ _ => True ⦄ := by
  unfold timer.GenericTimers.write
  step
  cases reg <;> step*

@[step]
theorem next_interrupt_spec (t : timer.GenericTimers) (count : U64) :
    timer.GenericTimers.ticks_until_interrupt t count ⦃ _ => True ⦄ := by
  unfold timer.GenericTimers.ticks_until_interrupt
  step as ⟨i, hi⟩
  step as ⟨v, _⟩
  step as ⟨p, _⟩
  repeat' split
  all_goals simp

@[step]
theorem set_ppi_spec (a : cpuif.Cpu) (intid : U32) (high : Bool) : cpuif.Cpu.set_ppi a intid high ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.set_ppi
  step*

@[step]
theorem update_timers_spec (a : cpuif.Cpu) (t : timer.GenericTimers) (count : U64) :
    cpuif.Cpu.update_timers a t count ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.update_timers
  step*

@[step]
theorem sgi_decode_spec (value : U64) (group1 : Bool) : sgi.Sgi.decode value group1 ⦃ _ => True ⦄ := by
  unfold sgi.Sgi.decode
  step*

@[step]
theorem targets_spec (s : sgi.Sgi) (affinity : U32) (sender : Bool) :
    sgi.Sgi.targets s affinity sender ⦃ _ => True ⦄ := by
  unfold sgi.Sgi.targets
  step*

@[step]
theorem receive_sgi_spec (a : cpuif.Cpu) (s : sgi.Sgi) : cpuif.Cpu.receive_sgi a s ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.receive_sgi
  step as ⟨i, hi⟩
  have : i.val < 32 := by
    have : i.val < 16 := by rw [hi]; exact Nat.mod_lt _ (by decide)
    omega
  step with one_bit as ⟨m, hm⟩
  step*

@[step]
theorem icc_decode_spec (op0 op1 crn crm op2 : U8) : cpuif.IccReg.decode op0 op1 crn crm op2 ⦃ _ => True ⦄ := by
  unfold cpuif.IccReg.decode
  repeat' split
  all_goals simp

@[step]
theorem highest_of_spec (a : cpuif.Cpu) (d : distributor.Distributor) (group1 : Bool) :
    cpuif.Cpu.highest_of a d group1 ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.highest_of
  step as ⟨o, _⟩
  repeat' split
  all_goals simp

@[step]
theorem icc_read_spec (a : cpuif.Cpu) (d : distributor.Distributor) (reg : cpuif.IccReg) :
    cpuif.Cpu.icc_read a d reg ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.icc_read
  cases reg
  case Bpr1 => cases h : a.cbpr <;> simp [h, lift]
  case Ctlr =>
    obtain ⟨k, hk, -⟩ := ok_of_spec cpu_ctlr_fixed
    cases h : a.cbpr <;> cases h' : a.eoimode <;> simp [h, h', hk, lift]
  all_goals step*

@[step]
theorem icc_write_spec (a : cpuif.Cpu) (d : distributor.Distributor) (reg : cpuif.IccReg) (value : U64) :
    cpuif.Cpu.icc_write a d reg value ⦃ _ => True ⦄ := by
  unfold cpuif.Cpu.icc_write
  cases reg <;> step*

@[step]
theorem set_line_spec (d : distributor.Distributor) (intid : U32) (high : Bool) :
    distributor.Distributor.set_line d intid high ⦃ _ => True ⦄ := by
  unfold distributor.Distributor.set_line
  simp only [intid_limit, Aeneas.Std.bind_ok]
  step*

@[step]
theorem read_route_spec (d : distributor.Distributor) (at_ : U32) (size : U8) :
    distributor.Distributor.read_route d at_ size ⦃ _ => True ⦄ := by
  unfold distributor.Distributor.read_route
  have : d.route.length = 256 := by simp
  accesses
  all_goals (have : SPI_COUNT.val = 256 := by simp [spi_count]
             rw [i1_post, usize_val]; simp; scalar_tac)

@[step]
theorem write_route_spec (d : distributor.Distributor) (at_ : U32) (size : U8) (value : U64) :
    distributor.Distributor.write_route d at_ size value ⦃ _ => True ⦄ := by
  unfold distributor.Distributor.write_route
  have : d.route.length = 256 := by simp
  accesses
  all_goals (have : SPI_COUNT.val = 256 := by simp [spi_count]
             rw [i1_post, usize_val]; simp; scalar_tac)

set_option maxHeartbeats 4000000 in
/-- No read of the distributor's frame panics, at any offset and of any size. -/
@[step]
theorem dist_read_spec (d : distributor.Distributor) (offset : U32) (size : U8) :
    distributor.Distributor.read d offset size ⦃ _ => True ⦄ := by
  unfold distributor.Distributor.read
  simp only [intid_limit, Aeneas.Std.bind_ok]
  accesses
  all_goals scalar_tac

set_option maxHeartbeats 4000000 in
/-- Nor any write. -/
@[step]
theorem dist_write_spec (d : distributor.Distributor) (offset : U32) (size : U8) (value : U64) :
    distributor.Distributor.write d offset size value ⦃ _ => True ⦄ := by
  unfold distributor.Distributor.write
  simp only [intid_limit, Aeneas.Std.bind_ok]
  accesses
  all_goals scalar_tac

@[step]
theorem gicr_typer_spec (a : cpuif.Cpu) : redistributor.Cpu.gicr_typer a ⦃ _ => True ⦄ := by
  unfold redistributor.Cpu.gicr_typer
  cases h : a.last <;> simp only [Bool.false_eq_true, ite_true, ite_false, Aeneas.Std.bind_ok] <;> step*

/-- No access to a redistributor's frames panics either. -/
@[step]
theorem gicr_read_spec (a : cpuif.Cpu) (offset : U32) (size : U8) :
    redistributor.Cpu.gicr_read a offset size ⦃ _ => True ⦄ := by
  unfold redistributor.Cpu.gicr_read
  simp only [sgi_base]
  accesses
  all_goals scalar_tac

@[step]
theorem gicr_write_spec (a : cpuif.Cpu) (offset : U32) (size : U8) (value : U64) :
    redistributor.Cpu.gicr_write a offset size value ⦃ _ => True ⦄ := by
  unfold redistributor.Cpu.gicr_write
  simp only [sgi_base]
  accesses
  all_goals scalar_tac

end simee.gicv3
