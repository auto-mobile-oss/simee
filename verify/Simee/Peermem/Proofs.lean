/-
Proofs about `crates/emu-peermem`, what a vhost-user or vfio-user peer may say about memory
(docs/verification.md). `Simee/Peermem/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `emu-vmm`'s `virtio::blob_window` runs. Nothing calls the functions for such a peer now.

The peer writes every value these functions read (region addresses, sizes and fd offsets, ring
addresses and sizes, access offsets and counts), so no theorem assumes anything of them.
-/
import Aeneas
import Simee.Peermem.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.peermem

/-- `u64::MAX` as the model spells it. -/
theorem u64_max : core.num.U64.MAX = 18446744073709551615#u64 := by rfl

/-- `region_ok` never panics, and accepts exactly the non-empty regions whose guest and frontend
ranges both end at or below `u64::MAX`. -/
theorem region_ok_spec (gpa size uaddr : U64) :
    region_ok gpa size uaddr ⦃ r => r = true ↔
      (0 < size.val ∧ gpa.val + size.val ≤ 2 ^ 64 - 1 ∧ uaddr.val + size.val ≤ 2 ^ 64 - 1) ⦄ := by
  unfold region_ok
  rw [u64_max]
  step*
  simp_all
  scalar_tac

/-- `translate` never panics or overflows. It returns a guest address exactly when the whole
`len`-byte range at `uaddr` lies in the region and its guest range ends at or below `u64::MAX`;
the address is where the range starts. So a ring is translated whole or not at all, and its guest
range never wraps. -/
theorem translate_spec (r_gpa r_size r_uaddr uaddr len : U64) :
    translate r_gpa r_size r_uaddr uaddr len ⦃ r => match r with
      | some g => r_uaddr.val ≤ uaddr.val ∧ uaddr.val + len.val ≤ r_uaddr.val + r_size.val ∧
          g.val = r_gpa.val + (uaddr.val - r_uaddr.val) ∧ g.val + len.val ≤ 2 ^ 64 - 1
      | none => ¬(r_uaddr.val ≤ uaddr.val ∧ uaddr.val + len.val ≤ r_uaddr.val + r_size.val ∧
          r_gpa.val + (uaddr.val - r_uaddr.val) + len.val ≤ 2 ^ 64 - 1) ⦄ := by
  unfold translate
  rw [u64_max]
  step*
  scalar_tac

/-- `ring_lens` never panics or overflows: the split ring's sizes for `num` entries. -/
theorem ring_lens_spec (num : U16) :
    ring_lens num ⦃ r => r.desc.val = 16 * num.val ∧ r.avail.val = 6 + 2 * num.val ∧
      r.used.val = 6 + 8 * num.val ⦄ := by
  unfold ring_lens lift
  step*

/-- `fits_file` never panics, and holds exactly when `offset + len` is within `bound`. -/
@[step]
theorem fits_file_spec (offset len bound : U64) :
    fits_file offset len bound ⦃ r => r = true ↔ offset.val + len.val ≤ bound.val ⦄ := by
  unfold fits_file
  step*

/-- `access` never panics, and holds exactly when the access lies within the region. -/
theorem access_spec (offset count size : U64) :
    access offset count size ⦃ r => r = true ↔ offset.val + count.val ≤ size.val ⦄ := by
  unfold access
  step*

/-- `covered` never panics, and holds exactly when the region lies inside the span, at the same
guest-to-file offset. -/
theorem covered_spec (g n o gpa size offset : U64) :
    covered g n o gpa size offset ⦃ r => r = true ↔
      (g.val ≤ gpa.val ∧ o.val ≤ offset.val ∧ gpa.val + size.val ≤ g.val + n.val ∧
        offset.val - o.val = gpa.val - g.val) ⦄ := by
  unfold covered
  step*

/-- `round_up` never panics or overflows: the least multiple of `page` at or above `x`, or `None`
exactly when `page` is 0 or that multiple passes `u64::MAX`. -/
theorem round_up_spec (x page : U64) :
    round_up x page ⦃ r => match r with
      | some y => 0 < page.val ∧ y.val % page.val = 0 ∧ x.val ≤ y.val ∧ y.val < x.val + page.val
      | none => page.val = 0 ∨ 2 ^ 64 - 1 < x.val + (page.val - x.val % page.val) % page.val ⦄ := by
  unfold round_up
  rw [u64_max]
  step*
  · refine ⟨?_, ?_, ?_, ?_⟩ <;> scalar_tac
  · right
    have hpos : 0 < page.val := by scalar_tac
    have hr : x.val % page.val < page.val := Nat.mod_lt _ hpos
    rw [Nat.mod_eq_of_lt (by scalar_tac)]
    scalar_tac
  · have hpos : 0 < page.val := by scalar_tac
    have hr : x.val % page.val < page.val := Nat.mod_lt _ hpos
    have hd := Nat.div_add_mod x.val page.val
    have heq : i1.val = page.val * (x.val / page.val + 1) := by
      rw [Nat.mul_add, Nat.mul_one]
      generalize page.val * (x.val / page.val) = P at hd ⊢
      scalar_tac
    refine ⟨hpos, ?_, ?_, ?_⟩
    · rw [heq]; exact Nat.mul_mod_right _ _
    · scalar_tac
    · scalar_tac

end simee.peermem
