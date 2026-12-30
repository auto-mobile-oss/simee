/-
Proofs about `crates/emu-guestclock`, the guest clock's schedule (docs/verification.md).
`Simee/Guestclock/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it
and fails when the committed copy is stale, so these theorems are about the code `emu-proto`'s
`GuestTime` runs for every reading, release and deadline.

Host and guest times are 64-bit counter values; no theorem assumes anything of them except where
it says the guest's counter does not wrap.
-/
import Aeneas
import Simee.Guestclock.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.guestclock

/-- Guest ticks a running schedule has added `e` host ticks after its anchor. -/
def ran (q g e : Nat) : Nat := e / q * g + min (e % q) g

/-- A running schedule never takes guest time back as host time moves on: within a quantum it
runs or holds, and a quantum's end is no earlier than its run. -/
theorem ran_mono (q g e1 e2 : Nat) (h : e1 ≤ e2) : ran q g e1 ≤ ran q g e2 := by
  unfold ran
  have hk : e1 / q ≤ e2 / q := Nat.div_le_div_right h
  rcases Nat.eq_or_lt_of_le hk with hk | hk
  · have h1 := Nat.div_add_mod e1 q
    have h2 := Nat.div_add_mod e2 q
    rw [hk] at h1 ⊢
    generalize q * (e2 / q) = P at h1 h2
    generalize e2 / q * g = A
    omega
  · have hm : (e1 / q + 1) * g ≤ e2 / q * g := Nat.mul_le_mul_right _ hk
    rw [Nat.succ_mul] at hm
    generalize e2 / q * g = A at hm ⊢
    generalize e1 / q * g = B at hm ⊢
    omega

/-- Binding a choice between two plain values is the choice of value. -/
theorem bind_ite_ok {α β : Type} (c : Prop) [Decidable c] (a b : α) (f : α → Result β) :
    (do let x ← (if c then ok a else ok b); f x) = f (if c then a else b) := by
  split <;> simp

/-- `saturating_sub` is `Nat` subtraction. -/
theorem saturating_sub_val (x y : U64) :
    (core.num.U64.saturating_sub x y).val = x.val - y.val := by
  have := x.hBounds
  simp only [core.num.U64.saturating_sub, UScalar.saturating_sub]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp [UScalarTy.U64_numBits_eq] at *
  omega

/-- `at_least_one` is `max x 1`. -/
@[step]
theorem at_least_one_spec (x : U64) : at_least_one x ⦃ r => r.val = max x.val 1 ⦄ := by
  unfold at_least_one; split <;> simp_all; scalar_tac

/-- The quantum in use is at least 1. -/
@[step]
theorem q_spec (s : Schedule) : s.q ⦃ r => r.val = max s.quantum.val 1 ⦄ := by
  unfold Schedule.q; step*

/-- The guest quantum in use is at least 1. -/
@[step]
theorem gq_spec (s : Schedule) : s.gq ⦃ r => r.val = max s.guest_quantum.val 1 ⦄ := by
  unfold Schedule.gq; step*

/-- `position` never panics: whole quanta and ticks into the current one since the anchor
(none before it). -/
@[step]
theorem position_spec (s : Schedule) (host : U64) :
    s.position host ⦃ p => p.1.val = (host.val - s.anchor_host.val) / max s.quantum.val 1 ∧
      p.2.val = (host.val - s.anchor_host.val) % max s.quantum.val 1 ⦄ := by
  unfold Schedule.position lift
  step*
  simp_all [saturating_sub_val]

/-- `guest_at` never panics: the anchor while frozen, else the anchor plus what the schedule ran,
modulo 2^64 as the guest's counter wraps. -/
@[step]
theorem guest_at_spec (s : Schedule) (host : U64) :
    s.guest_at host ⦃ r => r.val = if s.frozen then s.anchor_guest.val else
      (s.anchor_guest.val + ran (max s.quantum.val 1) (max s.guest_quantum.val 1)
        (host.val - s.anchor_host.val)) % 2 ^ 64 ⦄ := by
  unfold Schedule.guest_at lift
  split
  · simp_all
  · step*
    simp only [bind_ite_ok, WP.spec_ok, core.num.U64.wrapping_add_val_eq,
      core.num.U64.wrapping_mul_val_eq, UScalar.lt_equiv]
    simp only [UScalar.size_def, UScalarTy.U64_numBits_eq] at *
    unfold ran
    rw [← k_post, ← k_post1, ← gq_post]
    generalize k.val * gq.val = P
    split <;> simp_all <;> omega

/-- Guest time never goes backwards: a later host time reads no earlier guest time, short of
the guest's 64-bit counter wrapping. -/
theorem guest_at_mono (s : Schedule) (h1 h2 r1 r2 : U64)
    (e1 : s.guest_at h1 = ok r1) (e2 : s.guest_at h2 = ok r2) (hle : h1.val ≤ h2.val)
    (hnw : s.anchor_guest.val + ran (max s.quantum.val 1) (max s.guest_quantum.val 1)
      (h2.val - s.anchor_host.val) < 2 ^ 64) :
    r1.val ≤ r2.val := by
  have p1 := guest_at_spec s h1
  have p2 := guest_at_spec s h2
  rw [e1, WP.spec_ok] at p1
  rw [e2, WP.spec_ok] at p2
  have hm := ran_mono (max s.quantum.val 1) (max s.guest_quantum.val 1)
    (h1.val - s.anchor_host.val) (h2.val - s.anchor_host.val) (by omega)
  split at p1 <;> simp_all
  generalize ran (max (↑s.quantum) 1) (max (↑s.guest_quantum) 1) (↑h1 - ↑s.anchor_host) = A at *
  generalize ran (max (↑s.quantum) 1) (max (↑s.guest_quantum) 1) (↑h2 - ↑s.anchor_host) = B at *
  omega

/-- `guest_quantum` never panics or overflows: `quantum * rate`, at least 1, at most
`u64::MAX`. -/
theorem guest_quantum_spec (q ppm : U64) :
    guest_quantum q ppm ⦃ r => r.val = max 1 (min (q.val * ppm.val / 1000000) (2 ^ 64 - 1)) ⦄ := by
  unfold guest_quantum lift PPM
  have := q.hBounds; have := ppm.hBounds
  simp only [UScalarTy.U64_numBits_eq] at *
  have hm : q.val * ppm.val < 2 ^ 128 := by
    have := Nat.mul_lt_mul'' (a := q.val) (b := ppm.val) (c := 2^64) (d := 2^64) (by omega) (by omega)
    simpa using this
  have c128 : ∀ x : U64, (UScalar.cast UScalarTy.U128 x).val = x.val := by
    intro x; have := x.hBounds
    simp only [UScalar.cast_val_eq, UScalarTy.U128_numBits_eq, UScalarTy.U64_numBits_eq] at *
    exact Nat.mod_eq_of_lt (by omega)
  have hmx : (UScalar.cast UScalarTy.U128 core.num.U64.MAX).val = 2 ^ 64 - 1 := by
    rw [c128]; rfl
  have hp : (1000000#u64).val = 1000000 := rfl
  step*
  all_goals simp only [c128, hp] at i2_post gq_post
  · rename_i hz
    have : gq.val = 0 := by rw [hz]; rfl
    have h1 : (1#u64).val = 1 := rfl
    rw [h1]; generalize q.val * ppm.val = P at *; omega
  · rename_i _ hgt
    have : gq.val > 2 ^ 64 - 1 := by rw [← hmx]; exact hgt
    have hm : core.num.U64.MAX.val = 2 ^ 64 - 1 := by rfl
    rw [hm]; generalize q.val * ppm.val = P at *; omega
  · rename_i hnz hle
    have h0 : gq.val ≠ 0 := fun e => hnz (UScalar.eq_of_val_eq (by rw [e]; rfl))
    have h1 : gq.val ≤ 2 ^ 64 - 1 := by
      have hm' : core.num.U64.MAX.val = 2 ^ 64 - 1 := by rfl
      have := (UScalar.le_equiv gq _).mp (not_lt.mp hle); rw [c128] at this; omega
    simp only [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
    rw [Nat.mod_eq_of_lt (by omega)]
    generalize q.val * ppm.val = P at *; omega

/-- A new schedule starts at the later of what the old one reached and what the guest read:
no freeze, rate change or step moves the counter back. -/
theorem reanchor_spec (now floor : U64) :
    reanchor now floor ⦃ r => r.val = max now.val floor.val ⦄ := by
  unfold reanchor; split <;> simp_all; scalar_tac

/-- On release the counter reads exactly the schedule's time. -/
theorem release_offset_spec (host now : U64) :
    release_offset host now ⦃ off => (core.num.U64.wrapping_sub host off) = now ⦄ := by
  unfold release_offset
  simp only [WP.spec_ok]
  apply UScalar.eq_of_val_eq
  have := now.hBounds; have := host.hBounds
  simp [UScalar.size_def] at *
  omega

/-- `saturating_add` stops at `u64::MAX`. -/
theorem saturating_add_val (x y : U64) :
    (core.num.U64.saturating_add x y).val = min (x.val + y.val) (2 ^ 64 - 1) := by
  have := x.hBounds; have := y.hBounds
  have hmax : UScalar.max UScalarTy.U64 = 2 ^ 64 - 1 := by
    simp [U64.max, U64.numBits_def]
  simp only [core.num.U64.saturating_add, UScalar.saturating_add, hmax]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp only [UScalarTy.U64_numBits_eq] at *
  omega

/-- `saturating_mul` never panics and stops at `u64::MAX`. -/
@[step]
theorem saturating_mul_spec (a b : U64) :
    saturating_mul a b ⦃ r => r.val = min (a.val * b.val) (2 ^ 64 - 1) ⦄ := by
  unfold saturating_mul lift
  have := U64.checked_mul_bv_spec a b
  rw [bind_ok]
  have hm : U64.max = 2 ^ 64 - 1 := by simp [U64.max, U64.numBits_def]
  have hr : U64.rMax = 2 ^ 64 - 1 := by rfl
  split <;> simp_all; omega

/-- `at_least` is the later of the two. -/
@[step]
theorem at_least_spec (t host : U64) : at_least t host ⦃ r => r.val = max t.val host.val ⦄ := by
  unfold at_least; split <;> simp_all; scalar_tac

/-- `next_step`: a slow rate's hold starts after its run, anything else changes at the
quantum's end. -/
@[step]
theorem next_step_spec (q gq within : U64) :
    next_step q gq within ⦃ r => r.val = if gq.val < q.val ∧ within.val < gq.val then gq.val else q.val ⦄ := by
  unfold next_step; split <;> split <;> simp_all

/-- `next_change` never panics, is `None` only when frozen or at real time, and is never before
`host`. -/
theorem next_change_spec (s : Schedule) (host : U64) (real : Bool) :
    s.next_change host real ⦃ r => match r with
      | none => s.frozen ∨ real
      | some t => host.val ≤ t.val ⦄ := by
  unfold Schedule.next_change lift
  split
  · simp_all
  · split
    · simp_all
    · step*
      rw [i3_post]; omega

/-- `host_ticks_reaching` never panics or overflows, whatever guest time it is asked for. -/
@[step]
theorem host_ticks_reaching_spec (m q gq : U64) :
    host_ticks_reaching m q gq ⦃ _ => True ⦄ := by
  unfold host_ticks_reaching lift
  step*

/-- `host_reaching` never panics, is `None` only while frozen, and is never before `host`. -/
theorem host_reaching_spec (s : Schedule) (guest host : U64) :
    s.host_reaching guest host ⦃ r => match r with
      | none => s.frozen
      | some t => host.val ≤ t.val ⦄ := by
  unfold Schedule.host_reaching lift
  step*
  rw [i4_post]; omega

end simee.guestclock
