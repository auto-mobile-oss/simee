/-
Proofs about `crates/emu-vsockcredit`, virtio-vsock's credit accounting (docs/verification.md).
`Simee/Vsockcredit/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it
and fails when the committed copy is stale, so these theorems are about the code `emu-vmm`'s
`virtio::vsock` runs.

The counters wrap at 2^32 and the guest sets its own, so no theorem assumes anything of them.
`dist a b` is `a - b` counted modulo 2^32: the bytes from counter `b` up to counter `a`.
-/
import Aeneas
import Simee.Vsockcredit.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.vsockcredit

/-- `a - b` modulo 2^32, for counter values below 2^32. -/
def dist (a b : Nat) : Nat := (a + 4294967296 - b) % 4294967296

/-- `saturating_sub` is `Nat` subtraction: it stops at 0. -/
theorem saturating_sub_val (x y : U32) :
    (core.num.U32.saturating_sub x y).val = x.val - y.val := by
  have := x.hBounds
  simp only [core.num.U32.saturating_sub, UScalar.saturating_sub]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp [UScalarTy.U32_numBits_eq] at *
  omega

/-- `wrapping_add` is addition modulo 2^32. -/
theorem wrapping_add_val (x y : U32) :
    (core.num.U32.wrapping_add x y).val = (x.val + y.val) % 4294967296 := by
  simp [UScalar.size_def]

/-- `wrapping_sub` is `dist`. -/
theorem wrapping_sub_val (x y : U32) :
    (core.num.U32.wrapping_sub x y).val = dist x.val y.val := by
  have := y.hBounds
  simp [dist, UScalar.size_def] at *
  omega

/-- `in_flight` never panics and counts the bytes sent and not yet forwarded, across a wrap. -/
theorem in_flight_spec (tx fwd : U32) :
    in_flight tx fwd ⦃ r => r.val = dist tx.val fwd.val ⦄ := by
  unfold in_flight; have := fwd.hBounds
  simp [dist, UScalar.size_def] at *; omega

/-- `tx_credit` never panics: the peer's buffer less what is in flight, and 0 (not a wrapped
huge credit) when the peer's counters claim more in flight than its buffer holds. -/
theorem tx_credit_spec (buf fwd tx : U32) :
    tx_credit buf fwd tx ⦃ r => r.val = buf.val - dist tx.val fwd.val ⦄ := by
  unfold tx_credit in_flight; have := fwd.hBounds
  simp [dist, UScalar.size_def, saturating_sub_val] at *; omega

/-- `send_len` never panics and sends no more than the credit, the packet limit, what is
pending, or the room in the guest's buffer: the least of the four. -/
theorem send_len_spec (pending : Usize) (credit : U32) (room : Usize) (max_pkt : U32) :
    send_len pending credit room max_pkt ⦃ r =>
      r.val = min (min (min credit.val max_pkt.val) pending.val) room.val ⦄ := by
  unfold send_len lift
  have := credit.hBounds; have := max_pkt.hBounds
  have := pending.hBounds; have := room.hBounds
  have hw : 2 ^ System.Platform.numBits ≤ 2 ^ 64 := by
    rcases System.Platform.numBits_eq with h | h <;> simp [h]
  simp only [UScalarTy.Usize_numBits_eq, UScalarTy.U32_numBits_eq] at *
  have hp : pending.val % 2 ^ 64 = pending.val := Nat.mod_eq_of_lt (by omega)
  have hr : room.val % 2 ^ 64 = room.val := Nat.mod_eq_of_lt (by omega)
  have hc : credit.val % 2 ^ 64 = credit.val := Nat.mod_eq_of_lt (by omega)
  have hm : max_pkt.val % 2 ^ 64 = max_pkt.val := Nat.mod_eq_of_lt (by omega)
  have key : ∀ n : U32, pending.val < n.val → (UScalar.cast UScalarTy.U32 pending).val = pending.val := by
    intro n h; have := n.hBounds
    simp only [UScalar.cast_val_eq, UScalarTy.U32_numBits_eq] at *; exact Nat.mod_eq_of_lt (by omega)
  have keyr : ∀ n : U32, room.val < n.val → (UScalar.cast UScalarTy.U32 room).val = room.val := by
    intro n h; have := n.hBounds
    simp only [UScalar.cast_val_eq, UScalarTy.U32_numBits_eq] at *; exact Nat.mod_eq_of_lt (by omega)
  have ss : ∀ (n : U32), (if pending.val < n.val then ok (UScalar.cast UScalarTy.U32 pending) else ok n)
      = ok (if pending.val < n.val then UScalar.cast UScalarTy.U32 pending else n) := by
    intro n; split <;> rfl
  have fin : ∀ (n1 : U32) (v : Nat), n1.val = v →
      (if room.val < n1.val % 2 ^ 64 then ok (UScalar.cast UScalarTy.U32 room) else ok n1)
        ⦃ r => r.val = min v room.val ⦄ := by
    intro n1 v hv; have := n1.hBounds; simp only [UScalarTy.U32_numBits_eq] at this
    have h64 : n1.val % 2 ^ 64 = n1.val := Nat.mod_eq_of_lt (by omega)
    rw [h64]; split
    · simp only [WP.spec_ok, keyr n1 ‹_›]; omega
    · simp only [WP.spec_ok]; omega
  have mid : ∀ (n : U32), (if pending.val < n.val then UScalar.cast UScalarTy.U32 pending else n).val
      = min n.val pending.val := by
    intro n; split
    · rw [key n ‹_›]; omega
    · omega
  by_cases h1 : max_pkt.val < credit.val <;>
  simp only [UScalar.lt_equiv, h1, ↓reduceIte, bind_ok, UScalar.cast_val_eq,
    UScalarTy.U64_numBits_eq, hp, hr, hc, hm, ss] <;>
  apply fin <;> rw [mid] <;> omega

/-- `rx_fits` never panics and accepts a packet exactly when the bytes in flight after it, counted
from the last forward count advertised to the guest, fit the advertised buffer. -/
theorem rx_fits_spec (rx adv len buf : U32) :
    rx_fits rx adv len buf ⦃ b =>
      (b ↔ dist ((rx.val + len.val) % 4294967296) adv.val ≤ buf.val) ⦄ := by
  unfold rx_fits in_flight lift
  have := adv.hBounds
  simp [dist, UScalar.size_def, UScalar.le_equiv] at *
  omega

/-- Sending `n` bytes within the credit adds exactly `n` to what is in flight, and when anything
is sent the total stays within the peer's buffer: the host never overruns the guest. -/
theorem send_keeps_credit (buf fwd tx n : Nat) (hfwd : fwd < 4294967296)
    (htx : tx < 4294967296) (hn : n ≤ buf - dist tx fwd) (hbuf : buf < 4294967296) :
    dist ((tx + n) % 4294967296) fwd = dist tx fwd + n ∧ (0 < n → dist tx fwd + n ≤ buf) := by
  simp only [dist] at *; omega

/-- `forwarded` never panics, holds back exactly the bytes still queued (at most the ones in
flight), and never moves the forward count backwards or past the receive count. -/
theorem forwarded_spec (rx fwd : U32) (backlog : U64) :
    forwarded rx fwd backlog ⦃ r =>
      dist rx.val r.val = min backlog.val (dist rx.val fwd.val) ∧
      dist r.val fwd.val + dist rx.val r.val = dist rx.val fwd.val ⦄ := by
  unfold forwarded in_flight lift
  have := rx.hBounds; have := fwd.hBounds
  simp only [UScalarTy.U32_numBits_eq] at *
  simp only [bind_ok, UScalar.lt_equiv, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq,
    core.num.U32.wrapping_sub_val_eq]
  split <;> simp [dist, UScalar.cast_val_eq, UScalar.size_def] at * <;> omega
