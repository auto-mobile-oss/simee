/-
Proofs about `crates/emu-ioapic`, the I/O APIC's inputs (docs/verification.md).
`Simee/Ioapic/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-vmm`'s
`x86::ioapic` runs on every register access, line change and end of interrupt.

The guest writes entries and vectors, so no theorem assumes anything of them. A theorem of the form
`f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what it returns.
-/
import Aeneas
import Simee.Ioapic.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.ioapic

/-! ## Entries, by their bits -/

/-- Bit `i` of a redirection entry. -/
def bit (e : U64) (i : Nat) : Bool := e.bv.getLsbD i

abbrev masked (p : Pin) : Bool := bit p.entry 16
abbrev level (p : Pin) : Bool := bit p.entry 15
/-- Remote IRR: a level interrupt was sent and its EOI hasn't come. -/
abbrev waits (p : Pin) : Bool := bit p.entry 14
/-- The vector an entry sends. -/
abbrev vec (p : Pin) : Nat := p.entry.val % 256

/-- What holds of every input between steps: a level input is pending exactly while its line is
raised. `reset`, `write_half`, `service`, `set_line` and `eoi` keep it (their specs below). -/
def Settled (p : Pin) : Prop := level p = true → p.pending = p.line

@[simp] theorem delivery_status_eq : DELIVERY_STATUS = ok 4096#u64 := by unfold DELIVERY_STATUS; rfl
@[simp] theorem remote_irr_eq : REMOTE_IRR = ok 16384#u64 := by unfold REMOTE_IRR; rfl
@[simp] theorem trigger_level_eq : TRIGGER_LEVEL = ok 32768#u64 := by unfold TRIGGER_LEVEL; rfl
@[simp] theorem masked_eq : MASKED = ok 65536#u64 := by unfold MASKED; rfl

theorem bit_or (a b : U64) (i : Nat) : bit (a ||| b) i = (bit a i || bit b i) := by
  simp [bit]
theorem bit_and (a b : U64) (i : Nat) : bit (a &&& b) i = (bit a i && bit b i) := by
  simp [bit]
theorem bit_not (a : U64) (i : Nat) (h : i < 64) : bit (~~~a) i = !bit a i := by
  simp [bit, h]

/-- Testing one bit with a mask. -/
theorem test_bit (e m : U64) (n : Nat) (h : m.bv = BitVec.twoPow 64 n) :
    ((e &&& m) != 0#u64) = bit e n := by
  have hz : ((e &&& m) = 0#u64) ↔ e.bv &&& m.bv = 0#64 := by
    constructor
    · intro hc; have := congrArg UScalar.bv hc; simpa using this
    · intro h0; apply UScalar.eq_of_val_eq; simp only [UScalar.val, UScalar.bv_and, h0]; rfl
  rw [h, BitVec.and_twoPow] at hz
  cases hg : e.bv.getLsbD n
  · simp [hg] at hz; simp [bit, hg, hz]
  · have hn : n < 64 := BitVec.lt_of_getLsbD hg
    have h2 : BitVec.twoPow 64 n ≠ 0#64 := fun h0 => by
      have h1 := congrArg (fun x : BitVec 64 => x.getLsbD n) h0
      simp only [BitVec.getLsbD_twoPow, BitVec.getLsbD_zero] at h1
      simp [hn] at h1
    simp only [hg, ite_true] at hz
    have : ¬ (e &&& m) = 0#u64 := fun hc => h2 (hz.mp hc)
    simp [bit, hg, this]

/-- A one-bit mask's bits. -/
theorem bit_mask (m : U64) (n i : Nat) (hn : n < 64) (h : m.bv = BitVec.twoPow 64 n) :
    bit m i = decide (i = n) := by
  rw [bit, h, BitVec.getLsbD_twoPow]
  by_cases hi : n = i
  · subst hi; simp [hn]
  · simp [hi, Ne.symm hi]

theorem irr_bit (i : Nat) : bit 16384#u64 i = decide (i = 14) := bit_mask _ 14 i (by decide) (by decide)
theorem status_bit (i : Nat) : bit 4096#u64 i = decide (i = 12) := bit_mask _ 12 i (by decide) (by decide)

@[simp] theorem is_masked_eq (e : U64) : is_masked e = ok (bit e 16) := by
  simp [is_masked, lift, test_bit e 65536#u64 16 (by decide)]
@[simp] theorem is_level_eq (e : U64) : is_level e = ok (bit e 15) := by
  simp [is_level, lift, test_bit e 32768#u64 15 (by decide)]
@[simp] theorem awaits_eoi_eq (e : U64) : awaits_eoi e = ok (bit e 14) := by
  simp [awaits_eoi, lift, test_bit e 16384#u64 14 (by decide)]

/-! ## Each function -/

/-- An input at reset is masked, with nothing raised, pending or outstanding. -/
theorem reset_spec :
    reset ⦃ p => masked p = true ∧ level p = false ∧ waits p = false ∧ p.line = false ∧
      p.pending = false ∧ Settled p ⦄ := by
  simp [reset, Settled, masked, level, waits, bit]

/-- `register` never panics, and names an input's entry exactly for the two indices of an input
that exists: the lookup it leads to is in bounds. -/
theorem register_spec (index pins : U8) :
    register index pins ⦃ r => ∀ (pin : U8) (high : Bool),
      r = Register.Entry pin high ↔ pin.val < pins.val ∧ index.val = 16 + 2 * pin.val + high.toNat ⦄ := by
  have hodd : (index &&& 1#u8).val = index.val % 2 := by simp [Nat.and_one_is_mod]
  have hne : ((index &&& 1#u8) != 0#u8) = decide (index.val % 2 = 1) := by
    by_cases h0 : (index &&& 1#u8) = 0#u8
    · have : (index &&& 1#u8).val = 0 := by rw [h0]; rfl
      have : ¬ index.val % 2 = 1 := by omega
      simp [h0, this]
    · have : (index &&& 1#u8).val ≠ 0 := fun hv => h0 (UScalar.eq_of_val_eq (by simpa using hv))
      have : index.val % 2 = 1 := by omega
      simp [h0, this]
  unfold register
  simp only [lift]
  step*
  all_goals (intro pin high; cases high)
  all_goals simp
  all_goals scalar_tac

/-- `half` never panics: the entry's upper or lower 32 bits. -/
theorem half_spec (e : U64) (high : Bool) :
    half e high ⦃ r => r.val = if high then e.val / 2 ^ 32 else e.val % 2 ^ 32 ⦄ := by
  unfold half
  have := e.hBounds
  cases high
  · simp [UScalar.cast_val_eq]
  · simp only [ite_true]
    step as ⟨i, hi⟩
    simp [UScalar.cast_val_eq, hi, Nat.shiftRight_eq_div_pow] at *
    omega

/-- The bits of the guest's 32-bit value, in the half they are written to. -/
theorem bit_low (v : U32) (i : Nat) : bit (UScalar.cast .U64 v) i = v.bv.getLsbD i := by
  show (v.bv.setWidth 64).getLsbD i = _
  rw [BitVec.getLsbD_setWidth]
  by_cases hi : i < 64
  · simp [hi]
  · have : v.bv.getLsbD i = false := BitVec.getLsbD_of_ge _ _ (show 32 ≤ i by omega)
    rw [this]; simp

theorem write_low (e : U64) (v : U32) (i : Nat) (h : i < 64) :
    bit ((e &&& 18446744069414584320#u64) ||| UScalar.cast .U64 v) i =
      if 32 ≤ i then bit e i else v.bv.getLsbD i := by
  rw [bit_or, bit_and, bit_low]
  have hm : bit 18446744069414584320#u64 i = decide (32 ≤ i) := by
    revert i; decide
  rw [hm]
  by_cases h32 : 32 ≤ i
  · simp [h32]
  · simp [h32]

theorem write_high (e s : U64) (v : U32) (i : Nat) (h : i < 64)
    (hs : s.bv = (UScalar.cast .U64 v : U64).bv <<< 32) :
    bit ((e &&& 4294967295#u64) ||| s) i = if 32 ≤ i then v.bv.getLsbD (i - 32) else bit e i := by
  rw [bit_or, bit_and]
  have hm : bit 4294967295#u64 i = decide (i < 32) := by
    revert i; decide
  have hv := bit_low v (i - 32)
  unfold bit at hv
  have hb : bit s i = (decide (32 ≤ i) && v.bv.getLsbD (i - 32)) := by
    rw [bit, hs, BitVec.getLsbD_shiftLeft, hv]; by_cases h32 : 32 ≤ i <;> simp [h32, h]
  rw [hm, hb]
  by_cases h32 : 32 ≤ i
  · simp [h32, show ¬ i < 32 by omega]
  · simp [h32, show i < 32 by omega]

/-- Putting the read-only bits of the old entry back into the new one. -/
theorem keep_read_only (new old : U64) (i : Nat) (h : i < 64) :
    bit ((new &&& ~~~(4096#u64 ||| 16384#u64)) ||| (old &&& (4096#u64 ||| 16384#u64))) i =
      if i = 12 ∨ i = 14 then bit old i else bit new i := by
  rw [bit_or, bit_and, bit_and, bit_not _ _ h, bit_or, status_bit, irr_bit]
  by_cases h1 : i = 12 <;> by_cases h2 : i = 14 <;> simp [h1, h2]

/-- What `write_half` makes of a new value of the whole entry. -/
def write_entry_of (p : Pin) (new : U64) : Pin :=
  let entry := (new &&& ~~~(4096#u64 ||| 16384#u64)) ||| (p.entry &&& (4096#u64 ||| 16384#u64))
  if bit entry 15 then { p with entry, pending := p.line } else { p with entry := entry &&& ~~~16384#u64 }

theorem write_entry (p : Pin) (new : U64) :
    let q := write_entry_of p new
    (∀ i < 64, bit q.entry i =
        if i = 12 then bit p.entry 12
        else if i = 14 then (bit p.entry 14 && level q)
        else bit new i) ∧
      q.line = p.line ∧ (level q = false → q.pending = p.pending) ∧ Settled q := by
  intro q
  have hq : q = write_entry_of p new := rfl
  unfold write_entry_of at hq
  have k := keep_read_only new p.entry
  have k15 := k 15 (by decide)
  simp only [show ¬ (15 = 12 ∨ 15 = 14) by decide, ite_false] at k15
  simp only [k15] at hq
  cases hl : bit new 15 <;> simp only [hl, ite_true, Bool.false_eq_true, ite_false] at hq <;> rw [hq]
  · have l0 : level { p with entry := ((new &&& ~~~(4096#u64 ||| 16384#u64)) |||
        (p.entry &&& (4096#u64 ||| 16384#u64))) &&& ~~~16384#u64 } = false := by
      simp only [level, bit_and, bit_not _ 15 (by decide : 15 < 64), k15, hl, Bool.false_and]
    refine ⟨fun i hi => ?_, rfl, fun _ => rfl, fun h => by rw [l0] at h; cases h⟩
    rw [l0, bit_and, bit_not _ _ hi, irr_bit, k i hi]
    by_cases h1 : i = 12 <;> by_cases h2 : i = 14 <;> simp [h1, h2]
  · refine ⟨fun i hi => ?_, rfl, fun h => ?_, fun _ => rfl⟩
    · simp only [level, k15, hl, k i hi, Bool.and_true]
      by_cases h1 : i = 12 <;> by_cases h2 : i = 14 <;> simp [h1, h2]
    · simp only [level, k15, hl] at h; cases h

/-- `write_half` never panics. The guest changes only the half it writes, and in it neither
delivery status (bit 12) nor remote IRR (bit 14), which only goes, when the entry becomes edge
triggered: then there is no EOI to wait for. The line stays, and so does an edge not sent yet. -/
theorem write_half_spec (p : Pin) (high : Bool) (v : U32) :
    write_half p high v ⦃ q =>
      (∀ i < 64, bit q.entry i =
        if i = 12 then bit p.entry 12
        else if i = 14 then (bit p.entry 14 && level q)
        else if high = decide (32 ≤ i) then v.bv.getLsbD (i % 32)
        else bit p.entry i) ∧
      q.line = p.line ∧ (level q = false → q.pending = p.pending) ∧ Settled q ⦄ := by
  have run : ∀ new : U64, (do
      let read_only ← lift (4096#u64 ||| 16384#u64)
      let i2 ← lift (~~~ read_only)
      let i3 ← lift (new &&& i2)
      let i4 ← lift (p.entry &&& read_only)
      let entry ← lift (i3 ||| i4)
      let b ← is_level entry
      if b
      then ok { p with entry, pending := p.line }
      else
        let i5 ← lift (~~~ 16384#u64)
        let i6 ← lift (entry &&& i5)
        ok { p with entry := i6 }) = ok (write_entry_of p new) := by
    intro new
    simp only [lift, is_level_eq, Aeneas.Std.bind_ok, write_entry_of]
    split <;> rfl
  cases high
  · have e : write_half p false v =
        ok (write_entry_of p ((p.entry &&& 18446744069414584320#u64) ||| UScalar.cast .U64 v)) := by
      rw [← run, write_half, delivery_status_eq, remote_irr_eq]
      simp only [lift, Bool.false_eq_true, ite_false, Aeneas.Std.bind_ok]
    rw [e, spec_ok]
    obtain ⟨h1, h2⟩ := write_entry p ((p.entry &&& 18446744069414584320#u64) ||| UScalar.cast .U64 v)
    refine ⟨fun i hi => ?_, h2⟩
    rw [h1 i hi, write_low _ _ _ hi]
    by_cases h32 : 32 ≤ i
    · simp [h32]
    · simp [h32, Nat.mod_eq_of_lt (Nat.lt_of_not_le h32)]
  · obtain ⟨s, hs, hv⟩ : ∃ s : U64, (UScalar.cast .U64 v : U64) <<< 32#i32 = ok s ∧
        s.bv = (UScalar.cast .U64 v : U64).bv <<< 32 := ⟨⟨(UScalar.cast .U64 v : U64).bv <<< 32⟩, rfl, rfl⟩
    have e : write_half p true v = ok (write_entry_of p ((p.entry &&& 4294967295#u64) ||| s)) := by
      rw [← run, write_half, delivery_status_eq, remote_irr_eq]
      simp only [lift, ite_true, hs, Aeneas.Std.bind_ok]
    rw [e, spec_ok]
    obtain ⟨h1, h2⟩ := write_entry p ((p.entry &&& 4294967295#u64) ||| s)
    refine ⟨fun i hi => ?_, h2⟩
    rw [h1 i hi, write_high _ _ _ _ hi hv]
    by_cases h32 : 32 ≤ i
    · have : i % 32 = i - 32 := by omega
      simp [h32, this]
    · simp [h32]

/-- `service` never panics, and sends exactly when something is pending, the entry isn't masked, and
no EOI of a level interrupt is outstanding. Sending sets a level entry's remote IRR and uses up an
edge; nothing else changes. -/
theorem service_spec (p : Pin) :
    service p ⦃ s =>
      s.sends = (p.pending && !masked p && !(level p && waits p)) ∧
      (∀ i, bit s.pin.entry i = (bit p.entry i || (decide (i = 14) && s.sends && level p))) ∧
      s.pin.line = p.line ∧ s.pin.pending = (p.pending && (level p || !s.sends)) ∧
      (Settled p → Settled s.pin) ⦄ := by
  unfold service
  cases hp : p.pending <;> cases hm : bit p.entry 16 <;> cases hl : bit p.entry 15 <;>
    cases hw : bit p.entry 14 <;>
    simp_all [masked, level, waits, lift, bit_or, irr_bit, Settled]

/-- `set_line` is `service` on the input with its line and what it has pending brought up to date. -/
theorem set_line_run (p : Pin) (l : Bool) : set_line p l =
      service { p with line := l, pending := if level p then l else (p.pending || (l && !p.line)) } := by
  obtain ⟨e, ln, pe⟩ := p
  unfold set_line
  simp only [is_level_eq, Aeneas.Std.bind_ok, level]
  generalize bit e 15 = b
  generalize service = f
  cases b <;> cases l <;> cases ln <;> cases pe <;> simp

/-- `set_line` never panics. A level input is pending exactly while its line is raised; an edge one
from a rising edge until it is sent. Then the input sends what `service` would. -/
theorem set_line_spec (p : Pin) (l : Bool) :
    set_line p l ⦃ s =>
      let pending := if level p then l else (p.pending || (l && !p.line))
      s.sends = (pending && !masked p && !(level p && waits p)) ∧
      (∀ i, bit s.pin.entry i = (bit p.entry i || (decide (i = 14) && s.sends && level p))) ∧
      s.pin.line = l ∧ s.pin.pending = (pending && (level p || !s.sends)) ∧ Settled s.pin ⦄ := by
  rw [set_line_run]
  refine spec_mono (service_spec _) ?_
  rintro s ⟨h1, h2, h3, h4, h5⟩
  refine ⟨h1, h2, h3, h4, h5 fun h => ?_⟩
  simp only [level] at h ⊢
  simp [h]

/-- `eoi` never panics. The EOI of an entry's own vector, while one is awaited, clears remote IRR and
sends again what is still pending; any other leaves the input exactly as it was, and sends nothing. -/
theorem eoi_spec (p : Pin) (v : U8) :
    eoi p v ⦃ s =>
      if waits p = true ∧ vec p = v.val then
        s.sends = (p.pending && !masked p) ∧
        (∀ i < 64, bit s.pin.entry i = if i = 14 then s.sends && level p else bit p.entry i) ∧
        s.pin.line = p.line ∧ s.pin.pending = (p.pending && (level p || !s.sends)) ∧
        (Settled p → Settled s.pin)
      else s.pin = p ∧ s.sends = false ⦄ := by
  have hv : ((p.entry &&& 255#u64) = UScalar.cast .U64 v) ↔ vec p = v.val := by
    have h1 : (p.entry &&& 255#u64).val = p.entry.val % 256 := by
      have := Nat.and_two_pow_sub_one_eq_mod p.entry.val 8
      simpa using this
    have h2 : (UScalar.cast .U64 v : U64).val = v.val := by simp
    constructor
    · intro h; have := congrArg UScalar.val h; rw [h1, h2] at this; exact this
    · intro h; apply UScalar.eq_of_val_eq; rw [h1, h2]; exact h
  unfold eoi
  simp only [awaits_eoi_eq, remote_irr_eq, lift, Aeneas.Std.bind_ok, hv]
  cases hw : bit p.entry 14
  · simp [waits, hw]
  · by_cases hx : vec p = v.val
    · simp only [waits, hw, hx, and_self, ite_true]
      refine spec_mono (service_spec _) ?_
      have nb : ∀ i < 64, bit (p.entry &&& ~~~16384#u64) i = (bit p.entry i && !decide (i = 14)) := by
        intro i hi; rw [bit_and, bit_not _ _ hi, irr_bit]
      rintro s ⟨h1, h2, h3, h4, h5⟩
      simp only [masked, level, waits, nb 14 (by decide), nb 15 (by decide), nb 16 (by decide)] at h1 h2 h4
      simp at h1 h4
      refine ⟨by simpa [masked] using h1, fun i hi => ?_, h3, by simpa [level] using h4, fun h => h5 ?_⟩
      · rw [h2 i, nb i hi]; by_cases h14 : i = 14 <;> simp [h14, level]
      · intro hl; apply h; simp only [level, nb 15 (by decide)] at hl ⊢; simpa using hl
    · simp [waits, hw, hx]

/-! ## What a device and its driver rely on -/

/-- A masked entry never sends, whatever its line does and whichever EOI arrives. -/
theorem masked_never_sends (p : Pin) (h : masked p = true) :
    (∀ l, set_line p l ⦃ s => s.sends = false ⦄) ∧ (∀ v, eoi p v ⦃ s => s.sends = false ⦄) ∧
      service p ⦃ s => s.sends = false ⦄ := by
  refine ⟨fun l => spec_mono (set_line_spec p l) ?_, fun v => spec_mono (eoi_spec p v) ?_,
    spec_mono (service_spec p) ?_⟩
  · rintro s ⟨h1, -⟩; simp [h1, h]
  · intro s hs; split at hs
    · simp [hs.1, h]
    · exact hs.2
  · rintro s ⟨h1, -⟩; simp [h1, h]

/-- While a level input awaits its EOI it doesn't send again, whatever its line does, and it goes on
waiting; so does an EOI of another vector leave it. -/
theorem level_waits (p : Pin) (hl : level p = true) (hw : waits p = true) :
    (∀ l, set_line p l ⦃ s => s.sends = false ∧ level s.pin = true ∧ waits s.pin = true ⦄) ∧
      ∀ v, vec p ≠ v.val → eoi p v ⦃ s => s.sends = false ∧ s.pin = p ⦄ := by
  refine ⟨fun l => spec_mono (set_line_spec p l) ?_, fun v hv => spec_mono (eoi_spec p v) ?_⟩
  · rintro s ⟨h1, h2, -⟩
    refine ⟨by simp [h1, hl, hw], ?_, ?_⟩
    · simp only [level] at hl ⊢; simp [h2, hl]
    · simp only [waits] at hw ⊢; simp [h2, hw]
  · intro s hs; simp only [hv, and_false, ite_false] at hs; exact ⟨hs.2, hs.1⟩

/-- Sending a level interrupt makes the input wait for its EOI, and that EOI sends it again exactly
when the line is still raised and the entry unmasked: no interrupt lost, none too many. -/
theorem level_eoi_resends (p : Pin) (v : U8) (hs : Settled p) (hl : level p = true)
    (hw : waits p = true) (hv : vec p = v.val) :
    eoi p v ⦃ s => s.sends = (p.line && !masked p) ∧ waits s.pin = s.sends ∧ level s.pin = true ⦄ := by
  refine spec_mono (eoi_spec p v) ?_
  intro s h
  simp only [hw, hv, and_self, ite_true] at h
  obtain ⟨h1, h2, -⟩ := h
  refine ⟨by rw [h1, hs hl], ?_, ?_⟩
  · simp [waits, h2 14 (by decide), hl]
  · simpa [level, h2 15 (by decide)] using hl

/-- An unmasked level input whose line rises sends, and then waits. -/
theorem level_sends (p : Pin) (hl : level p = true) (hm : masked p = false) (hw : waits p = false) :
    set_line p true ⦃ s => s.sends = true ∧ waits s.pin = true ⦄ := by
  refine spec_mono (set_line_spec p true) ?_
  rintro s ⟨h1, h2, -⟩
  have : s.sends = true := by simp [h1, hl, hm, hw]
  exact ⟨this, by simp [waits, h2, this, hl]⟩

/-- An edge sends once: the line staying up, or a later `service`, sends nothing more. -/
theorem edge_sends_once (p : Pin) (he : level p = false) (hm : masked p = false) (hd : p.line = false) :
    set_line p true ⦃ s => s.sends = true ∧
      set_line s.pin true ⦃ r => r.sends = false ⦄ ∧ service s.pin ⦃ r => r.sends = false ⦄ ⦄ := by
  refine spec_mono (set_line_spec p true) ?_
  rintro s ⟨h1, h2, h3, h4, -⟩
  have sent : s.sends = true := by simp [h1, he, hm, hd]
  have hp : s.pin.pending = false := by simp [h4, he, sent]
  have hl : level s.pin = false := by simp only [level] at he ⊢; simp [h2, he]
  refine ⟨sent, spec_mono (set_line_spec _ true) ?_, spec_mono (service_spec _) ?_⟩
  · rintro r ⟨r1, -⟩; simp [r1, hl, hp, h3]
  · rintro r ⟨r1, -⟩; simp [r1, hp]

/-- An edge that arrives while its entry is masked isn't lost: when a write leaves the entry
edge-triggered and unmasked, `service` sends it, once. -/
theorem masked_edge_is_kept (p : Pin) (he : level p = false) (hm : masked p = true) (hd : p.line = false) :
    set_line p true ⦃ s => s.sends = false ∧ ∀ high v,
      write_half s.pin high v ⦃ q => level q = false → masked q = false →
        service q ⦃ r => r.sends = true ∧ r.pin.pending = false ⦄ ⦄ ⦄ := by
  refine spec_mono (set_line_spec p true) ?_
  rintro s ⟨h1, -, -, h4, -⟩
  have quiet : s.sends = false := by simp [h1, hm]
  have hp : s.pin.pending = true := by simp [h4, he, hd, quiet]
  refine ⟨quiet, fun high v => spec_mono (write_half_spec s.pin high v) ?_⟩
  rintro q ⟨-, -, q3, -⟩ hl hmq
  refine spec_mono (service_spec q) ?_
  rintro r ⟨r1, -, -, r4, -⟩
  have : r.sends = true := by simp [r1, q3 hl, hp, hmq, hl]
  exact ⟨this, by simp [r4, hl, this]⟩

end simee.ioapic
