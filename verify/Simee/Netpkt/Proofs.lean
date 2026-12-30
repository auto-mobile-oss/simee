/-
Proofs about `crates/emu-netpkt`, the length math of the frames `emu-vmm`'s userspace network
stack reads from the guest and builds for it (docs/verification.md). `Simee/Netpkt/Code/` is
Aeneas's translation of that crate: scripts/verify.sh regenerates it and fails when the committed
copy is stale, so these theorems are about the code `emu-vmm`'s `net::packet` runs.

The guest writes every header byte these functions read, so no theorem assumes anything of them.
The `usize` width is left open (32 or 64 bits), as Rust leaves it.
-/
import Aeneas
import Simee.Netpkt.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.netpkt

/-- Binding a choice between two plain values is the choice of value. -/
theorem bind_ite_ok {α β : Type} (c : Prop) [Decidable c] (a b : α) (f : α → Result β) :
    (do let x ← (if c then ok a else ok b); f x) = f (if c then a else b) := by
  split <;> simp

/-- Masking with 13 ones keeps the low 13 bits. -/
theorem and_8191 (x : Nat) : x &&& 8191 = x % 8192 := by
  have := Nat.and_two_pow_sub_one_eq_mod x 13; simpa using this

/-- Setting bit 13 above a 13-bit value adds it. -/
theorem or_8192 (y : Nat) : 8192 ||| y % 8192 = 8192 + y % 8192 := by
  have := Nat.two_pow_add_eq_or_of_lt (i := 13) (Nat.mod_lt y (by decide)) 1
  simpa using this.symm

/-- `!x` on a `u16` is `65535 - x`. -/
theorem u16_not_val (x : U16) : (~~~x).val = 65535 - x.val := by
  show (~~~x.bv).toNat = 65535 - x.bv.toNat
  simp

/-- `ihl_bytes` never panics: four bytes per 32-bit word of the IHL nibble. -/
@[step]
theorem ihl_bytes_spec (b : U8) :
    ihl_bytes b ⦃ r => r.val = b.val % 16 * 4 ⦄ := by
  unfold ihl_bytes lift
  step*

/-- `ipv4_span` never panics and accepts a header exactly when it is IPv4, a minimal header fits,
its IHL is at least 5 and its total length covers the header and fits the bytes there are; then
`b[start..end]` is in bounds. -/
theorem ipv4_span_spec (len : Usize) (v : U8) (t : U16) :
    ipv4_span len v t ⦃ r => match r with
      | some s => s.start.val = v.val % 16 * 4 ∧ s.end.val = t.val ∧ v.val / 16 = 4 ∧
          20 ≤ s.start.val ∧ s.start.val ≤ s.end.val ∧ s.end.val ≤ len.val
      | none => ¬(v.val / 16 = 4 ∧ 20 ≤ len.val ∧ 20 ≤ v.val % 16 * 4 ∧
          v.val % 16 * 4 ≤ t.val ∧ t.val ≤ len.val) ⦄ := by
  unfold ipv4_span lift IP_HDR
  have ht := t.hBounds
  step*

/-- `ipv4_clamped` never panics, clamps the total length to the bytes there are, and returns a
span inside them exactly when the header is at least minimal and ends inside that. -/
theorem ipv4_clamped_spec (len : Usize) (v : U8) (t : U16) :
    ipv4_clamped len v t ⦃ r => match r with
      | some s => s.start.val = v.val % 16 * 4 ∧ s.end.val = min t.val len.val ∧
          20 ≤ s.start.val ∧ s.start.val ≤ s.end.val ∧ s.end.val ≤ len.val
      | none => ¬(20 ≤ v.val % 16 * 4 ∧ v.val % 16 * 4 ≤ min t.val len.val) ⦄ := by
  unfold ipv4_clamped lift IP_HDR
  have ht := t.hBounds
  have hw : 2 ^ 16 ≤ 2 ^ System.Platform.numBits := by
    rcases System.Platform.numBits_eq with h | h <;> simp [h]
  have htc : (UScalar.cast UScalarTy.Usize t).val = t.val := by
    simp only [UScalar.cast_val_eq, UScalarTy.Usize_numBits_eq, UScalarTy.U16_numBits_eq] at *
    exact Nat.mod_eq_of_lt (by omega)
  simp only [bind_ite_ok]
  step*
  all_goals split_ifs at * <;> simp_all [UScalar.lt_equiv]
  omega

/-- `tcp_no_payload` never panics and is true exactly when the segment holds a whole TCP header
and nothing past its data offset. -/
theorem tcp_no_payload_spec (l : Usize) (d : U8) :
    tcp_no_payload l d ⦃ b => (b ↔ 20 ≤ l.val ∧ l.val ≤ d.val / 16 * 4) ⦄ := by
  unfold tcp_no_payload lift TCP_HDR
  step*

/-- `udp_end` never panics and accepts a UDP length exactly when it covers the header and fits
the transport bytes; then `l4[8..end]` is in bounds. -/
theorem udp_end_spec (l : Usize) (u : U16) :
    udp_end l u ⦃ r => match r with
      | some e => e.val = u.val ∧ 8 ≤ e.val ∧ e.val ≤ l.val
      | none => ¬(8 ≤ u.val ∧ u.val ≤ l.val) ⦄ := by
  unfold udp_end lift UDP_HDR
  have ht := u.hBounds
  step*

/-- `ip_payload_start` never panics, skips an IPv4 header only when the bytes start with one,
and never returns a start past the bytes there are. -/
theorem ip_payload_start_spec (len : Usize) (first : U8) :
    ip_payload_start len first ⦃ r => match r with
      | some s => s.val ≤ len.val ∧
          s.val = (if len.val = 0 ∨ first.val / 16 ≠ 4 then 0 else first.val % 16 * 4)
      | none => len.val ≠ 0 ∧ first.val / 16 = 4 ∧ len.val < first.val % 16 * 4 ⦄ := by
  unfold ip_payload_start
  step* <;> simp_all [Nat.shiftRight_eq_div_pow]

/-- `fragments` never panics: one frame at least, then one per 1480 bytes, rounded up. -/
theorem fragments_spec (len : Usize) :
    fragments len ⦃ r => r.val = if len.val = 0 then 1 else (len.val + 1479) / 1480 ⦄ := by
  unfold fragments FRAGMENT
  step*
  by_cases hc : i = len
  · have hv : i.val = len.val := by rw [hc]
    rw [ite_eq_left_of_eq_true _ _ (eq_true hc), bind_ok]
    clear hc
    split
    · rename_i hz
      have hz' : n.val = 0 := by rw [hz]; rfl
      have h1 : (1#usize).val = 1 := rfl
      simp only [WP.spec_ok, h1]; split <;> omega
    · rename_i hz
      have hz' : n.val ≠ 0 := fun e => hz (UScalar.eq_of_val_eq (by rw [e]; rfl))
      simp only [WP.spec_ok]; split <;> omega
  · have hv : i.val ≠ len.val := fun e => hc (UScalar.eq_of_val_eq e)
    rw [ite_eq_right_of_eq_false _ _ (eq_false hc)]
    step*; split <;> scalar_tac

/-- `fragment` never panics for an offset inside the payload. It takes at most 1480 bytes,
ends inside the payload, sets "more fragments" exactly when bytes remain, writes the exact IPv4
total length, and for any datagram up to 64 KiB writes the exact flag and 8-byte offset. -/
theorem fragment_spec (len offset : Usize) (h : offset.val ≤ len.val) :
    fragment len offset ⦃ f =>
      f.end.val = min len.val (offset.val + 1480) ∧ offset.val ≤ f.end.val ∧
      f.end.val ≤ len.val ∧ (f.more ↔ f.end.val < len.val) ∧
      f.total_len.val = 20 + (f.end.val - offset.val) ∧
      (len.val < 65536 →
        f.flags_offset.val = (if f.more then 8192 else 0) + offset.val / 8) ⦄ := by
  unfold fragment FRAGMENT lift IP_HDR
  step*
  simp only [bind_ite_ok]
  by_cases hc : i < 1480#usize
  · have hv : i.val < 1480 := by scalar_tac
    rw [ite_eq_left_of_eq_true _ _ (eq_true hc), bind_ok]
    step*
    simp only [UScalar.val_or, UScalar.val_and, UScalar.cast_val_eq, UScalarTy.U16_numBits_eq] at *
    split_ifs <;> simp_all [and_8191]
    omega
  · have hv : ¬ i.val < 1480 := by scalar_tac
    rw [ite_eq_right_of_eq_false _ _ (eq_false hc)]
    step*
    simp only [UScalar.val_or, UScalar.val_and, UScalar.cast_val_eq, UScalarTy.U16_numBits_eq] at *
    split_ifs <;> simp_all [and_8191, or_8192] <;> omega

/-- `fold` never panics and is the Internet checksum of the sum: the complement of a 16-bit value
congruent to it modulo 2^16 - 1, which is 0 only for a zero sum. -/
theorem fold_spec (acc : U32) :
    fold acc ⦃ r => ∃ a : Nat, r.val = 65535 - a ∧ a < 65536 ∧ a % 65535 = acc.val % 65535 ∧
      (a = 0 ↔ acc.val = 0) ⦄ := by
  unfold fold lift
  step*
  simp only [UScalar.val_and, Nat.shiftRight_eq_div_pow, u16_not_val, UScalar.cast_val_eq,
    UScalarTy.U16_numBits_eq] at *
  have e : ∀ x : Nat, x &&& 65535 = x % 65536 := by
    intro x; have := Nat.and_two_pow_sub_one_eq_mod x 16; simpa using this
  have hv : (65535#u32).val = 65535 := rfl
  have := acc.hBounds
  simp only [e, hv, UScalarTy.U32_numBits_eq] at a_post a1_post this
  refine ⟨a1.val, ?_, ?_, ?_, ?_⟩ <;> omega

/-- Walking a payload with `fragment` from offset 0, the `k`-th of the `fragments len` steps
starts inside the payload, "more fragments" is set on all but the last, and the last ends at
`len`: the fragments cover every byte once, in `fragments len` frames. -/
theorem fragment_walk (len k : Nat)
    (hk : k < (if len = 0 then 1 else (len + 1479) / 1480)) :
    k * 1480 ≤ len ∧
    ((k + 1) * 1480 < len ↔ k + 1 < (if len = 0 then 1 else (len + 1479) / 1480)) ∧
    len ≤ (if len = 0 then 1 else (len + 1479) / 1480) * 1480 := by
  by_cases h0 : len = 0 <;> simp only [h0, ↓reduceIte] at * <;> omega

end simee.netpkt
