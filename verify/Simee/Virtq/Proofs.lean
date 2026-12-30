/-
Proofs about `crates/emu-virtq`, the split virtqueue's guest-controlled arithmetic
(docs/verification.md). `Simee/Virtq/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems
are about the Rust the VMM runs.

Every theorem below is stated with Aeneas's `⦃ ⦄` triple: the function returns `ok` (it does not
panic, overflow or divide by zero) and its result satisfies the postcondition. The guest picks
every input, so no theorem assumes anything of an input the guest controls, except where the
transports already enforce it (a power-of-two queue size, `virtio::mmio` and `virtio::pci`).
-/
import Aeneas
import Simee.Virtq.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.virtq

/-- What a ring address function returns: `base + off` when that fits in 64 bits, else `none`. -/
def AddrIs (base : U64) (off : Nat) : Option U64 → Prop
  | some a => a.val = base.val + off
  | none => U64.max < base.val + off

theorem checked_add_addr (base x : U64) (n : Nat) (hn : x.val = n) :
    AddrIs base n (U64.checked_add base x) := by
  have h := U64.checked_add_bv_spec base x
  unfold AddrIs
  split at h <;> simp_all

/-! ## Ring addresses -/

/-- Descriptor `idx` of a table sits `16 * idx` bytes in, and never wraps the address space. -/
theorem desc_addr_spec (table : U64) (idx : U16) :
    desc_addr table idx ⦃ r => AddrIs table (idx.val * 16) r ⦄ := by
  unfold desc_addr
  step*
  · simp [DESC_SIZE] at *; scalar_tac
  · apply checked_add_addr
    simp_all [UScalar.cast_val_eq, DESC_SIZE]
    scalar_tac

/-- `avail.ring[idx % size]`: `none` for a size of 0, else `avail + 4 + 2 * (idx % size)`. -/
theorem avail_slot_spec (avail : U64) (idx size : U16) :
    avail_slot avail idx size ⦃ r =>
      if size.val = 0 then r = none else AddrIs avail (4 + (idx.val % size.val) * 2) r ⦄ := by
  unfold avail_slot
  split
  · simp_all
  · rename_i h0
    have : idx.val % size.val < size.val := Nat.mod_lt _ (by scalar_tac)
    step*
    have h0' : ¬ size.val = 0 := by scalar_tac
    simp only [h0', ↓reduceIte]
    apply checked_add_addr
    simp_all [UScalar.cast_val_eq]
    scalar_tac

/-- `used.ring[idx % size]`: `none` for a size of 0, else `used + 4 + 8 * (idx % size)`. -/
theorem used_elem_spec (used : U64) (idx size : U16) :
    used_elem used idx size ⦃ r =>
      if size.val = 0 then r = none else AddrIs used (4 + (idx.val % size.val) * 8) r ⦄ := by
  unfold used_elem
  split
  · simp_all
  · rename_i h0
    have : idx.val % size.val < size.val := Nat.mod_lt _ (by scalar_tac)
    step*
    have h0' : ¬ size.val = 0 := by scalar_tac
    simp only [h0', ↓reduceIte]
    apply checked_add_addr
    simp_all [UScalar.cast_val_eq]
    scalar_tac

/-- `used_event`, after the avail ring's `size` two-byte entries. -/
theorem used_event_addr_spec (avail : U64) (size : U16) :
    used_event_addr avail size ⦃ r => AddrIs avail (4 + size.val * 2) r ⦄ := by
  unfold used_event_addr
  step*
  apply checked_add_addr
  simp_all [UScalar.cast_val_eq]
  scalar_tac

/-- `avail_event`, after the used ring's `size` eight-byte entries. -/
theorem avail_event_addr_spec (used : U64) (size : U16) :
    avail_event_addr used size ⦃ r => AddrIs used (4 + size.val * 8) r ⦄ := by
  unfold avail_event_addr
  step*
  apply checked_add_addr
  simp_all [UScalar.cast_val_eq]
  scalar_tac

/-- The slot `avail_slot` and `used_elem` pick stays inside the ring: entry `idx % size` of
`size`, so the address is below the ring's last entry. -/
theorem slot_in_ring (idx size : U16) (h : size.val ≠ 0) : idx.val % size.val < size.val :=
  Nat.mod_lt _ (Nat.pos_of_ne_zero h)

/-- The 16-bit ring indices wrap onto the next slot: for a power-of-two size (what the transports
accept), the slot after index 65535 is the one after its slot, so a driver and device that count
past 2^16 still agree on every slot. -/
theorem slot_wraps (idx size : U16) (k : Nat) (hs : size.val = 2 ^ k) :
    (core.num.U16.wrapping_add idx 1#u16).val % size.val = (idx.val % size.val + 1) % size.val := by
  have hk : k ≤ 16 := by
    by_contra hc
    have : 2 ^ 17 ≤ 2 ^ k := Nat.pow_le_pow_right (by decide) (by omega)
    have := size.hBounds
    simp [UScalarTy.numBits] at this
    omega
  have hdvd : size.val ∣ 65536 := by
    rw [hs, show (65536 : Nat) = 2 ^ 16 by rfl]
    exact Nat.pow_dvd_pow 2 hk
  simp only [core.num.U16.wrapping_add_val_eq]
  simp
  rw [show U16.size = 65536 by simp [U16.size_def, U16.numBits_def], Nat.mod_mod_of_dvd _ hdvd]

/-! ## The event-idx rule -/

/-- `need_event` is true exactly when the index moved past `event`: counting from `old`, `event`
comes before `new` (all modulo 2^16). -/
theorem need_event_spec (event new old : U16) :
    need_event event new old ⦃ b =>
      b = decide ((event.val + 65536 - old.val) % 65536 < (new.val + 65536 - old.val) % 65536) ⦄ := by
  unfold need_event
  step*
  simp_all [UScalar.size_def]
  have := new.hBounds; have := old.hBounds; have := event.hBounds
  simp at *
  omega

/-! ## The descriptor-chain walk -/

/-- The walk's invariant: its index is a descriptor of the table, and it has at most `size`
reads left. -/
def Walk.Inv (w : Walk) : Prop := w.idx.val < w.size.val ∧ w.budget.val ≤ w.size.val

/-- A walk starts at a head inside the table with a budget of `size` reads, or refuses the head. -/
theorem Walk.new_spec (head size : U16) :
    Walk.new head size ⦃ r =>
      match r with
      | .Ok w => w.idx = head ∧ w.size = size ∧ w.budget = size ∧ w.Inv
      | .Err e => e = .BadIndex head ∧ size.val ≤ head.val ⦄ := by
  unfold Walk.new
  split <;> simp_all [Walk.Inv]

/-- Each read names a descriptor inside the table and spends one unit of budget; with no budget
left the walk fails, so it reads at most its budget. -/
theorem Walk.next_index_spec (w : Walk) (h : w.Inv) :
    w.next_index ⦃ r w' =>
      w'.size = w.size ∧ w'.idx = w.idx ∧ w'.Inv ∧
      match r with
      | .Ok i => i = w.idx ∧ i.val < w.size.val ∧ w'.budget.val + 1 = w.budget.val
      | .Err e => e = .LoopOrTooLong ∧ w.budget.val = 0 ⦄ := by
  unfold Walk.next_index
  unfold Walk.Inv at *
  split
  · simp_all
  · step*

/-- Following a descriptor keeps the walk inside the table whatever `flags` and `next` the guest
wrote: it ends the chain, moves to a `next` below the size, or refuses `next`. -/
theorem Walk.follow_spec (w : Walk) (flags next : U16) (h : w.Inv) :
    w.follow flags next ⦃ r w' =>
      w'.size = w.size ∧ w'.budget = w.budget ∧ w'.Inv ∧
      match r with
      | .Ok true => w'.idx = next
      | .Ok false => w' = w
      | .Err e => e = .BadIndex next ∧ w.size.val ≤ next.val ⦄ := by
  unfold Walk.follow
  unfold Walk.Inv at *
  step*

/-- The device's loop over a chain, as `virtio::queue` runs it (for the queue's table and for an
indirect table alike): ask for the next index, read that descriptor, follow it. The guest is any
function from the round to the `flags` and `next` that read sees, so it may rewrite descriptors
while the device walks them. `fuel` only makes the definition structural; the theorem below holds
for every `fuel`, so for a loop that runs until the walk stops. Returns the indices read. -/
def rounds (guest : Nat → U16 × U16) : Nat → Walk → Result (List U16)
  | 0, _ => ok []
  | fuel + 1, w => do
    let (r, w1) ← w.next_index
    match r with
    | .Err _ => ok []
    | .Ok i => do
      let (r2, w2) ← w1.follow (guest fuel).1 (guest fuel).2
      match r2 with
      | .Ok true => do
        let rest ← rounds guest fuel w2
        ok (i :: rest)
      | _ => ok [i]

/-- However the guest links (or relinks) its descriptors, the device reads at most the walk's
budget of descriptors, and every one it reads is inside the table. -/
theorem rounds_spec (guest : Nat → U16 × U16) (fuel : Nat) (w : Walk) (h : w.Inv) :
    rounds guest fuel w ⦃ is => is.length ≤ w.budget.val ∧ ∀ i ∈ is, i.val < w.size.val ⦄ := by
  induction fuel generalizing w with
  | zero => simp [rounds]
  | succ fuel ih =>
    unfold rounds
    step with Walk.next_index_spec as ⟨ r, w1, hsz1, hidx1, hinv1, hr ⟩
    split
    · simp
    · rename_i i
      obtain ⟨ hi, hlt, hb ⟩ := hr
      step with Walk.follow_spec as ⟨ r2, w2, hsz2, hb2, hinv2, hr2 ⟩
      split
      · step with ih as ⟨ rest, hlen, hall ⟩
        simp_all
        omega
      · simp_all
        omega

/-- A chain from any head, in a table of `size` descriptors: at most `size` reads, each inside
the table. A loop the guest builds ends in `LoopOrTooLong` instead of hanging the device. -/
theorem chain_bounded (guest : Nat → U16 × U16) (fuel : Nat) (head size : U16) :
    (do
      let r ← Walk.new head size
      match r with
      | .Ok w => rounds guest fuel w
      | .Err _ => ok []) ⦃ is => is.length ≤ size.val ∧ ∀ i ∈ is, i.val < size.val ⦄ := by
  step with Walk.new_spec as ⟨ r, hr ⟩
  split
  · rename_i w
    obtain ⟨ _, hs, hb, hinv ⟩ := hr
    step with rounds_spec as ⟨ is, hlen, hall ⟩
    simp_all
  · simp

end simee.virtq
