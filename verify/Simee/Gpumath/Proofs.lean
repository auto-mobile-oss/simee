/-
Proofs about `crates/emu-gpumath`, virtio-gpu's scanout geometry (docs/verification.md).
`Simee/Gpumath/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-vmm`'s
`virtio::gpu` runs.

The guest picks the width, height and stride, so no theorem assumes anything of them.
-/
import Aeneas
import Simee.Gpumath.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.gpumath

/-- Binding a choice between two plain values is the choice of value. -/
theorem bind_ite_ok {α β : Type} (c : Prop) [Decidable c] (a b : α) (f : α → Result β) :
    (do let x ← (if c then ok a else ok b); f x) = f (if c then a else b) := by
  split <;> simp

/-- `MAX_SCANOUT_BYTES` is 1 GiB. -/
@[step]
theorem max_scanout_bytes_spec : MAX_SCANOUT_BYTES ⦃ r => r.val = 1073741824 ⦄ := by
  unfold MAX_SCANOUT_BYTES MAX_SIDE BYTES_PER_PIXEL lift
  step*

/-- The stride a scanout uses: the guest's, or the packed row when it gives 0. -/
def eff_stride (w s : Nat) : Nat := if s = 0 then w * 4 else s

/-- `scanout_layout` never panics or overflows. It accepts a scanout exactly when both sides are
at most 16384 pixels, its stride (the packed row for 0) holds a whole row and fits `u32`, and the
buffer is at most 1 GiB; then it returns that stride and exactly `stride * height` bytes. -/
theorem scanout_layout_spec (w h s : U32) :
    scanout_layout w h s ⦃ r => match r with
      | some l => l.stride.val = eff_stride w.val s.val ∧ l.len.val = l.stride.val * h.val ∧
          w.val * 4 ≤ l.stride.val ∧ w.val ≤ 16384 ∧ h.val ≤ 16384 ∧ l.len.val ≤ 1073741824
      | none => ¬(w.val ≤ 16384 ∧ h.val ≤ 16384 ∧ w.val * 4 ≤ eff_stride w.val s.val ∧
          eff_stride w.val s.val < 4294967296 ∧ eff_stride w.val s.val * h.val ≤ 1073741824) ⦄ := by
  unfold scanout_layout MAX_SIDE BYTES_PER_PIXEL lift
  have hs := s.hBounds; have hw := w.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hs hw
  step*
  simp only [bind_ite_ok]
  have hrow : row.val = w.val * 4 := by simp_all [UScalar.cast_val_eq]; omega
  generalize hst : (if s = 0#u32 then row else UScalar.cast UScalarTy.U64 s) = st
  have hstv : st.val = eff_stride w.val s.val := by
    subst hst; unfold eff_stride
    by_cases h0 : s = 0#u32
    · simp [h0, hrow]
    · have : s.val ≠ 0 := fun e => h0 (UScalar.eq_of_val_eq (by rw [e]; rfl))
      simp [h0, this, UScalar.cast_val_eq]; omega
  clear hst
  have hh := h.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hh
  have hc64 : ∀ x : U32, (UScalar.cast UScalarTy.U64 x).val = x.val := by
    intro x; have := x.hBounds
    simp only [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq, UScalarTy.U32_numBits_eq] at *
    exact Nat.mod_eq_of_lt (by omega)
  have hmaxv : (UScalar.cast UScalarTy.U64 core.num.U32.MAX).val = 4294967295 := by
    rw [hc64]; rfl
  have hw' : w.val ≤ 16384 := by scalar_tac
  have hh' : h.val ≤ 16384 := by scalar_tac
  by_cases c1 : st.val < w.val * 4
  · have : st < row := by scalar_tac
    simp only [this, ↓reduceIte, WP.spec_ok]
    rw [← hstv] at *; omega
  · have : ¬ st < row := by scalar_tac
    simp only [this, ↓reduceIte]
    by_cases c2 : 4294967295 < st.val
    · have : st > UScalar.cast UScalarTy.U64 core.num.U32.MAX := by scalar_tac
      simp only [this, ↓reduceIte, WP.spec_ok]
      rw [← hstv] at *; omega
    · have : ¬ st > UScalar.cast UScalarTy.U64 core.num.U32.MAX := by scalar_tac
      simp only [this, ↓reduceIte]
      have hm : st.val * h.val ≤ 4294967295 * 16384 := Nat.mul_le_mul (by omega) hh'
      step*

/-- Every row the renderer writes into the buffer, `width * 4` bytes at `y * stride`, ends inside
its `stride * height` bytes. -/
theorem rows_fit (w h stride len y : Nat) (hs : w * 4 ≤ stride) (hl : len = stride * h)
    (hy : y < h) : y * stride + w * 4 ≤ len := by
  subst hl
  have : (y + 1) * stride ≤ h * stride := Nat.mul_le_mul_right _ hy
  rw [Nat.mul_comm stride h]; rw [Nat.succ_mul] at this; omega

end simee.gpumath
