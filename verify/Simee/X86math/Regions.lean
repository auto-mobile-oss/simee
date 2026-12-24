/-
Proofs about `crates/emu-x86math`'s `regions.rs`, where blocks go in the code cache
(docs/verification.md).

The crate keeps four numbers. The proofs keep, beside them, the list of the blocks that are in the
cache, oldest first, and show that the numbers always describe it: `Inv`.
-/
import Aeneas
import Simee.X86math.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.x86math

/-- A block: its offset in the cache and its length. -/
abbrev Blk := U32 × U32

/-- How many regions were begun since region `k`, when `current` is being filled. -/
def age (current k : Nat) : Nat := (current + 16 - k) % 16

theorem age_self (c : Nat) : age c c = 0 := by unfold age; omega

theorem age_eq_zero (c k : Nat) (hc : c < 16) (hk : k < 16) : age c k = 0 ↔ k = c := by unfold age; omega

/-- Beginning another region makes every region one step older, but the one that was begun. -/
theorem age_next (c k : Nat) (hc : c < 16) (hk : k < 16) (h : age c k < 15) :
    age ((c + 1) % 16) k = age c k + 1 := by unfold age at *; omega

/-- The region `evict` picks is the one begun first of the `l` that hold code. -/
theorem age_oldest (c k l : Nat) (hc : c < 16) (hk : k < 16) (h1 : 1 ≤ l) (h2 : l ≤ 16) :
    k = (c + 16 + 1 - l) % 16 ↔ age c k = l - 1 := by unfold age; omega

/-- The numbers make sense by themselves. -/
structure Wf (s : regions.Regions) : Prop where
  size0 : 0 < s.size.val
  size1 : s.size.val % 4096 = 0
  size2 : 16 * s.size.val ≤ 4294967295
  cur : s.current.val < 16
  used0 : s.used.val ≤ s.size.val
  used1 : s.used.val % 16 = 0
  live0 : 1 ≤ s.live.val
  live1 : s.live.val ≤ 16

/-- Block `b` is inside one of the regions that hold code, and before the free part of the one being
filled. -/
def InLive (s : regions.Regions) (b : Blk) : Prop :=
  0 < b.2.val ∧ b.1.val / s.size.val < 16 ∧ b.1.val % s.size.val + b.2.val ≤ s.size.val ∧
  age s.current.val (b.1.val / s.size.val) < s.live.val ∧
  (b.1.val / s.size.val = s.current.val → b.1.val % s.size.val + b.2.val ≤ s.used.val)

/-- Block `a` was placed before `b`: in an older region, or earlier in the same one. -/
def Before (s : regions.Regions) (a b : Blk) : Prop :=
  age s.current.val (b.1.val / s.size.val) < age s.current.val (a.1.val / s.size.val) ∨
  (a.1.val / s.size.val = b.1.val / s.size.val ∧ a.1.val + a.2.val ≤ b.1.val)

/-- `s` describes a cache that holds `bs`, oldest first. -/
structure Inv (s : regions.Regions) (bs : List Blk) : Prop where
  wf : Wf s
  inside : ∀ b ∈ bs, InLive s b
  order : bs.Pairwise (Before s)

/-- `new` never panics. It refuses less than 64 KiB, and otherwise gives an empty cache of 16 equal
regions of whole pages inside its bytes. -/
theorem new_spec (bytes : U32) :
    regions.Regions.new bytes ⦃ r =>
      match r with
      | some s => Inv s [] ∧ 16 * s.size.val ≤ bytes.val ∧ bytes.val < 16 * s.size.val + 65536
      | none => bytes.val < 65536 ⦄ := by
  unfold regions.Regions.new
  step as ⟨i, hi⟩
  have hb := bytes.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hb
  step as ⟨size, hs⟩
  split
  · have : size.val = 0 := by scalar_tac
    simp only [spec_ok]
    omega
  · have : size.val ≠ 0 := by scalar_tac
    simp only [spec_ok]
    refine ⟨⟨?_, by simp, by simp⟩, ?_, ?_⟩
    · constructor <;> simp <;> omega
    · omega
    · omega

theorem mul_le_15 (c z : Nat) (h : c < 16) : c * z ≤ 15 * z := Nat.mul_le_mul_right z (by omega)

theorem at_div (c z u : Nat) (h : u < z) : (c * z + u) / z = c := by
  rw [Nat.mul_comm, Nat.mul_add_div (by omega), Nat.div_eq_of_lt h, Nat.add_zero]

theorem at_mod (c z u : Nat) (h : u < z) : (c * z + u) % z = u := by
  rw [Nat.mul_comm, Nat.mul_add_mod, Nat.mod_eq_of_lt h]

/-- `place` never panics on a cache it describes. A block it places is a multiple of 16, inside the
cache, and the newest of blocks that are all still described; otherwise nothing changes. It says
`Full` only when all 16 regions hold code, and `Never` exactly when no region could hold the block. -/
theorem place_spec (s : regions.Regions) (bs : List Blk) (len : U32) (h : Inv s bs) :
    s.place len ⦃ p s' => s'.size = s.size ∧
      match p with
      | .At a => Inv s' (bs ++ [(a, len)]) ∧ a.val % 16 = 0
      | .Full => s' = s ∧ s.live.val = 16 ∧ len.val ≤ s.size.val
      | .Never => s' = s ∧ (len.val = 0 ∨ s.size.val < len.val) ⦄ := by
  obtain ⟨⟨z0, z1, z2, c, u0, u1, l0, l1⟩, inside, order⟩ := h
  unfold regions.Regions.place
  split
  · simp_all
  split
  · simp only [spec_ok, uncurry', true_and]; right; scalar_tac
  have hl0 : len.val ≠ 0 := by scalar_tac
  have hl1 : len.val ≤ s.size.val := by scalar_tac
  have hm := mul_le_15 s.current.val s.size.val c
  simp only [regions.BLOCK_ALIGN, regions.REGIONS]
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨whole, hw⟩
  step as ⟨i3, hi3⟩
  have hw0 : len.val ≤ whole.val := by omega
  have hw1 : whole.val % 16 = 0 := by omega
  have hw2 : whole.val ≤ s.size.val := by omega
  split
  · have : whole.val ≤ i3.val := by scalar_tac
    step as ⟨i4, hi4⟩
    step as ⟨a, ha⟩
    step as ⟨i5, hi5⟩
    have hd := at_div s.current.val s.size.val s.used.val (by omega)
    have hr := at_mod s.current.val s.size.val s.used.val (by omega)
    rw [← hi4, ← ha] at hd hr
    refine ⟨⟨⟨z0, z1, z2, c, by simp; omega, by simp; omega, l0, l1⟩, ?_, ?_⟩, ?_⟩
    · intro b hb
      rcases List.mem_append.1 hb with hb | hb
      · obtain ⟨h1, h2, h3, h4, h5⟩ := inside b hb
        exact ⟨h1, h2, h3, h4, fun e => by have := h5 e; simp; omega⟩
      · simp only [List.mem_singleton] at hb
        subst hb
        refine ⟨by simp; omega, by simp [hd, c], by simp [hr]; omega, by simp only [hd, age_self]; omega, ?_⟩
        intro _
        simp [hr]; omega
    · refine List.pairwise_append.2 ⟨order, by simp, ?_⟩
      intro b hb x hx
      simp only [List.mem_singleton] at hx
      subst hx
      obtain ⟨h1, h2, h3, h4, h5⟩ := inside b hb
      by_cases e : b.1.val / s.size.val = s.current.val
      · right
        have := h5 e
        have hdm := Nat.div_add_mod b.1.val s.size.val
        rw [e, Nat.mul_comm] at hdm
        exact ⟨by simp [hd, e], by simp; omega⟩
      · left
        simp only [hd, age_self]
        exact Nat.pos_of_ne_zero fun e0 => e ((age_eq_zero _ _ c h2).1 e0)
    · have : (s.current.val * s.size.val) % 16 = 0 := by
        rw [Nat.mul_mod, show s.size.val % 16 = 0 by omega]; simp
      omega
  split
  · simp only [spec_ok, uncurry', true_and]
    exact ⟨by scalar_tac, hl1⟩
  have hl : s.live.val ≠ 16 := by scalar_tac
  step as ⟨i4, hi4⟩
  step as ⟨i5, hi5⟩
  step as ⟨i6, hi6⟩
  have c' : i5.val < 16 := by omega
  have hm' := mul_le_15 i5.val s.size.val c'
  step as ⟨a, ha⟩
  have hd := at_div i5.val s.size.val 0 z0
  have hr := at_mod i5.val s.size.val 0 z0
  rw [Nat.add_zero, ← ha] at hd hr
  -- every region that holds code is one step older than it was
  have older (b : Blk) (hb : b ∈ bs) :
      age i5.val (b.1.val / s.size.val) = age s.current.val (b.1.val / s.size.val) + 1 := by
    obtain ⟨h1, h2, h3, h4, h5⟩ := inside b hb
    have e : i5.val = (s.current.val + 1) % 16 := by omega
    rw [e]
    exact age_next _ _ c h2 (by omega)
  refine ⟨⟨⟨z0, z1, z2, c', by simp; omega, by simp; omega, by simp; omega, by simp; omega⟩, ?_, ?_⟩, ?_⟩
  · intro b hb
    rcases List.mem_append.1 hb with hb | hb
    · obtain ⟨h1, h2, h3, h4, h5⟩ := inside b hb
      have ho := older b hb
      refine ⟨h1, h2, h3, by simp only [ho]; omega, fun e => ?_⟩
      simp only at e
      rw [e, age_self] at ho
      omega
    · simp only [List.mem_singleton] at hb
      subst hb
      refine ⟨by simp; omega, by simp [hd, c'], by simp [hr]; omega, by simp only [hd, age_self]; omega, ?_⟩
      intro _
      simp [hr]; omega
  · refine List.pairwise_append.2 ⟨?_, by simp, ?_⟩
    · refine order.imp_of_mem ?_
      intro x y hx hy hxy
      rcases hxy with h1 | h1
      · left
        simp only [older x hx, older y hy]
        omega
      · exact Or.inr h1
    · intro b hb x hx
      simp only [List.mem_singleton] at hx
      subst hx
      left
      simp only [older b hb, hd, age_self]
      omega
  · have : (i5.val * s.size.val) % 16 = 0 := by
      rw [Nat.mul_mod, show s.size.val % 16 = 0 by omega]; simp
    omega

/-- `region_of` never panics, and region `r` is the bytes from `r` times the size on. -/
theorem region_of_spec (s : regions.Regions) (h : Wf s) (a : U32) :
    s.region_of a ⦃ r => r.val = a.val / s.size.val ∧ r.val * s.size.val ≤ a.val ∧
      a.val < r.val * s.size.val + s.size.val ⦄ := by
  unfold regions.Regions.region_of
  have := h.size0
  step as ⟨r, hr⟩
  have h1 := Nat.div_add_mod a.val s.size.val
  have h2 := Nat.mod_lt a.val h.size0
  rw [← hr, Nat.mul_comm] at h1
  refine ⟨hr, ?_, ?_⟩ <;> omega

/-- `evict` never panics. The blocks in the region it empties are the ones placed first: every block
that goes was placed before every block that stays, and what stays is still described. -/
theorem evict_spec (s : regions.Regions) (bs : List Blk) (h : Inv s bs) :
    s.evict ⦃ r s' => s'.size = s.size ∧ r.val < 16 ∧
      ∃ gone kept, bs = gone ++ kept ∧ (∀ b ∈ gone, b.1.val / s.size.val = r.val) ∧
        (∀ b ∈ kept, b.1.val / s.size.val ≠ r.val) ∧ Inv s' kept ∧
        s'.live.val < 16 ⦄ := by
  obtain ⟨⟨z0, z1, z2, c, u0, u1, l0, l1⟩, inside, order⟩ := h
  unfold regions.Regions.evict regions.Regions.oldest
  simp only [regions.REGIONS]
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨r, hr⟩
  -- the region emptied is the oldest that holds code
  have oldest (b : Blk) (hb : b ∈ bs) :
      b.1.val / s.size.val = r.val ↔ age s.current.val (b.1.val / s.size.val) = s.live.val - 1 := by
    have e : r.val = (s.current.val + 16 + 1 - s.live.val) % 16 := by omega
    rw [e]
    exact age_oldest _ _ _ c (inside b hb).2.1 l0 l1
  split
  · have : s.live.val = 1 := by scalar_tac
    simp only [spec_ok, uncurry', true_and]
    refine ⟨by omega, bs, [], by simp, ?_, by simp, ⟨⟨z0, z1, z2, c, by simp, by simp, l0, l1⟩, by simp, by simp⟩, by simp [this]⟩
    intro b hb
    obtain ⟨h1, h2, h3, h4, h5⟩ := inside b hb
    rw [oldest b hb]
    omega
  · have : s.live.val ≠ 1 := by scalar_tac
    step as ⟨i3, hi3⟩
    refine ⟨by omega, bs.takeWhile (fun b => b.1.val / s.size.val = r.val),
      bs.dropWhile (fun b => b.1.val / s.size.val = r.val), List.takeWhile_append_dropWhile.symm, ?_, ?_, ?_, by omega⟩
    · intro b hb
      simpa using List.all_eq_true.1 (List.all_takeWhile (l := bs) (p := fun b => decide (b.1.val / s.size.val = r.val))) b hb
    · exact stays s r bs inside order oldest
    · have sub := List.dropWhile_sublist (l := bs) (fun b => decide (b.1.val / s.size.val = r.val))
      have away := stays s r bs inside order oldest
      refine ⟨⟨z0, z1, z2, c, u0, u1, by simp; omega, by simp; omega⟩, ?_, order.sublist sub⟩
      intro b hb
      obtain ⟨h1, h2, h3, h4, h5⟩ := inside b (sub.subset hb)
      have := (oldest b (sub.subset hb)).not.1 (away b hb)
      exact ⟨h1, h2, h3, by simp only; omega, h5⟩
where
  stays (s : regions.Regions) (r : U32) (bs : List Blk) (inside : ∀ b ∈ bs, InLive s b)
      (order : bs.Pairwise (Before s))
      (oldest : ∀ b ∈ bs, b.1.val / s.size.val = r.val ↔ age s.current.val (b.1.val / s.size.val) = s.live.val - 1) :
      ∀ b ∈ bs.dropWhile (fun b => decide (b.1.val / s.size.val = r.val)), b.1.val / s.size.val ≠ r.val := by
    induction bs with
    | nil => simp
    | cons a bs ih =>
      rw [List.dropWhile_cons]
      split
      · exact ih (fun b hb => inside b (List.mem_cons_of_mem _ hb)) (List.pairwise_cons.1 order).2
          (fun b hb => oldest b (List.mem_cons_of_mem _ hb))
      · rename_i hne
        have hne : a.1.val / s.size.val ≠ r.val := by simpa using hne
        intro b hb
        rcases List.mem_cons.1 hb with rfl | hb'
        · exact hne
        · intro e
          have ha := (oldest a List.mem_cons_self).not.1 hne
          have hb2 := (oldest b (List.mem_cons_of_mem _ hb')).1 e
          have h4 := (inside a List.mem_cons_self).2.2.2.1
          rcases (List.pairwise_cons.1 order).1 b hb' with h | h
          · omega
          · rw [← h.1] at e; exact hne e

/-- After `Full`, one eviction makes room: `place` then places any block that fits a region. -/
theorem place_after_evict (s : regions.Regions) (bs : List Blk) (len : U32) (h : Inv s bs)
    (hl0 : 0 < len.val) (hl1 : len.val ≤ s.size.val) :
    (do let (_, s') ← s.evict
        s'.place len) ⦃ p _ => ∃ a, p = .At a ⦄ := by
  step with evict_spec s bs h as ⟨r, s', hz, hr, gone, kept, _, _, _, hinv, hroom⟩
  step with place_spec s' kept len hinv as ⟨p, s'', _, hp⟩
  cases p with
  | At a => exact ⟨a, rfl⟩
  | Never => rw [hz] at hp; omega
  | Full => obtain ⟨h1, h2, _⟩ := hp; omega

/-- What a caller does. -/
inductive Op where
  | Place (len : U32)
  | Evict

/-- Any run of placements and evictions, keeping the list of blocks as `emu-x86cache` does: a placed
block joins it, and an eviction drops the ones in the region emptied. -/
def run : List Op → regions.Regions → List Blk → Result (regions.Regions × List Blk)
  | [], s, bs => ok (s, bs)
  | .Place len :: ops, s, bs => do
    let (p, s') ← s.place len
    match p with
    | .At a => run ops s' (bs ++ [(a, len)])
    | _ => run ops s' bs
  | .Evict :: ops, s, bs => do
    let (r, s') ← s.evict
    run ops s' (bs.filter fun b => b.1.val / s.size.val ≠ r.val)

theorem run_spec (ops : List Op) (s : regions.Regions) (bs : List Blk) (h : Inv s bs) :
    run ops s bs ⦃ s' bs' => s'.size = s.size ∧ Inv s' bs' ⦄ := by
  induction ops generalizing s bs with
  | nil => simp [run, h]
  | cons op ops ih =>
    cases op with
    | Place len =>
      unfold run
      step with place_spec s bs len h as ⟨p, s', hz, hp⟩
      cases p with
      | At a =>
        apply spec_mono (ih s' _ hp.1)
        rintro ⟨s2, bs2⟩ ⟨h1, h2⟩
        exact ⟨h1.trans hz, h2⟩
      | Full => rw [hp.1]; exact ih s bs h
      | Never => rw [hp.1]; exact ih s bs h
    | Evict =>
      unfold run
      step with evict_spec s bs h as ⟨r, s', hz, hr, gone, kept, he, hg, hk, hinv, _⟩
      have : bs.filter (fun b => b.1.val / s.size.val ≠ r.val) = kept := by
        rw [he, List.filter_append, List.filter_eq_nil_iff.2 (by simpa using hg),
          List.filter_eq_self.2 (by simpa using hk), List.nil_append]
      rw [this]
      apply spec_mono (ih s' kept hinv)
      rintro ⟨s2, bs2⟩ ⟨h1, h2⟩
      exact ⟨h1.trans hz, h2⟩

/-- Two blocks of a described cache share no byte. -/
theorem before_apart (s : regions.Regions) (a b : Blk) (ha : InLive s a) (hb : InLive s b) (h : Before s a b) :
    a.1.val + a.2.val ≤ b.1.val ∨ b.1.val + b.2.val ≤ a.1.val := by
  rcases h with h | h
  · have hne : a.1.val / s.size.val ≠ b.1.val / s.size.val := by
      intro e; rw [e] at h; omega
    have h1 := Nat.div_add_mod a.1.val s.size.val
    have h2 := Nat.div_add_mod b.1.val s.size.val
    obtain ⟨_, _, h3, _⟩ := ha
    obtain ⟨_, _, h4, _⟩ := hb
    rcases Nat.lt_or_gt_of_ne hne with hlt | hlt
    · left
      have := Nat.mul_le_mul_left s.size.val (Nat.succ_le_of_lt hlt)
      rw [Nat.succ_eq_add_one, Nat.mul_add, Nat.mul_one] at this
      omega
    · right
      have := Nat.mul_le_mul_left s.size.val (Nat.succ_le_of_lt hlt)
      rw [Nat.succ_eq_add_one, Nat.mul_add, Nat.mul_one] at this
      omega
  · exact Or.inl h.2

/-- The code cache, from `new` on, whatever is placed and evicted and in whatever order: nothing
panics, every block is inside the cache's bytes and inside one region, and no two overlap. -/
theorem cache_spec (bytes : U32) (ops : List Op) :
    (do let r ← regions.Regions.new bytes
        match r with
        | none => ok none
        | some s => do
          let x ← run ops s []
          ok (some x)) ⦃ r => ∀ s bs, r = some (s, bs) →
      (∀ b ∈ bs, b.1.val + b.2.val ≤ bytes.val ∧ b.1.val % s.size.val + b.2.val ≤ s.size.val) ∧
      bs.Pairwise (fun a b => a.1.val + a.2.val ≤ b.1.val ∨ b.1.val + b.2.val ≤ a.1.val) ⦄ := by
  step with new_spec as ⟨r, hr⟩
  cases r with
  | none => simp
  | some s =>
    obtain ⟨hinv, h16, _⟩ := hr
    step with run_spec ops s [] hinv as ⟨x, hz, h⟩
    intro s' bs' e
    simp only [Option.some.injEq] at e
    subst e
    simp only at hz h
    refine ⟨?_, ?_⟩
    · intro b hb
      obtain ⟨h1, h2, h3, h4, h5⟩ := h.inside b hb
      refine ⟨?_, h3⟩
      have hm := mul_le_15 _ s'.size.val h2
      have hd := Nat.div_add_mod b.1.val s'.size.val
      rw [Nat.mul_comm] at hd
      rw [hz] at *
      omega
    · exact h.order.imp_of_mem fun ha hb hab => before_apart s' _ _ (h.inside _ ha) (h.inside _ hb) hab

end simee.x86math
