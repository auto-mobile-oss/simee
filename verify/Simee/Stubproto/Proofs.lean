/-
Proofs about `crates/emu-stubproto`, the native arm64 stub's trapped-thread protocol
(docs/verification.md). `Simee/Stubproto/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `emu-arm64stub`'s `stub` runs.

Every theorem stated with `⦃ ⦄` says the function returns `ok` (it does not panic or overflow) and
that its result satisfies the postcondition. No theorem assumes anything of the inputs.
-/
import Aeneas
import Simee.Stubproto.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.stubproto

deriving instance DecidableEq for Report
deriving instance DecidableEq for Thread

/-! ## Start-up words -/

/-- vCPU `n`'s mailbox is page `n` of the channel's second half, inside it; there is none past
vCPU 7. So two vCPUs never share a mailbox. -/
theorem mailbox_at_spec (vcpu : U64) :
    mailbox_at vcpu ⦃ r => match r with
      | some a => vcpu.val < 8 ∧ a.val = 65536 + vcpu.val * 4096 ∧ a.val + 4096 ≤ 2 * 65536
      | none => 8 ≤ vcpu.val ⦄ := by
  unfold mailbox_at VCPUS_MAX MAILBOX_SHIFT SHARED_LEN
  split
  · simp only [WP.spec_ok]; scalar_tac
  · have h : vcpu.val < 8 := by scalar_tac
    step as ⟨ i, hi, _ ⟩
    have hi' : i.val = vcpu.val * 4096 := by
      rw [hi, Nat.shiftLeft_eq]
      apply Nat.mod_eq_of_lt
      simp [U64.size_def, U64.numBits_def]; omega
    step as ⟨ i1, h1 ⟩
    refine ⟨h, ?_, ?_⟩ <;> scalar_tac

/-- The ready word says ready exactly when it is not zero. -/
theorem ready_spec (word : U32) : ready word ⦃ r => r = true ↔ word.val ≠ 0 ⦄ := by
  unfold ready
  simp only [WP.spec_ok, bne_iff_ne, ne_eq, UScalar.eq_equiv]
  rfl

/-- A thread number is the word itself, taken only when it is a positive `i32`. -/
theorem thread_id_spec (word : U32) :
    thread_id word ⦃ r => match r with
      | some t => t.val = word.val ∧ 0 < word.val ∧ word.val < 2147483648
      | none => word.val = 0 ∨ 2147483648 ≤ word.val ⦄ := by
  unfold thread_id
  split
  · rename_i h
    simp only [WP.spec_ok]; left; rw [h]; rfl
  · rename_i h0
    have h0' : word.val ≠ 0 := fun e => h0 (UScalar.eq_of_val_eq (by rw [e]; rfl))
    split
    · simp only [WP.spec_ok]; right; scalar_tac
    · have h1 : word.val < 2147483648 := by scalar_tac
      have hc := UScalar.hcast_inBounds_spec .I32 word (by scalar_tac)
      simp only [lift, WP.spec_ok] at hc
      simp only [lift, bind_ok, WP.spec_ok]
      exact ⟨hc, by omega, h1⟩

/-- A forked stub's process number is a positive `i32` other than its parent's. -/
theorem forked_id_spec (word parent : U32) :
    forked_id word parent ⦃ r => match r with
      | some t => t.val = word.val ∧ 0 < word.val ∧ word ≠ parent
      | none => word = parent ∨ word.val = 0 ∨ 2147483648 ≤ word.val ⦄ := by
  unfold forked_id
  split
  · simp_all
  · rename_i hne
    apply WP.spec_mono (thread_id_spec word)
    intro r hr
    cases r with
    | none => exact Or.inr hr
    | some t => exact ⟨hr.1, hr.2.1, hne⟩

/-- The acknowledgement counts only once all eight bytes came, and only 1 says it worked. -/
theorem acknowledged_spec (read : I64) (value : U64) :
    acknowledged read value ⦃ r =>
      if read.val = 8 then r = some (decide (value = 1#u64)) else r = none ⦄ := by
  unfold acknowledged
  split
  · rename_i h
    have : read.val ≠ 8 := by
      intro e
      have h8 : read = 8#i64 := IScalar.eq_of_val_eq (by rw [e]; rfl)
      simp [h8] at h
    simp [this]
  · rename_i h
    have h8 : read.val = 8 := by simpa using h
    have : read = 8#i64 := IScalar.eq_of_val_eq (by rw [h8]; rfl)
    subst this
    simp

/-! ## `waitpid`'s status -/

/-- The status is a stop: its low byte is `0x7f` (`WIFSTOPPED`). -/
def Stops (status : I32) : Prop := status.bv.toNat % 256 = 127

/-- The signal of a stop (`WSTOPSIG`): the second byte. -/
def signalOf (status : I32) : Nat := status.bv.toNat / 256 % 256

/-- The `ptrace` event of a stop: the upper half. -/
def eventOf (status : I32) : Nat := status.bv.toNat / 65536

instance (status : I32) : Decidable (Stops status) := by unfold Stops; infer_instance

theorem status_as_u32 (status : I32) :
    (IScalar.hcast .U32 status).val = status.bv.toNat := by
  have h : (IScalar.hcast .U32 status).bv = status.bv := by
    simp only [IScalar.hcast]
    exact BitVec.signExtend_eq status.bv
  show (IScalar.hcast .U32 status).bv.toNat = _
  rw [h]

theorem is_stop_spec (status : I32) : is_stop status ⦃ r => r = true ↔ Stops status ⦄ := by
  unfold is_stop Stops
  simp only [lift, bind_ok, WP.spec_ok, decide_eq_true_eq]
  have h : (IScalar.hcast .U32 status &&& 255#u32).val = status.bv.toNat % 256 := by
    rw [UScalar.val_and, status_as_u32]
    exact Nat.and_two_pow_sub_one_eq_mod _ 8
  rw [UScalar.eq_equiv, h]
  rfl

theorem stop_signal_spec (status : I32) :
    stop_signal status ⦃ r => r.val = signalOf status ∧ signalOf status < 256 ⦄ := by
  unfold stop_signal signalOf
  simp only [lift, bind_tc_ok]
  step as ⟨ i1, h1, _ ⟩
  have h2 : (i1 &&& 255#u32).val = status.bv.toNat / 256 % 256 := by
    rw [UScalar.val_and, h1, status_as_u32]
    rw [Nat.shiftRight_eq_div_pow]
    exact Nat.and_two_pow_sub_one_eq_mod _ 8
  have hlt : status.bv.toNat / 256 % 256 < 256 := Nat.mod_lt _ (by decide)
  have hc := UScalar.hcast_inBounds_spec .I32 (i1 &&& 255#u32) (by rw [h2]; scalar_tac)
  simp only [lift, WP.spec_ok] at hc
  exact ⟨by rw [hc, h2], hlt⟩

theorem stop_event_spec (status : I32) : stop_event status ⦃ r => r.val = eventOf status ⦄ := by
  unfold stop_event eventOf
  simp only [lift, bind_tc_ok]
  step as ⟨ i1, h1, _ ⟩
  rw [h1, status_as_u32]
  rw [Nat.shiftRight_eq_div_pow]

/-- `report`: a failed call, the thread's own status, or nothing. -/
theorem report_spec (result tid status : I32) :
    report result tid status ⦃ r =>
      if result.val < 0 then r = .Failed
      else if result = tid then r = .Status status else r = .Nothing ⦄ := by
  unfold report
  split
  · rename_i h
    have : result.val < 0 := by scalar_tac
    simp [this]
  · rename_i h
    have : ¬ result.val < 0 := by scalar_tac
    split <;> simp_all

/-! ## The thread's states -/

theorem traced_spec (t : Thread) : t.traced ⦃ r => r = true ↔ t ≠ .Gone ⦄ := by
  unfold Thread.traced
  cases t <;> simp

/-- Seizing starts to trace a thread that was not traced, and changes nothing else. -/
theorem seized_spec (t : Thread) :
    t.seized ⦃ r => if t = .Gone then r = .Running else r = t ⦄ := by
  unfold Thread.seized
  cases t <;> simp

/-- The first stop of a seized thread: in a stop to be written to, or gone. -/
theorem first_stop_spec (t : Thread) (status : I32) :
    t.first_stop status ⦃ r =>
      if t = .Running then (if Stops status then r = .Stopped else r = .Gone) else r = t ⦄ := by
  unfold Thread.first_stop
  cases t with
  | Running =>
    step with is_stop_spec as ⟨ b, hb ⟩
    split <;> simp_all
  | Gone => simp
  | Stopped => simp
  | Unread s => simp

/-- What a report makes of a thread. A thread that is gone stays gone. A traced one is gone when
the call failed or the status is no stop; a stop a signal made is kept, unread, with that signal;
any other stop changes nothing and is to be continued. -/
def HeardAs (t : Thread) (r : Report) (h : Heard) : Prop :=
  if t = .Gone then h.thread = .Gone ∧ h.go_on = false
  else match r with
    | .Nothing => h.thread = t ∧ h.go_on = false
    | .Failed => h.thread = .Gone ∧ h.go_on = false
    | .Status s =>
      if ¬ Stops s then h.thread = .Gone ∧ h.go_on = false
      else if eventOf s = 0 then
        (∃ x : I32, h.thread = .Unread x ∧ x.val = signalOf s) ∧ h.go_on = false
      else h.thread = t ∧ h.go_on = true

theorem heard_spec (t : Thread) (r : Report) : t.heard r ⦃ h => HeardAs t r h ⦄ := by
  have status (s : I32) (same : Thread) :
      (do
        let b ← is_stop s
        if b then do
          let i ← stop_event s
          if i = 0#u32 then do
            let i1 ← stop_signal s
            ok ({ thread := Thread.Unread i1, go_on := false } : Heard)
          else ok ({ thread := same, go_on := true } : Heard)
        else ok ({ thread := Thread.Gone, go_on := false } : Heard)) ⦃ h =>
          if ¬ Stops s then h.thread = .Gone ∧ h.go_on = false
          else if eventOf s = 0 then
            (∃ x : I32, h.thread = .Unread x ∧ x.val = signalOf s) ∧ h.go_on = false
          else h.thread = same ∧ h.go_on = true ⦄ := by
    step with is_stop_spec as ⟨ b, hb ⟩
    split
    · rename_i hbt
      have hs : Stops s := hb.mp hbt
      step with stop_event_spec as ⟨ i, hi ⟩
      split
      · rename_i h0
        have he : eventOf s = 0 := by rw [← hi, h0]; rfl
        step with stop_signal_spec as ⟨ i1, hi1, _ ⟩
        simp [hs, he, hi1]
      · rename_i h0
        have he : eventOf s ≠ 0 := by
          intro e
          apply h0
          apply UScalar.eq_of_val_eq
          rw [hi, e]; rfl
        simp [hs, he]
    · rename_i hbf
      have hs : ¬ Stops s := fun h => hbf (hb.mpr h)
      simp [hs]
  unfold Thread.heard HeardAs
  cases t with
  | Gone => simp
  | Running =>
    cases r with
    | Nothing => simp
    | Failed => simp
    | Status s => simpa using status s .Running
  | Stopped =>
    cases r with
    | Nothing => simp
    | Failed => simp
    | Status s => simpa using status s .Stopped
  | Unread x =>
    cases r with
    | Nothing => simp
    | Failed => simp
    | Status s => simpa using status s (.Unread x)

/-- Taking gives the unread stop's signal and leaves the thread stopped; with nothing unread it
gives nothing and changes nothing. -/
theorem take_spec (t : Thread) :
    t.take ⦃ k => match t with
      | .Unread s => k.thread = .Stopped ∧ k.signal = some s
      | _ => k.thread = t ∧ k.signal = none ⦄ := by
  unfold Thread.take
  cases t <;> simp

/-- A thread may be resumed exactly while it is in a stop that was taken. -/
theorem may_resume_spec (t : Thread) : t.may_resume ⦃ r => r = true ↔ t = .Stopped ⦄ := by
  unfold Thread.may_resume
  cases t <;> simp

theorem resumed_spec (t : Thread) :
    t.resumed ⦃ r => if t = .Stopped then r = .Running else r = t ⦄ := by
  unfold Thread.resumed
  cases t <;> simp

/-! ## Requests and forks given up -/

/-- A stub takes another request exactly while every one so far was answered. -/
theorem may_ask_spec (q : Requests) : q.may_ask ⦃ r => r = true ↔ q = .Open ⦄ := by
  unfold Requests.may_ask
  cases q <;> simp

/-- Only an answer keeps the requests open, and nothing opens them again. -/
theorem answered_spec (q : Requests) (answer : Option Bool) :
    q.answered answer ⦃ r => r = .Open ↔ q = .Open ∧ answer.isSome ⦄ := by
  unfold Requests.answered
  cases q <;> cases answer <;> simp

/-- A process is ended only by a forked process's number, a positive `i32` other than the
parent's; with none, none is left to say one exactly after a hang-up. -/
theorem given_up_spec (word parent : U32) (hung_up : Bool) :
    given_up word parent hung_up ⦃ r => match r with
      | .End p => p.val = word.val ∧ 0 < word.val ∧ word ≠ parent
      | .NoProcess => hung_up = true ∧ (word = parent ∨ word.val = 0 ∨ 2147483648 ≤ word.val)
      | .Look => hung_up = false ∧ (word = parent ∨ word.val = 0 ∨ 2147483648 ≤ word.val) ⦄ := by
  unfold given_up
  step with forked_id_spec as ⟨ o, ho ⟩
  cases o with
  | some p => simpa using ho
  | none =>
    cases hung_up <;> simpa using ho

/-! ## Any run of the supervisor's steps -/

/-- What the supervisor does with a traced thread after its first stop. -/
inductive Op where
  | heard (r : Report)
  | take
  | resume

/-- One step, as `stub.rs` makes it, and how many stops it took. -/
def step1 (t : Thread) : Op → Result (Thread × Nat)
  | .heard r => do
    let h ← t.heard r
    ok (h.thread, 0)
  | .take => do
    let k ← t.take
    ok (k.thread, if k.signal.isSome then 1 else 0)
  | .resume => do
    let b ← t.may_resume
    if b then do
      let t' ← t.resumed
      ok (t', 0)
    else ok (t, 0)

/-- Steps in order, counting the stops taken. -/
def run : Thread → List Op → Result (Thread × Nat)
  | t, [] => ok (t, 0)
  | t, o :: os => do
    let (t1, n1) ← step1 t o
    let (t2, n2) ← run t1 os
    ok (t2, n1 + n2)

/-- 1 for a report of a stop a signal made. -/
def reportsStop : Op → Nat
  | .heard (.Status s) => if Stops s ∧ eventOf s = 0 then 1 else 0
  | _ => 0

/-- 1 while a stop is unread. -/
def unread : Thread → Nat
  | .Unread _ => 1
  | _ => 0

theorem step1_spec (t : Thread) (o : Op) :
    step1 t o ⦃ p => p.2 + unread p.1 ≤ reportsStop o + unread t ∧
      (t = .Gone → p.1 = .Gone ∧ p.2 = 0) ⦄ := by
  cases o with
  | heard r =>
    unfold step1
    step with heard_spec as ⟨ h, hh ⟩
    unfold HeardAs at hh
    try simp only [WP.spec_ok]
    by_cases hg : t = .Gone
    · rw [if_pos hg] at hh
      simp [hg, hh.1, unread]
    · rw [if_neg hg] at hh
      refine ⟨?_, fun e => absurd e hg⟩
      cases r with
      | Nothing =>
        simp only at hh
        simp [hh.1, reportsStop]
      | Failed =>
        simp only at hh
        simp [hh.1, unread]
      | Status s =>
        simp only at hh
        split at hh
        · simp [hh.1, unread]
        · rename_i hs
          have hs' : Stops s := Decidable.of_not_not hs
          split at hh
          · rename_i he
            obtain ⟨⟨x, hx, _⟩, _⟩ := hh
            simp [hx, unread, reportsStop, hs', he]
          · simp [hh.1, reportsStop]
  | take =>
    unfold step1 Thread.take
    cases t <;> simp [unread, reportsStop]
  | resume =>
    unfold step1 Thread.may_resume Thread.resumed
    cases t <;> simp [unread, reportsStop]

/-- However reports, takes and resumes interleave, every step returns, and no stop is taken that
was not reported: the stops taken and the one still unread are at most the stops reported (and the
one unread at the start). -/
theorem run_spec (ops : List Op) (t : Thread) :
    run t ops ⦃ p => p.2 + unread p.1 ≤ (ops.map reportsStop).sum + unread t ∧
      (t = .Gone → p.1 = .Gone ∧ p.2 = 0) ⦄ := by
  induction ops generalizing t with
  | nil => simp [run]
  | cons o os ih =>
    unfold run
    step with step1_spec as ⟨ t1, n1, h1, g1 ⟩
    step with ih as ⟨ t2, n2, h2, g2 ⟩
    simp only [List.map_cons, List.sum_cons]
    refine ⟨by omega, fun hg => ?_⟩
    obtain ⟨ht1, hn1⟩ := g1 hg
    obtain ⟨ht2, hn2⟩ := g2 ht1
    exact ⟨ht2, by omega⟩

/-! ## A stop's fields and the registers' words -/

/-- Reading a slot of an array that has it. -/
theorem read_slot {n : Usize} (a : Array U64 n) (i : Usize) (h : i.val < a.val.length) :
    a.index_usize i = ok (a.val[i.val]!) := by
  have hs := Array.index_usize_spec a i (by simpa using h)
  cases x : a.index_usize i with
  | ret r =>
    rw [x] at hs
    have hr : r = a.val[i.val] := by simpa using hs
    rw [hr, getElem!_pos a.val i.val h]
  | vis e k => rw [x] at hs; simp at hs
  | div => rw [x] at hs; simp at hs

/-- A stop's fields come from their places; the call's number and the PC after it are read from
`siginfo_t` only for `SIGSYS` (31). -/
theorem trapped_spec (signal : I32) (info : Array U64 16#usize) (general : Array U64 34#usize) :
    trapped signal info general ⦃ t =>
      t.signal = signal ∧ t.code.bv = (info.val[1]!).bv.setWidth 32 ∧ t.address = info.val[2]! ∧
      t.sp = general.val[31]! ∧ t.pstate = general.val[33]! ∧
      if signal = 31#i32 then t.syscall.val = (info.val[3]!).val % 4294967296 ∧ t.pc = info.val[2]!
      else t.syscall.val = 0 ∧ t.pc = general.val[32]! ⦄ := by
  have hi : info.val.length = 16 := info.property
  have hg : general.val.length = 34 := general.property
  have i1 : info.index_usize 1#usize = ok (info.val[1]!) := read_slot info _ (by rw [hi]; decide)
  have i2 : info.index_usize 2#usize = ok (info.val[2]!) := read_slot info _ (by rw [hi]; decide)
  have i3 : info.index_usize 3#usize = ok (info.val[3]!) := read_slot info _ (by rw [hi]; decide)
  have g31 : general.index_usize 31#usize = ok (general.val[31]!) := read_slot general _ (by rw [hg]; decide)
  have g32 : general.index_usize 32#usize = ok (general.val[32]!) := read_slot general _ (by rw [hg]; decide)
  have g33 : general.index_usize 33#usize = ok (general.val[33]!) := read_slot general _ (by rw [hg]; decide)
  unfold trapped SIGSYS
  by_cases h : signal = 31#i32
  all_goals
    simp only [h, ↓reduceIte, i1, i2, i3, g31, g32, g33, lift, bind_tc_ok, bind_ok, bind_assoc_eq, WP.spec_ok]
    and_intros
    all_goals first | rfl | trivial | simp [UScalar.cast_val_eq]

/-- What `PSTATE_USER` is. -/
theorem pstate_user : PSTATE_USER ⦃ m => m.bv = 4076870656#64 ⦄ := by
  unfold PSTATE_USER
  step*

/-- `el0_pstate` keeps only the bits user code owns: nothing of the exception level, the execution
state or the interrupt masks (bits 0 to 9), and applying it again changes nothing. -/
theorem el0_pstate_spec (pstate : U64) :
    el0_pstate pstate ⦃ r => r.bv = pstate.bv &&& 4076870656#64 ∧ r.bv &&& 1023#64 = 0#64 ∧
      r.bv &&& 4076870656#64 = r.bv ⦄ := by
  unfold el0_pstate
  step with pstate_user as ⟨ m, hm ⟩
  simp only [UScalar.bv_and, hm]
  refine ⟨trivial, ?_, ?_⟩
  · rw [BitVec.and_assoc]
    have : (4076870656#64 &&& 1023#64 : BitVec 64) = 0#64 := by decide
    simp [this]
  · rw [BitVec.and_assoc, BitVec.and_self]

/-- SVE state is held exactly when bit 32 of the header's second word is set. -/
theorem holds_sve_spec (header : U64) :
    holds_sve header ⦃ r => r = true ↔ header.val / 4294967296 % 2 = 1 ⦄ := by
  unfold holds_sve
  step as ⟨ i, hi, _ ⟩
  simp only [lift, bind_tc_ok, WP.spec_ok]
  have h : (i &&& 1#u64).val = header.val / 4294967296 % 2 := by
    rw [UScalar.val_and, hi]
    rw [Nat.shiftRight_eq_div_pow]
    exact Nat.and_one_is_mod _
  simp only [bind_ok, WP.spec_ok]
  rw [bne_iff_ne, ne_eq, UScalar.eq_equiv, h]
  have : (0#u64 : U64).val = 0 := by rfl
  rw [this]
  omega

/-- `FPSR` is the word's low half, `FPCR` its high half. -/
theorem vector_status_spec (word : U64) :
    vector_status word ⦃ s => s.fpsr.val = word.val % 4294967296 ∧
      s.fpcr.val = word.val / 4294967296 ⦄ := by
  unfold vector_status
  simp only [lift, bind_tc_ok]
  step as ⟨ i1, h1, _ ⟩
  have h32 : (32#i32 : I32).toNat = 32 := by rfl
  have hw := word.hBounds
  simp only [UScalarTy.U64_numBits_eq] at hw
  refine ⟨?_, ?_⟩
  · simp [UScalar.cast_val_eq]
  · simp [UScalar.cast_val_eq, h1, h32, Nat.shiftRight_eq_div_pow]
    omega

theorem vector_word_spec (status : VectorStatus) :
    vector_word status ⦃ w => w.val = status.fpcr.val * 4294967296 + status.fpsr.val ⦄ := by
  unfold vector_word
  simp only [lift, bind_tc_ok]
  step as ⟨ i2, h2, _ ⟩
  have h32 : (32#i32 : I32).toNat = 32 := by rfl
  have lo := status.fpsr.hBounds
  have hi := status.fpcr.hBounds
  simp only [UScalarTy.U32_numBits_eq] at lo hi
  have hlo : (UScalar.cast .U64 status.fpsr).val = status.fpsr.val := U32.cast_U64_val_eq _
  have hhi : (UScalar.cast .U64 status.fpcr).val = status.fpcr.val := U32.cast_U64_val_eq _
  have h2' : i2.val = status.fpcr.val <<< 32 := by
    rw [h2, hhi]
    apply Nat.mod_eq_of_lt
    rw [Nat.shiftLeft_eq]
    simp [U64.size_def, U64.numBits_def]; omega
  rw [UScalar.val_or, hlo, h2', Nat.or_comm, ← Nat.shiftLeft_add_eq_or_of_lt (by omega),
    Nat.shiftLeft_eq]

/-- The word after the vector registers reads back: writing what was read gives the same word. -/
theorem vector_round_trip (word : U64) :
    (do let s ← vector_status word; vector_word s) ⦃ w => w = word ⦄ := by
  step with vector_status_spec as ⟨ s, h1, h2 ⟩
  apply WP.spec_mono (vector_word_spec s)
  intro w hw
  apply UScalar.eq_of_val_eq
  rw [hw, h1, h2]
  omega

/-! ## Mappings -/

/-- A mapping the mapper does: whole pages, at most 2 MiB, and either at least 2 MiB below the
stub's region or from 4 GiB above its base to at least 2 MiB below the end of the host's user
addresses. -/
def Allowed (base top page addr len : U64) : Prop :=
  page.val ≠ 0 ∧ addr.val % page.val = 0 ∧ len.val % page.val = 0 ∧ 0 < len.val ∧
  len.val ≤ 2097152 ∧
  (addr.val + 2097152 ≤ base.val ∨
    (base.val + 4294967296 ≤ addr.val ∧ addr.val + 2097152 ≤ top.val))

theorem mappable_spec (base top page addr len : U64) :
    mappable base top page addr len ⦃ r => r = true ↔ Allowed base top page addr len ⦄ := by
  unfold mappable MAP_MAX WINDOW Allowed
  have hmax : core.num.U64.MAX.val = 18446744073709551615 := by rfl
  have ha := addr.hBounds
  simp only [UScalarTy.U64_numBits_eq] at ha
  step*
  all_goals simp only [WP.spec_ok, Bool.false_eq_true, false_iff, decide_eq_true_eq, true_iff]
  all_goals scalar_tac

/-- An allowed mapping overlaps nothing from the region's base to 4 GiB above it: all of it is
below the base, or all of it is above that window and inside the host's user addresses. -/
theorem allowed_outside (base top page addr len : U64) (h : Allowed base top page addr len) :
    addr.val + len.val ≤ base.val ∨
      (base.val + 4294967296 ≤ addr.val ∧ addr.val + len.val ≤ top.val) := by
  unfold Allowed at h
  omega

end simee.stubproto
