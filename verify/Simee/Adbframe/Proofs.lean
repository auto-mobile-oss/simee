/-
Proofs about `crates/emu-adbframe`, adb's wire framing (docs/verification.md).
`Simee/Adbframe/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-proto`'s
`adb_wire` decoders run.

The device writes every byte these functions read, so no theorem assumes anything of them.
-/
import Aeneas
import Simee.Adbframe.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.adbframe

/-- `magic_ok` never panics, and holds exactly when the magic is the command's complement,
`2^32 - 1 - command`. -/
theorem magic_ok_spec (command magic : U32) :
    magic_ok command magic ⦃ r => r = true ↔ magic.val = 4294967295 - command.val ⦄ := by
  unfold magic_ok lift
  have hx : (command ^^^ 4294967295#u32).val = 4294967295 - command.val := by
    have hc : (4294967295#u32).bv = BitVec.allOnes 32 := by decide
    have h1 : (command ^^^ 4294967295#u32).bv = ~~~command.bv := by
      rw [UScalar.bv_xor, hc]
      exact BitVec.xor_allOnes
    have h2 := congrArg BitVec.toNat h1
    rw [BitVec.toNat_not, UScalar.bv_toNat, UScalar.bv_toNat] at h2
    simpa using h2
  step*

/-- `framed` never panics or overflows. It refuses exactly the lengths over `max`; otherwise the
frame is complete exactly when its header and payload are buffered, and then ends at
`header + len`, inside the buffer. -/
theorem framed_spec (buffered : U64) (header len max : U32) :
    framed buffered header len max ⦃ r => match r with
      | .Refused => max.val < len.val
      | .Partial => len.val ≤ max.val ∧ buffered.val < header.val + len.val
      | .Complete e => len.val ≤ max.val ∧ e.val = header.val + len.val ∧ e.val ≤ buffered.val ⦄ := by
  unfold framed lift
  split
  · simp only [WP.spec_ok]; scalar_tac
  · step*

/-- `sum_byte` never panics: the running sum plus the byte, modulo 2^32. -/
@[step]
theorem sum_byte_spec (sum : U32) (b : U8) :
    sum_byte sum b ⦃ r => r.val = (sum.val + b.val) % 2 ^ 32 ⦄ := by
  unfold sum_byte lift
  have := b.hBounds
  have hsz : U32.size = 4294967296 := by simp [U32.size_def, U32.numBits]
  step*
  simp_all [UScalar.cast_val_eq]

/-- `sum_byte` folded over a payload, as the decoder folds it. -/
def sum_bytes (s : U32) : List U8 → Result U32
  | [] => ok s
  | b :: bs => do let s' ← sum_byte s b; sum_bytes s' bs

/-- `checksum_fold`: folding `sum_byte` over any payload never fails and gives adb's checksum,
the sum of the payload's bytes modulo 2^32. -/
theorem checksum_fold (bs : List U8) (s : U32) :
    sum_bytes s bs ⦃ r => r.val = (s.val + (bs.map (·.val)).sum) % 2 ^ 32 ⦄ := by
  induction bs generalizing s with
  | nil => simp [sum_bytes]
  | cons b bs ih =>
    unfold sum_bytes
    step as ⟨s', hs'⟩
    have := ih s'
    apply WP.spec_mono this
    intro r hr
    rw [hr, hs']
    simp only [List.map_cons, List.sum_cons]
    omega

/-- `checksum_ok` never panics, and holds exactly when checking is off or the sums match. -/
theorem checksum_ok_spec (check : Bool) (want got : U32) :
    checksum_ok check want got ⦃ r => r = true ↔ (check = false ∨ want = got) ⦄ := by
  unfold checksum_ok
  split <;> simp_all

end simee.adbframe
