/-
Proofs about `crates/emu-ticks`, the x86 timers' arithmetic (docs/verification.md).
`Simee/Ticks/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-vmm`'s
`x86::hpet`, `x86::pit` and `x86::pm` run.

The guest sets every count, comparator and period, and time is any 64-bit number of nanoseconds, so
no theorem assumes anything of them but what it says. A theorem of the form `f x ⦃ r => P r ⦄` says
`f x` never panics, divides by zero or overflows, and `P` holds of what it returns.
-/
import Aeneas
import Simee.Ticks.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.ticks

/-! ## Time and ticks -/

theorem cast128 (x : U64) : (UScalar.cast UScalarTy.U128 x).val = x.val := by
  have := x.hBounds
  simp only [UScalar.cast_val_eq, UScalarTy.U128_numBits_eq, UScalarTy.U64_numBits_eq] at *
  exact Nat.mod_eq_of_lt (by omega)

theorem cast64 (x : U128) (h : x.val < 2 ^ 64) : (UScalar.cast UScalarTy.U64 x).val = x.val := by
  simp only [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
  exact Nat.mod_eq_of_lt h

theorem mul128 (a b : U64) : a.val * b.val < 2 ^ 128 := by
  have ha := a.hBounds
  have hb := b.hBounds
  simp only [UScalarTy.U64_numBits_eq] at ha hb
  have := Nat.mul_lt_mul'' ha hb
  simpa using this

theorem ns_val : NS.val = 10 ^ 9 := by unfold NS; rfl
theorem max_val : core.num.U64.MAX.val = 2 ^ 64 - 1 := rfl
theorem min_period_val : MIN_PERIOD_NS.val = 100000 := by unfold MIN_PERIOD_NS; rfl
theorem tick_val : HPET_TICK_NS.val = 10 := by unfold HPET_TICK_NS; rfl
theorem full_val : PIT_FULL.val = 65536 := by unfold PIT_FULL; rfl

@[step]
theorem add_spec (a b : U64) : add a b ⦃ r => r.val = min (a.val + b.val) (2 ^ 64 - 1) ⦄ := by
  have hm := max_val
  have hb := b.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hb
  unfold add
  step*

/-- The ticks that fit, or the last count there is. -/
@[step]
theorem ns_to_ticks_spec (ns hz : U64) :
    ns_to_ticks ns hz ⦃ r => r.val = min (ns.val * hz.val / 10 ^ 9) (2 ^ 64 - 1) ⦄ := by
  have hm := mul128 ns hz
  have hn := ns_val
  have hx := max_val
  unfold ns_to_ticks lift
  step*
  all_goals simp only [cast128, hn, hx, UScalar.lt_equiv, gt_iff_lt] at *

/-- Ticks never go backwards as time goes on, at any rate and after any uptime. -/
theorem ticks_monotone (a b hz x y : U64) (h : a.val ≤ b.val)
    (ha : ns_to_ticks a hz = ok x) (hb : ns_to_ticks b hz = ok y) : x.val ≤ y.val := by
  have sa := ns_to_ticks_spec a hz
  have sb := ns_to_ticks_spec b hz
  rw [ha, WP.spec_ok] at sa
  rw [hb, WP.spec_ok] at sb
  have := Nat.div_le_div_right (c := 10 ^ 9) (Nat.mul_le_mul_right hz.val h)
  omega

theorem div_up (n d : Nat) (h : 0 < d) :
    (n + d - 1) / d = if n % d = 0 then n / d else n / d + 1 := by
  have e := Nat.div_add_mod n d
  have l := Nat.mod_lt n h
  split
  · rename_i z
    rw [show n + d - 1 = d - 1 + d * (n / d) by omega, Nat.add_mul_div_left _ _ h,
      Nat.div_eq_of_lt (by omega)]
    omega
  · rw [show n + d - 1 = (n % d - 1) + d * (n / d + 1) by rw [Nat.mul_add]; omega,
      Nat.add_mul_div_left _ _ h, Nat.div_eq_of_lt (by omega)]
    omega

/-- The nanoseconds `ticks` of a `hz` counter take, rounded up, or the last there is. -/
def nsOf (ticks hz : Nat) : Nat :=
  if hz = 0 then 2 ^ 64 - 1 else min ((ticks * 10 ^ 9 + hz - 1) / hz) (2 ^ 64 - 1)

@[step]
theorem ticks_to_ns_spec (ticks hz : U64) :
    ticks_to_ns ticks hz ⦃ r => r.val = nsOf ticks.val hz.val ⦄ := by
  have hm := mul128 ticks NS
  rw [ns_val] at hm
  have hn := ns_val
  have hx := max_val
  unfold ticks_to_ns lift nsOf
  split
  · rename_i z
    simp [z, hx]
  · rename_i z
    have pos : 0 < hz.val := by scalar_tac
    have ht := ticks.hBounds
    simp only [UScalarTy.U64_numBits_eq] at ht
    rw [ite_eq_right (by omega), div_up _ _ pos]
    have hd : ticks.val * 10 ^ 9 / hz.val ≤ ticks.val * 10 ^ 9 := Nat.div_le_self _ _
    have c1 := cast128 ticks
    have c2 := cast128 hz
    have c3 := cast128 NS
    have c4 := cast128 core.num.U64.MAX
    rw [hn] at c3
    rw [hx] at c4
    generalize UScalar.cast UScalarTy.U128 ticks = T at *
    generalize UScalar.cast UScalarTy.U128 hz = H at *
    generalize UScalar.cast UScalarTy.U128 NS = N at *
    generalize UScalar.cast UScalarTy.U128 core.num.U64.MAX = M at *
    step as ⟨all, hall⟩
    step as ⟨whole, hwhole⟩
    step as ⟨rest, hrest⟩
    rw [c1, c3] at hall
    rw [hall, c2] at hwhole hrest
    generalize ticks.val * 10 ^ 9 / hz.val = Q at *
    generalize ticks.val * 10 ^ 9 % hz.val = R at *
    have fin : ∀ ns : U128, (if ns > M then ok core.num.U64.MAX else ok (UScalar.cast UScalarTy.U64 ns))
        ⦃ r => r.val = min ns.val (2 ^ 64 - 1) ⦄ := by
      intro ns
      split
      · rename_i h
        have h : M.val < ns.val := h
        rw [WP.spec_ok, hx]; omega
      · rename_i h
        have h : ¬ M.val < ns.val := h
        rw [WP.spec_ok, cast64 _ (by omega)]; omega
    split
    · rename_i h
      have h : rest.val = 0 := by rw [h]; rfl
      rw [ite_eq_left (by omega)]
      rw [← hwhole]
      simp only [Aeneas.Std.bind_ok]
      exact fin whole
    · rename_i h
      have h : rest.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
      rw [ite_eq_right (by omega)]
      step as ⟨ns, hns⟩
      rw [← hwhole, ← hns]
      exact fin ns

/-- Before the nanosecond `ticks_to_ns` names, fewer than `ticks` have passed; from it on, at least
`ticks` have. -/
theorem first_moment (ticks n hz : Nat) (h : 0 < hz) (ht : ticks < 2 ^ 64) :
    (n < nsOf ticks hz → min (n * hz / 10 ^ 9) (2 ^ 64 - 1) < ticks) ∧
    (nsOf ticks hz ≤ n → nsOf ticks hz < 2 ^ 64 - 1 → ticks ≤ min (n * hz / 10 ^ 9) (2 ^ 64 - 1)) := by
  unfold nsOf
  rw [ite_eq_right (by omega)]
  constructor
  · intro l
    have l : n + 1 ≤ (ticks * 10 ^ 9 + hz - 1) / hz := by omega
    have l := (Nat.le_div_iff_mul_le h).mp l
    rw [Nat.succ_mul] at l
    have l : n * hz < ticks * 10 ^ 9 := by omega
    have := (Nat.div_lt_iff_lt_mul (by omega : 0 < 10 ^ 9)).mpr l
    omega
  · intro l nl
    have l : (ticks * 10 ^ 9 + hz - 1) / hz < n + 1 := by omega
    have l := (Nat.div_lt_iff_lt_mul h).mp l
    rw [Nat.succ_mul] at l
    have l : ticks * 10 ^ 9 ≤ n * hz := by omega
    have := (Nat.le_div_iff_mul_le (by omega : 0 < 10 ^ 9)).mpr l
    omega

/-- The PM timer stays inside its 24 bits: the ticks so far, wrapped. -/
theorem pm_timer_spec (ns hz : U64) :
    pm_timer ns hz ⦃ r => r.val < 2 ^ 24 ∧
      r.val = min (ns.val * hz.val / 10 ^ 9) (2 ^ 64 - 1) % 2 ^ 24 ⦄ := by
  have e : PM_TIMER_COUNTS = ok 16777216#u64 := by unfold PM_TIMER_COUNTS; rfl
  unfold pm_timer
  rw [e]
  step*
  have : (UScalar.cast UScalarTy.U32 i2).val = i2.val := by
    simp only [UScalar.cast_val_eq, UScalarTy.U32_numBits_eq]
    exact Nat.mod_eq_of_lt (by omega)
  rw [this]
  omega

/-! ## The HPET -/

/-- Where a comparator's counter wraps. -/
def wrap (narrow : Bool) : Nat := if narrow then 2 ^ 32 else 2 ^ 64

@[step]
theorem hpet_width_spec (v : U64) (narrow : Bool) :
    hpet_width v narrow ⦃ r => r.val = v.val % wrap narrow ⦄ := by
  have hv := v.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hv
  unfold hpet_width wrap
  cases narrow
  · simp only [Bool.false_eq_true, ↓reduceIte, WP.spec_ok]; omega
  · simp only [↓reduceIte]
    step*

/-- Ticks on from `a` to `b` on a counter that wraps at `w`: the distance the guest sees. -/
def ahead (a b w : Nat) : Nat := (b + 2 ^ 64 - a) % 2 ^ 64 % w

theorem sub_val (a b : U64) : (core.num.U64.wrapping_sub b a).val = (b.val + 2 ^ 64 - a.val) % 2 ^ 64 := by
  have := a.hBounds
  have := b.hBounds
  simp [UScalar.size_def] at *
  omega

theorem add_val (a b : U64) : (core.num.U64.wrapping_add a b).val = (a.val + b.val) % 2 ^ 64 := by
  simp [UScalar.size_def]

/-- A comparator fires exactly when the counter stepped onto it since `from`. -/
@[step]
theorem hpet_passed_spec (cmp «from» count : U64) (narrow : Bool) :
    hpet_passed cmp «from» count narrow ⦃ r => (r = true ↔
      0 < ahead «from».val cmp.val (wrap narrow) ∧
      ahead «from».val cmp.val (wrap narrow) ≤ ahead «from».val count.val (wrap narrow)) ⦄ := by
  unfold hpet_passed lift ahead
  step*
  all_goals rename_i h
  all_goals simp only [sub_val] at *
  · have h : to_cmp ≠ 0#u64 := by simpa using h
    have h : to_cmp.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
    rw [decide_eq_true_eq, UScalar.le_equiv]
    omega
  · have h : to_cmp.val = 0 := by simpa using h
    simp only [Bool.false_eq_true, false_iff]
    omega

/-- A comparator that passed moves on by whole periods, to the first after the counter: at least a
tick ahead of it and at most a period. One without a period stays. -/
@[step]
theorem hpet_next_spec (cmp period count : U64) (narrow : Bool) :
    hpet_next cmp period count narrow ⦃ r =>
      (period.val % wrap narrow = 0 → r = cmp) ∧
      (0 < period.val % wrap narrow →
        1 ≤ ahead count.val r.val (wrap narrow) ∧
        ahead count.val r.val (wrap narrow) ≤ period.val % wrap narrow ∧
        period.val % wrap narrow ∣
          ahead cmp.val count.val (wrap narrow) + ahead count.val r.val (wrap narrow)) ⦄ := by
  have hc := count.hBounds
  have hp := period.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hc hp
  have pw : period.val % wrap narrow < wrap narrow := Nat.mod_lt _ (by unfold wrap; split <;> omega)
  unfold hpet_next lift
  step as ⟨p, hP⟩
  split
  · rename_i h
    have h : p.val = 0 := by rw [h]; rfl
    rw [WP.spec_ok]
    exact ⟨fun _ => rfl, fun _ => by omega⟩
  · rename_i h
    have h : p.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
    step as ⟨late, hlate⟩
    rw [sub_val] at hlate
    step as ⟨m, hm⟩
    have ml : m.val < p.val := by rw [hm]; exact Nat.mod_lt _ (by omega)
    step as ⟨a, ha⟩
    step as ⟨r, hr⟩
    rw [add_val] at hr
    refine ⟨fun _ => by omega, fun _ => ?_⟩
    have e : ahead count.val r.val (wrap narrow) = a.val := by
      unfold ahead
      cases narrow <;> simp only [wrap, Bool.false_eq_true, ↓reduceIte] at * <;> omega
    have l : ahead cmp.val count.val (wrap narrow) = late.val := by rw [hlate, ahead]
    rw [e, l, ← hP]
    refine ⟨by omega, by omega, late.val / p.val + 1, ?_⟩
    have d := Nat.div_add_mod late.val p.val
    rw [Nat.mul_add]
    omega

/-- Nanoseconds until the counter steps onto the comparator, a whole trip around from there. -/
def waitOf (ns ticks : Nat) (narrow : Bool) : Nat :=
  if ticks = 0 then (if narrow then 2 ^ 32 * 10 - ns % 10 else 2 ^ 64 - 1)
  else if (2 ^ 64 - 1) / 10 < ticks then 2 ^ 64 - 1
  else ticks * 10 - ns % 10

@[step]
theorem hpet_wait_spec (cmp count ns : U64) (narrow : Bool) :
    hpet_wait cmp count ns narrow ⦃ r =>
      r.val = waitOf ns.val (ahead count.val cmp.val (wrap narrow)) narrow ⦄ := by
  have hx := max_val
  have ht := tick_val
  unfold hpet_wait lift waitOf ahead
  step as ⟨ticks, hticks⟩
  rw [sub_val] at hticks
  rw [← hticks]
  step as ⟨i, hi⟩
  rw [ht] at hi
  split
  · rename_i h
    have h : ticks.val = 0 := by rw [h]; rfl
    rw [ite_eq_left h]
    cases narrow
    · simp [hx]
    · simp only [↓reduceIte]
      step as ⟨m, hm⟩
      step as ⟨r, hr⟩
      have h32 : (4294967296#u64).val = 2 ^ 32 := rfl
      rw [ht] at hm
      omega
  · rename_i h
    have h : ticks.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
    rw [ite_eq_right h]
    step as ⟨q, hq⟩
    have hq : q.val = (2 ^ 64 - 1) / 10 := by rw [hq, ht]; rfl
    split
    · rename_i h2
      have h2 : q.val < ticks.val := h2
      rw [ite_eq_left (by omega), WP.spec_ok, hx]
    · rename_i h2
      have h2 : ¬ q.val < ticks.val := h2
      rw [ite_eq_right (by omega)]
      step as ⟨m, hm⟩
      rw [ht] at hm
      step as ⟨r, hr⟩
      omega

/-- The counter reads `ticks` more after exactly that long, and not a nanosecond before. -/
theorem wait_reaches (ns ticks : Nat) (narrow : Bool) (h : 0 < ticks) (hs : ticks ≤ (2 ^ 64 - 1) / 10) :
    (ns + waitOf ns ticks narrow) / 10 = ns / 10 + ticks ∧
    (ns + waitOf ns ticks narrow - 1) / 10 < ns / 10 + ticks := by
  unfold waitOf
  rw [ite_eq_right (by omega), ite_eq_right (by omega)]
  omega

/-- The deadline is after now, or past the last nanosecond, so the thread that sleeps to it can't
spin; one for a period under `MIN_PERIOD_NS` is at least that far off; any other is exact. -/
theorem hpet_deadline_spec (now ns cmp count period : U64) (narrow : Bool) :
    hpet_deadline now ns cmp count period narrow ⦃ r =>
      (now.val < r.val ∨ r.val = 2 ^ 64 - 1) ∧
      (0 < period.val → period.val < 10000 → min (now.val + 100000) (2 ^ 64 - 1) ≤ r.val) ∧
      (period.val = 0 ∨ 10000 ≤ period.val → r.val =
        min (now.val + waitOf ns.val (ahead count.val cmp.val (wrap narrow)) narrow) (2 ^ 64 - 1)) ⦄ := by
  have hx := max_val
  have ht := tick_val
  have hm := min_period_val
  unfold hpet_deadline
  step as ⟨wait, hwait⟩
  rw [← hwait]
  have pos : 1 ≤ wait.val := by
    rw [hwait]; unfold waitOf; split <;> split <;> omega
  have hs : (if period != 0#u64 then do
        let i ← MIN_PERIOD_NS / HPET_TICK_NS
        if period < i then ok (decide (wait < MIN_PERIOD_NS)) else ok false
      else ok false) ⦃ (b : Bool) =>
        (b = true ↔ 0 < period.val ∧ period.val < 10000 ∧ wait.val < 100000) ⦄ := by
    split
    · rename_i h
      have h : period.val ≠ 0 := by simpa using h
      step as ⟨i, hi⟩
      rw [hm, ht] at hi
      split
      · rename_i h1
        have h1 : period.val < i.val := h1
        rw [WP.spec_ok, decide_eq_true_eq, UScalar.lt_equiv, hm]
        omega
      · rename_i h1
        have h1 : ¬ period.val < i.val := h1
        rw [WP.spec_ok]
        simp only [Bool.false_eq_true, false_iff]
        omega
    · rename_i h
      have h : period.val = 0 := by simpa using h
      rw [WP.spec_ok]
      simp only [Bool.false_eq_true, false_iff]
      omega
  refine WP.spec_bind hs ?_
  intro short hshort
  have hw : (if short then ok MIN_PERIOD_NS else ok wait) ⦃ (w : U64) => w.val =
      if 0 < period.val ∧ period.val < 10000 ∧ wait.val < 100000 then 100000 else wait.val ⦄ := by
    split
    · rename_i h
      rw [WP.spec_ok, ite_eq_left (hshort.mp h), hm]
    · rename_i h
      rw [WP.spec_ok, ite_eq_right (fun c => h (hshort.mpr c))]
  refine WP.spec_bind hw ?_
  intro w hw
  step as ⟨r, hr⟩
  split at hw <;> omega

/-! ## The PIT -/

theorem sat_sub_val (x y : U64) : (core.num.U64.saturating_sub x y).val = x.val - y.val := by
  have := x.hBounds; have := y.hBounds
  simp only [core.num.U64.saturating_sub, UScalar.saturating_sub]
  simp only [UScalar.val, BitVec.toNat_ofNat] at *
  simp only [UScalarTy.U64_numBits_eq] at *
  omega

/-- A written count counts as 1 to 65536. -/
theorem pit_reload_spec (count : U16) :
    pit_reload count ⦃ r => 1 ≤ r.val ∧ r.val ≤ 65536 ∧ r.val % 65536 = count.val ⦄ := by
  have hf := full_val
  unfold pit_reload
  split
  · rename_i h; simp [h, hf]
  · rename_i h
    have h : count.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
    have hb := count.hBounds
    simp only [UScalarTy.U16_numBits_eq] at hb
    have c : (UScalar.cast UScalarTy.U64 count).val = count.val := by
      simp only [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq]
      exact Nat.mod_eq_of_lt (by omega)
    rw [WP.spec_ok, c]
    omega

@[step]
theorem at_least_one_spec (reload : U64) : at_least_one reload ⦃ r => r.val = max 1 reload.val ⦄ := by
  unfold at_least_one
  split
  · rename_i h; simp [h]
  · rename_i h
    have h : reload.val ≠ 0 := fun e => h (UScalar.eq_of_val_eq (by rw [e]; rfl))
    rw [WP.spec_ok]
    omega

@[step]
theorem first_half_spec (reload : U64) : first_half reload ⦃ r => r.val = (reload.val + 1) / 2 ⦄ := by
  unfold first_half
  step*

/-- What a channel reads. Mode 0 counts down through zero, 16 bits wide; mode 2 from the count to 1;
mode 3 in even numbers. -/
theorem pit_count_spec (mode : Pit) (reload ticks : U64) :
    pit_count mode reload ticks ⦃ v => match mode with
      | .Once => (v.val + ticks.val) % 65536 = max 1 reload.val % 65536
      | .Rate => v.val = (max 1 reload.val - ticks.val % max 1 reload.val) % 65536
      | .Square => v.val % 2 = 0 ∧ v.val ≤ max 1 reload.val ⦄ := by
  have hf := full_val
  unfold pit_count
  step as ⟨r, hr⟩
  rw [← hr]
  have ml : ticks.val % r.val < r.val := Nat.mod_lt _ (by omega)
  have c16 : ∀ x : U64, x.val < 65536 → (UScalar.cast UScalarTy.U16 x).val = x.val := by
    intro x h
    simp only [UScalar.cast_val_eq, UScalarTy.U16_numBits_eq]
    exact Nat.mod_eq_of_lt (by omega)
  cases mode <;> simp only
  · step*
  · step*
  · step as ⟨half, hhalf⟩
    step as ⟨at', hat⟩
    have hs : (if at' < half then ok at' else at' - half) ⦃ (s : U64) => True ⦄ := by
      split
      · simp
      · step*
    refine WP.spec_bind hs ?_
    intro st _
    step as ⟨h2, hh2⟩
    have hs : (if st > h2 then ok h2 else ok st) ⦃ (s : U64) => s.val ≤ h2.val ⦄ := by
      split
      · simp
      · rename_i h
        have h : ¬ h2.val < st.val := h
        rw [WP.spec_ok]; omega
    refine WP.spec_bind hs ?_
    intro s1 hs1
    step as ⟨d, hd⟩
    step as ⟨m, hm⟩
    step as ⟨v, hv⟩
    rw [c16 _ (by omega)]
    omega

/-- The output, its gate high: mode 0's rises at the count, mode 2's is low for a period's last
tick, mode 3's high for its first half. -/
theorem pit_out_spec (mode : Pit) (reload ticks : U64) :
    pit_out mode reload ticks ⦃ b => match mode with
      | .Once => (b = true ↔ max 1 reload.val ≤ ticks.val)
      | .Rate => (b = true ↔ reload.val ≤ 1 ∨ ticks.val % max 1 reload.val + 1 ≠ max 1 reload.val)
      | .Square => (b = true ↔ ticks.val % max 1 reload.val < (max 1 reload.val + 1) / 2) ⦄ := by
  unfold pit_out
  step as ⟨r, hr⟩
  rw [← hr]
  have ml : ticks.val % r.val < r.val := Nat.mod_lt _ (by omega)
  cases mode <;> simp only
  all_goals step*
  all_goals (try scalar_tac)

/-- Mode 0 ends one period, the others one every `reload` ticks. -/
theorem pit_periods_spec (mode : Pit) (reload ticks : U64) :
    pit_periods mode reload ticks ⦃ n => match mode with
      | .Once => n.val = if max 1 reload.val ≤ ticks.val then 1 else 0
      | _ => n.val = ticks.val / max 1 reload.val ⦄ := by
  unfold pit_periods
  step as ⟨r, hr⟩
  rw [← hr]
  cases mode <;> simp only
  all_goals step*
  all_goals (try scalar_tac)

/-- When the period after `fired` ends: its tick, from `since`, clamped to now, and to
`MIN_PERIOD_NS` from now for a period shorter than that. -/
theorem pit_deadline_spec (mode : Pit) (reload fired base since now hz : U64) :
    pit_deadline mode reload fired base since now hz ⦃ o => match mode with
      | .Once => if 0 < fired.val then o = none else ∃ d : U64, o = some d ∧
          d.val = max now.val (min (since.val + nsOf (max 1 reload.val - base.val) hz.val) (2 ^ 64 - 1))
      | _ => ∃ d : U64, o = some d ∧ d.val =
          max (if nsOf (max 1 reload.val) hz.val < 100000 then min (now.val + 100000) (2 ^ 64 - 1) else now.val)
            (min (since.val + nsOf (min ((fired.val + 1) * max 1 reload.val) (2 ^ 64 - 1) - base.val) hz.val)
              (2 ^ 64 - 1)) ⦄ := by
  have hx := max_val
  have hm := min_period_val
  unfold pit_deadline lift
  step as ⟨r, hr⟩
  rw [← hr]
  -- The end of the period, which can lie past the last tick.
  have he : ∀ next q : U64, next.val = min (fired.val + 1) (2 ^ 64 - 1) → q.val = (2 ^ 64 - 1) / r.val →
      (if next > q then ok core.num.U64.MAX else next * r)
        ⦃ (e : U64) => e.val = min ((fired.val + 1) * r.val) (2 ^ 64 - 1) ⦄ := by
    intro next q hn hq
    have pos : 0 < r.val := by omega
    have le : (next.val * r.val ≤ (fired.val + 1) * r.val) := Nat.mul_le_mul_right _ (by omega)
    split
    · rename_i h
      have h : q.val < next.val := h
      rw [hq] at h
      have h := (Nat.div_lt_iff_lt_mul pos).mp h
      rw [WP.spec_ok, hx]
      omega
    · rename_i h
      have h : ¬ q.val < next.val := h
      have h : next.val ≤ (2 ^ 64 - 1) / r.val := by omega
      have h := (Nat.le_div_iff_mul_le pos).mp h
      step as ⟨e, he⟩
      by_cases f : fired.val + 1 ≤ 2 ^ 64 - 1
      · rw [show fired.val + 1 = next.val by omega]; omega
      · have : 2 ^ 64 - 1 ≤ next.val * r.val := by
          rw [show next.val = 2 ^ 64 - 1 by omega]; exact Nat.le_mul_of_pos_right _ pos
        omega
  -- The later of the two moments.
  have hl : ∀ a b : U64, (if a < b then ok (some b) else ok (some a))
      ⦃ (o : Option U64) => ∃ d : U64, o = some d ∧ d.val = max b.val a.val ⦄ := by
    intro a b
    split
    · rename_i h
      have h : a.val < b.val := h
      rw [WP.spec_ok]; exact ⟨b, rfl, by omega⟩
    · rename_i h
      have h : ¬ a.val < b.val := h
      rw [WP.spec_ok]; exact ⟨a, rfl, by omega⟩
  have ho : (do
      let next ← add fired 1#u64
      let i ← core.num.U64.MAX / r
      let «end» ← if next > i then ok core.num.U64.MAX else next * r
      let i1 ← ticks_to_ns r hz
      let i3 ← ticks_to_ns (core.num.U64.saturating_sub «end» base) hz
      let «at» ← add since i3
      let now1 ← if i1 < MIN_PERIOD_NS then add now MIN_PERIOD_NS else ok now
      if «at» < now1 then ok (some now1) else ok (some «at»)) ⦃ o => ∃ d : U64, o = some d ∧ d.val =
          max (if nsOf r.val hz.val < 100000 then min (now.val + 100000) (2 ^ 64 - 1) else now.val)
            (min (since.val + nsOf (min ((fired.val + 1) * r.val) (2 ^ 64 - 1) - base.val) hz.val)
              (2 ^ 64 - 1)) ⦄ := by
    step as ⟨next, hnext⟩
    step as ⟨q, hq⟩
    have hq : q.val = (2 ^ 64 - 1) / r.val := by rw [hq]; rfl
    refine WP.spec_bind (he next q hnext hq) ?_
    intro e hend
    step as ⟨p, hp⟩
    step as ⟨t, ht⟩
    rw [sat_sub_val, hend] at ht
    step as ⟨a, ha⟩
    rw [ht] at ha
    have hn : (if p < MIN_PERIOD_NS then add now MIN_PERIOD_NS else ok now) ⦃ (n : U64) =>
        n.val = if nsOf r.val hz.val < 100000 then min (now.val + 100000) (2 ^ 64 - 1) else now.val ⦄ := by
      split
      · rename_i h
        have h : p.val < MIN_PERIOD_NS.val := h
        rw [ite_eq_left (by omega)]
        step as ⟨n, hn⟩
        rw [hn, hm]
      · rename_i h
        have h : ¬ p.val < MIN_PERIOD_NS.val := h
        rw [ite_eq_right (by omega), WP.spec_ok]
    refine WP.spec_bind hn ?_
    intro n hn
    rw [← hn, ← ha]
    exact hl a n
  cases mode <;> simp only
  · split
    · rename_i h
      have h : 0 < fired.val := h
      simp only [h, ↓reduceIte, WP.spec_ok]
    · rename_i h
      have h : ¬ 0 < fired.val := h
      simp only [h, ↓reduceIte]
      step as ⟨t, ht⟩
      rw [sat_sub_val] at ht
      step as ⟨a, ha⟩
      rw [ht] at ha
      rw [← ha]
      exact hl a now
  · exact ho
  · exact ho

/-- A period that hasn't ended ends later: with `ran` nanoseconds counted since `since`, and the
channel short of `target`, the moment `pit_deadline` starts from is after now, or past the last
nanosecond. So the thread that sleeps to it can't spin. -/
theorem pit_deadline_after (target base since now hz : Nat) (h : 0 < hz) (ht : target < 2 ^ 64)
    (short : base + min ((now - since) * hz / 10 ^ 9) (2 ^ 64 - 1) < target) (hs : since ≤ now) :
    now < min (since + nsOf (target - base) hz) (2 ^ 64 - 1) ∨
    min (since + nsOf (target - base) hz) (2 ^ 64 - 1) = 2 ^ 64 - 1 := by
  have f := (first_moment (target - base) (now - since) hz h (by omega)).2
  have : nsOf (target - base) hz ≤ 2 ^ 64 - 1 := by unfold nsOf; split <;> omega
  by_cases c : nsOf (target - base) hz ≤ now - since
  · by_cases d : nsOf (target - base) hz < 2 ^ 64 - 1
    · have := f c d
      omega
    · omega
  · omega

end simee.ticks
