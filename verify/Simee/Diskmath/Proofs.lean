/-
Proofs about `crates/emu-diskmath`, a virtual disk's range arithmetic (docs/verification.md).
`Simee/Diskmath/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the Rust `emu-vmm`'s `disk`
and `virtio::blk` run.

Each theorem says the function returns (no panic, overflow or division by zero) and what its
result means. The guest picks every sector, length and flag, so no theorem assumes anything of
them.
-/
import Aeneas
import Simee.Diskmath.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.diskmath

/-! ## The disk's bounds check -/

/-- `Disk::check`: a range is accepted exactly when all of it lies inside the disk. -/
theorem range_end_spec (offset len size : U64) :
    range_end offset len size ⦃ r =>
      match r with
      | some e => e.val = offset.val + len.val ∧ offset.val + len.val ≤ size.val
      | none => size.val < offset.val + len.val ⦄ := by
  unfold range_end
  step*

/-- A request's byte offset, or `None` when `sector * 512` does not fit in 64 bits. -/
theorem sector_offset_spec (sector : U64) :
    sector_offset sector ⦃ r =>
      match r with
      | some o => o.val = sector.val * 512
      | none => U64.max < sector.val * 512 ⦄ := by
  unfold sector_offset
  have h := U64.checked_mul_bv_spec sector SECTOR
  simp only [SECTOR] at *
  split at h <;> simp_all

/-! ## DISCARD and WRITE_ZEROES segments -/

/-- A segment is accepted exactly when its flags are allowed, it is no longer than the device
advertised, and its sectors lie inside the disk (and their bytes fit in 64 bits). What it returns
is then exactly those sectors' bytes, so `zero_range` touches nothing outside the disk. -/
theorem dwz_segment_spec (sector : U64) (num flags allowed_flags max_sectors : U32)
    (capacity_sectors : U64) :
    dwz_segment sector num flags allowed_flags max_sectors capacity_sectors ⦃ r =>
      match r with
      | .Ok (off, len) =>
        (flags &&& ~~~allowed_flags).val = 0 ∧
        num.val ≤ max_sectors.val ∧ sector.val + num.val ≤ capacity_sectors.val ∧
        off.val = sector.val * 512 ∧ len.val = num.val * 512 ∧
        off.val + len.val ≤ capacity_sectors.val * 512
      | .Err .Unsupp => (flags &&& ~~~allowed_flags).val ≠ 0
      | .Err .IoErr =>
        (flags &&& ~~~allowed_flags).val = 0 ∧
        ¬ (num.val ≤ max_sectors.val ∧ sector.val + num.val ≤ capacity_sectors.val ∧
           (sector.val + num.val) * 512 ≤ U64.max) ⦄ := by
  have hn : num.val % 18446744073709551616 = num.val := Nat.mod_eq_of_lt (by scalar_tac)
  unfold dwz_segment
  step*
  all_goals simp_all [SECTOR, UScalar.cast_val_eq]
  all_goals (try intros)
  all_goals scalar_tac

/-! ## Chunks -/

/-- `piece` names the part of `[a, e)` inside the chunk holding `a`: the chunk is aligned and
holds `a`, the slice `[start, start + len)` lies inside it, it is not empty, it ends no later than
the range, and it is as long as it can be. So `chunk[start..start + len]` never panics. -/
theorem piece_spec (a e chunk : U64) :
    piece a e chunk ⦃ r =>
      match r with
      | none => chunk.val = 0 ∨ e.val ≤ a.val
      | some p =>
        p.chunk.val % chunk.val = 0 ∧ p.chunk.val + p.start.val = a.val ∧
        p.start.val < chunk.val ∧ 0 < p.len.val ∧ p.start.val + p.len.val ≤ chunk.val ∧
        a.val + p.len.val ≤ e.val ∧
        p.len.val = min (chunk.val - p.start.val) (e.val - a.val) ⦄ := by
  unfold piece
  split
  · simp_all
  · split
    · simp_all
    · have hc : 0 < chunk.val := by scalar_tac
      have hlt : a.val % chunk.val < chunk.val := Nat.mod_lt _ hc
      have hle : a.val % chunk.val ≤ a.val := Nat.mod_le _ _
      have hdiv : a.val - a.val % chunk.val = chunk.val * (a.val / chunk.val) := by
        have := Nat.div_add_mod a.val chunk.val; omega
      have hal : (a.val - a.val % chunk.val) % chunk.val = 0 := by
        rw [hdiv]; exact Nat.mul_mod_right _ _
      step*
      split <;> step* <;> simp_all <;> omega

/-- The loops in `disk.rs` that copy or zero a range chunk by chunk: take the piece at `a`, move
`a` on by its length, repeat until `piece` says the range is done. `fuel` only makes the
definition structural. Returns the bytes covered. -/
def cover (chunk : U64) : Nat → U64 → U64 → Result Nat
  | 0, _, _ => ok 0
  | fuel + 1, a, e => do
    let r ← piece a e chunk
    match r with
    | none => ok 0
    | some p => do
      let a' ← a + p.len
      let rest ← cover chunk fuel a' e
      ok (p.len.val + rest)

/-- The chunk loops cover exactly `[a, e)`, never overflow, and finish within `e - a` rounds
(each piece is at least one byte), whatever range the guest asked for. -/
theorem cover_spec (chunk : U64) (hc : 0 < chunk.val) (fuel : Nat) (a e : U64)
    (h : a.val ≤ e.val) (hf : e.val - a.val ≤ fuel) :
    cover chunk fuel a e ⦃ n => n = e.val - a.val ⦄ := by
  induction fuel generalizing a with
  | zero => simp [cover]; omega
  | succ fuel ih =>
    unfold cover
    step with piece_spec as ⟨ r, hr ⟩
    split
    · simp_all; omega
    · rename_i p
      obtain ⟨ _, _, _, hpos, _, hend, _ ⟩ := hr
      step as ⟨ a', ha' ⟩
      step with ih as ⟨ rest, hrest ⟩
      · simp_all; omega


/-! ## Holes -/

/-- No whole block of `b` bytes fits in `[o, e)` when the rounded-up start is not below the
rounded-down end. -/
theorem no_block_fits (o e b first : Nat) (hb : 0 < b)
    (hfirst : first = if o % b = 0 then o else o + (b - o % b))
    (hfirst_ge : e - e % b ≤ first) (k : Nat) (hk1 : o ≤ k * b) (hk2 : k * b + b ≤ e) : False := by
  have ho := Nat.div_add_mod o b
  have he := Nat.div_add_mod e b
  have hlt := Nat.mod_lt o hb
  -- the rounded-down end holds the block: k + 1 ≤ e / b
  have hke : k + 1 ≤ e / b := (Nat.le_div_iff_mul_le hb).2 (by rw [Nat.add_mul]; omega)
  have hlast : (k + 1) * b ≤ b * (e / b) := by rw [Nat.mul_comm b]; exact Nat.mul_le_mul_right _ hke
  split at hfirst
  · rw [Nat.add_mul] at hlast; omega
  · -- the rounded-up start is (o / b + 1) * b, at most k * b
    have hqk : o / b < k := by
      by_contra hc
      have : k * b ≤ (o / b) * b := Nat.mul_le_mul_right _ (by omega)
      rw [Nat.mul_comm (o / b)] at this
      omega
    have : (o / b + 1) * b ≤ k * b := Nat.mul_le_mul_right _ hqk
    rw [Nat.add_mul, Nat.mul_comm (o / b)] at this
    rw [Nat.add_mul] at hlast
    omega

/-- The bounds a hole is punched between: block-aligned, inside the range, and leaving less than
a block at each edge; `None` only when no whole block fits. So `zero_file` never frees a byte
outside the range and punches every whole block in it. -/
theorem aligned_interior_spec (offset e block : U64) :
    aligned_interior offset e block ⦃ r =>
      match r with
      | some (first, last) =>
        offset.val ≤ first.val ∧ first.val < last.val ∧ last.val ≤ e.val ∧
        first.val % block.val = 0 ∧ last.val % block.val = 0 ∧
        first.val - offset.val < block.val ∧ e.val - last.val < block.val
      | none =>
        block.val = 0 ∨ ∀ k, offset.val ≤ k * block.val → k * block.val + block.val ≤ e.val → False ⦄ := by
  unfold aligned_interior
  split
  · simp_all
  · split
    · simp only [WP.spec_ok]
      right; intro k h1 h2; scalar_tac
    · have hb : 0 < block.val := by scalar_tac
      have hE1 := Nat.mod_lt e.val hb
      have hE2 : (e.val - e.val % block.val) % block.val = 0 := by
        have := Nat.div_add_mod e.val block.val
        rw [show e.val - e.val % block.val = block.val * (e.val / block.val) by omega]
        exact Nat.mul_mod_right _ _
      have hO1 := Nat.mod_lt offset.val hb
      have hO2 : (offset.val + (block.val - offset.val % block.val)) % block.val = 0 := by
        have := Nat.div_add_mod offset.val block.val
        rw [show offset.val + (block.val - offset.val % block.val) = block.val * (offset.val / block.val + 1) by
          rw [Nat.mul_add]; omega]
        exact Nat.mul_mod_right _ _
      have hle := Nat.mod_le e.val block.val
      step*
      all_goals simp_all
      all_goals first
        | omega
        | (right; intro k h1; apply Nat.lt_of_not_le; intro h2
           exact no_block_fits offset.val e.val block.val
             (if offset.val % block.val = 0 then offset.val else offset.val + (block.val - offset.val % block.val))
             hb rfl (by split <;> scalar_tac) k h1 h2)
end simee.diskmath
