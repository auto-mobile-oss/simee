/-
Proofs about `crates/emu-x86math`'s `chunks.rs`, the piece of a region each vCPU fills by itself
(docs/verification.md).

A chunk is a block to `Regions.place`, so `Inv` of Regions.lean describes the chunks that are held.
The second half keeps, beside the crate's numbers, who was given which chunk and who published which
block, and shows that no two of them ever share a byte.
-/
import Simee.X86math.Regions

open Aeneas Aeneas.Std Result WP

namespace simee.x86math

/-! ## One chunk -/

/-- A chunk's numbers make sense by themselves. -/
structure ChunkWf (c : chunks.Chunk) : Prop where
  le : c.next.val ≤ c.end.val
  next16 : c.next.val % 16 = 0
  end16 : c.end.val % 16 = 0

/-- `EMPTY` is a chunk, and has no room. -/
theorem empty_wf : ChunkWf chunks.Chunk.EMPTY ∧ chunks.Chunk.EMPTY.next.val = chunks.Chunk.EMPTY.end.val := by
  simp only [chunks.Chunk.EMPTY]
  exact ⟨⟨by simp, by simp, by simp⟩, by simp⟩

/-- `Chunk::place` never panics. It finds a place exactly for a block that isn't empty and fits, and that
place is the chunk's next byte: a multiple of 16, with the whole block inside the chunk. -/
theorem chunk_place_spec (c : chunks.Chunk) (len : U32) (h : ChunkWf c) :
    c.place len ⦃ r =>
      ((∃ a, r = some a) ↔ 0 < len.val ∧ len.val ≤ c.end.val - c.next.val) ∧
      ∀ a, r = some a → a = c.next ∧ a.val % 16 = 0 ∧ a.val + len.val ≤ c.end.val ⦄ := by
  obtain ⟨h1, h2, h3⟩ := h
  unfold chunks.Chunk.place
  split
  · simp_all
  have hl : len.val ≠ 0 := by scalar_tac
  step as ⟨i, hi⟩
  split
  · have : i.val < len.val := by scalar_tac
    simp only [spec_ok]
    refine ⟨⟨by simp, fun ⟨_, h⟩ => by omega⟩, by simp⟩
  · have : len.val ≤ i.val := by scalar_tac
    simp only [spec_ok]
    refine ⟨⟨fun _ => by omega, fun _ => ⟨_, rfl⟩⟩, ?_⟩
    intro a e
    simp only [Option.some.injEq] at e
    subst e
    exact ⟨rfl, h2, by omega⟩

/-- `Chunk::keep` never panics and leaves a chunk with the same end. After a block that fits, the next one
starts at or after its end; one that doesn't fit changes nothing. -/
theorem chunk_keep_spec (c : chunks.Chunk) (len : U32) (h : ChunkWf c) :
    c.keep len ⦃ c' => ChunkWf c' ∧ c'.end = c.end ∧ c.next.val ≤ c'.next.val ∧
      (len.val ≤ c.end.val - c.next.val → c.next.val + len.val ≤ c'.next.val) ∧
      (c.end.val - c.next.val < len.val → c' = c) ⦄ := by
  obtain ⟨h1, h2, h3⟩ := h
  unfold chunks.Chunk.keep
  simp only [regions.BLOCK_ALIGN]
  step as ⟨i, hi⟩
  have hb := c.end.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hb
  split
  · have : len.val ≤ i.val := by scalar_tac
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    step as ⟨i3, hi3⟩
    step as ⟨i4, hi4⟩
    step as ⟨i5, hi5⟩
    refine ⟨⟨by simp only; omega, by simp only; omega, h3⟩, by omega, by omega, by omega⟩
  · have : i.val < len.val := by scalar_tac
    simp only [spec_ok]
    exact ⟨⟨h1, h2, h3⟩, by simp, by simp, by omega, by simp⟩

/-- `Chunk::left` never panics, and is the bytes between the next block and the chunk's end. -/
theorem chunk_left_spec (c : chunks.Chunk) (h : ChunkWf c) :
    c.left ⦃ r => r.val = c.end.val - c.next.val ⦄ := by
  have := h.le
  unfold chunks.Chunk.left
  step as ⟨r, hr⟩
  omega

/-! ## Taking a chunk -/

/-- Two facts about one call hold together. -/
theorem spec_both {α : Type} {x : Result α} {P Q : α → Prop} (hp : x ⦃ r => P r ⦄) (hq : x ⦃ r => Q r ⦄) :
    x ⦃ r => P r ∧ Q r ⦄ := by
  cases x <;> simp_all

/-- Where `place` puts a block in its region: at the first free byte when it fits there, and otherwise at the
start of another region. -/
theorem place_used (s : regions.Regions) (len : U32) (h : Wf s) :
    s.place len ⦃ p s' => ∀ a, p = .At a →
      (len.val ≤ s.size.val - s.used.val ∧ a.val % s.size.val = s.used.val ∧
        s'.used.val = s.used.val + (len.val + 15) / 16 * 16) ∨
      (s.size.val - s.used.val < (len.val + 15) / 16 * 16 ∧ a.val % s.size.val = 0 ∧
        s'.used.val = (len.val + 15) / 16 * 16) ⦄ := by
  obtain ⟨z0, z1, z2, c, u0, u1, l0, l1⟩ := h
  unfold regions.Regions.place
  split
  · simp
  split
  · simp
  have hl0 : len.val ≠ 0 := by scalar_tac
  have hl1 : len.val ≤ s.size.val := by scalar_tac
  have hm := mul_le_15 s.current.val s.size.val c
  simp only [regions.BLOCK_ALIGN, regions.REGIONS]
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨whole, hw⟩
  step as ⟨i3, hi3⟩
  have hw0 : whole.val = (len.val + 15) / 16 * 16 := by omega
  split
  · have : whole.val ≤ i3.val := by scalar_tac
    step as ⟨i4, hi4⟩
    step as ⟨a, ha⟩
    step as ⟨i5, hi5⟩
    have hr := at_mod s.current.val s.size.val s.used.val (by omega)
    rw [← hi4, ← ha] at hr
    intro a' e
    simp only [regions.Placement.At.injEq] at e
    subst e
    exact Or.inl ⟨by omega, hr, by omega⟩
  have : i3.val < whole.val := by scalar_tac
  split
  · simp
  step as ⟨i4, hi4⟩
  step as ⟨i5, hi5⟩
  step as ⟨i6, hi6⟩
  have hm' := mul_le_15 i5.val s.size.val (by omega)
  step as ⟨a, ha⟩
  have hr := at_mod i5.val s.size.val 0 z0
  rw [Nat.add_zero, ← ha] at hr
  intro a' e
  simp only [regions.Placement.At.injEq] at e
  subst e
  exact Or.inr ⟨by omega, hr, hw0⟩

/-- A new cache has no byte taken. -/
theorem new_used (bytes : U32) :
    regions.Regions.new bytes ⦃ r => ∀ s, r = some s → s.used.val = 0 ⦄ := by
  unfold regions.Regions.new
  step as ⟨i, hi⟩
  have hb := bytes.hBounds
  simp only [UScalarTy.U32_numBits_eq] at hb
  step as ⟨size, hs⟩
  split
  · simp
  · simp only [spec_ok, Option.some.injEq]
    rintro s rfl
    rfl

/-- What holds when only chunks are placed: each starts at a multiple of 65,536 in its region and is no
longer than that, and so does the next one, unless the region is used up. -/
structure Aligned (s : regions.Regions) (bs : List Blk) : Prop where
  used : s.used.val % 65536 = 0 ∨ s.used.val = s.size.val
  start : ∀ b ∈ bs, b.1.val % s.size.val % 65536 = 0 ∧ b.2.val ≤ 65536

/-- `Regions::chunk` never panics on a cache it describes. It gives a chunk with room for the block, at most
65,536 bytes long, inside one region and apart from every chunk that is held (`Inv` with it in the list). It
says `Never` exactly when no chunk could hold the block, `Full` only when all 16 regions hold code, and
changes nothing then. -/
theorem chunk_spec (s : regions.Regions) (bs : List Blk) (len : U32) (h : Inv s bs) :
    chunks.Regions.chunk s len ⦃ t s' => s'.size = s.size ∧
      (t = .Never ↔ len.val = 0 ∨ 65536 < len.val ∨ s.size.val < len.val) ∧
      match t with
      | .Chunk c => ChunkWf c ∧ c.end.val ≤ 16 * s.size.val ∧ ∃ n : U32, c.end.val = c.next.val + n.val ∧
          0 < n.val ∧ len.val ≤ n.val ∧ n.val ≤ 65536 ∧ c.next.val % s.size.val + n.val ≤ s.size.val ∧
          Inv s' (bs ++ [(c.next, n)]) ∧ (Aligned s bs → Aligned s' (bs ++ [(c.next, n)]))
      | .Full => s' = s ∧ s.live.val = 16
      | .Never => s' = s ⦄ := by
  have hwf := h.wf
  obtain ⟨z0, z1, z2, c, u0, u1, l0, l1⟩ := h.wf
  unfold chunks.Regions.chunk regions.Regions.region_size regions.Regions.impl.used
  simp only [chunks.CHUNK]
  split
  · simp_all
  have hl0 : len.val ≠ 0 := by scalar_tac
  split
  · have : 65536 < len.val := by scalar_tac
    simp [this]
  have hl1 : len.val ≤ 65536 := by scalar_tac
  simp only [bind_ok]
  split
  · have : s.size.val < len.val := by scalar_tac
    simp [this]
  have hl2 : len.val ≤ s.size.val := by scalar_tac
  have hnever : ¬ (len.val = 0 ∨ 65536 < len.val ∨ s.size.val < len.val) := by omega
  step as ⟨left, hleft⟩
  have hroom : (if len ≤ left then ok left else ok s.size : Result U32) ⦃ room =>
      (len.val ≤ s.size.val - s.used.val ∧ room.val = s.size.val - s.used.val) ∨
      (s.size.val - s.used.val < len.val ∧ room.val = s.size.val) ⦄ := by
    split
    · have : len.val ≤ left.val := by scalar_tac
      simp only [spec_ok]; omega
    · have : left.val < len.val := by scalar_tac
      simp only [spec_ok, and_true]; omega
  step with hroom as ⟨room, hr⟩
  have htake : (if room < 65536#u32 then ok room else ok 65536#u32 : Result U32) ⦃ take =>
      (room.val < 65536 ∧ take.val = room.val) ∨ (65536 ≤ room.val ∧ take.val = 65536) ⦄ := by
    split
    · have : room.val < 65536 := by scalar_tac
      simp only [spec_ok, and_true]; omega
    · have : 65536 ≤ room.val := by scalar_tac
      simp only [spec_ok]; simp; omega
  step with htake as ⟨take, ht⟩
  have ht16 : take.val % 16 = 0 := by omega
  have htl : len.val ≤ take.val := by omega
  have hts : take.val ≤ s.size.val := by omega
  have hplace := spec_both (place_spec s bs take h) (place_used s take hwf)
  step with hplace as ⟨p, s', hz, hp, hu⟩
  cases p with
  | Never => omega
  | Full =>
    obtain ⟨e, hf, _⟩ := hp
    simp [e, hf, hnever]
  | At a =>
    obtain ⟨hinv, ha16⟩ := hp
    have hin := hinv.inside (a, take) (by simp)
    obtain ⟨_, i2, i3, _, _⟩ := hin
    rw [hz] at i2 i3
    simp only at i2 i3
    have hm := mul_le_15 _ s.size.val i2
    have hd := Nat.div_add_mod a.val s.size.val
    rw [Nat.mul_comm] at hd
    step as ⟨e, he⟩
    refine ⟨hz, by simp [hnever], ⟨by simp only; omega, ha16, by simp only; omega⟩, by omega, take, he,
      by omega, htl, by omega, i3, hinv, ?_⟩
    intro hal
    have hu := hu a rfl
    have hau := hal.used
    refine ⟨by rw [hz]; omega, ?_⟩
    intro b hb
    rw [hz]
    rcases List.mem_append.1 hb with hb | hb
    · exact hal.start b hb
    · simp only [List.mem_singleton] at hb
      subst hb
      exact ⟨by simp only; omega, by simp only; omega⟩

/-- An eviction leaves the newest region's bytes taken, or none of them. -/
theorem evict_used (s : regions.Regions) (h : Wf s) :
    s.evict ⦃ _ s' => s'.used.val = s.used.val ∨ s'.used.val = 0 ⦄ := by
  obtain ⟨z0, z1, z2, c, u0, u1, l0, l1⟩ := h
  unfold regions.Regions.evict regions.Regions.oldest
  simp only [regions.REGIONS]
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨r, hr⟩
  split
  · simp
  · have : s.live.val ≠ 1 := by scalar_tac
    step as ⟨i3, hi3⟩
    simp

/-! ## A chunk's number -/

/-- The number of the chunk at offset `a`, for regions of `z` bytes. -/
def number (z a : Nat) : Nat := a / z * ((z + 65535) / 65536) + a % z / 65536

/-- `chunks_each` never panics, and the 16 regions have at most 65,536 chunks. -/
theorem chunks_each_spec (s : regions.Regions) (h : Wf s) :
    chunks.Regions.chunks_each s ⦃ r => r.val = (s.size.val + 65535) / 65536 ∧ 16 * r.val ≤ 65536 ⦄ := by
  obtain ⟨z0, z1, z2, _, _, _, _, _⟩ := h
  unfold chunks.Regions.chunks_each regions.Regions.region_size
  simp only [chunks.CHUNK]
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨r, hr⟩
  omega

/-- `chunk_of` never panics for an offset in the cache, and its answer is below 16 times `chunks_each`. -/
theorem chunk_of_spec (s : regions.Regions) (h : Wf s) (a : U32) (ha : a.val < 16 * s.size.val) :
    chunks.Regions.chunk_of s a ⦃ r => r.val = number s.size.val a.val ∧
      r.val < 16 * ((s.size.val + 65535) / 65536) ⦄ := by
  have hwf := h
  obtain ⟨z0, z1, z2, _, _, _, _, _⟩ := h
  unfold chunks.Regions.chunk_of regions.Regions.region_size
  simp only [chunks.CHUNK]
  step as ⟨i, hi⟩
  step with chunks_each_spec s hwf as ⟨each, he, he'⟩
  have hq : i.val < 16 := by rw [hi]; exact Nat.div_lt_of_lt_mul (by omega)
  have hm := mul_le_15 i.val each.val hq
  step as ⟨i2, hi2⟩
  step as ⟨i3, hi3⟩
  step as ⟨i4, hi4⟩
  have hlt := Nat.mod_lt a.val z0
  rw [← hi3] at hlt
  step as ⟨r, hr⟩
  rw [← he]
  refine ⟨?_, by omega⟩
  unfold number
  rw [← he, ← hi, ← hi3, ← hi4, ← hi2]
  exact hr

/-- All offsets of a chunk have its number. -/
theorem number_inside (s : regions.Regions) (bs : List Blk) (h : Aligned s bs) (b : Blk) (hb : b ∈ bs)
    (hin : b.1.val % s.size.val + b.2.val ≤ s.size.val) (a : Nat) (h1 : b.1.val ≤ a) (h2 : a < b.1.val + b.2.val) :
    number s.size.val a = number s.size.val b.1.val := by
  obtain ⟨h3, h4⟩ := h.start b hb
  have hd := Nat.div_add_mod b.1.val s.size.val
  rw [Nat.mul_comm] at hd
  have e : a = b.1.val / s.size.val * s.size.val + (b.1.val % s.size.val + (a - b.1.val)) := by omega
  have hq := at_div (b.1.val / s.size.val) s.size.val (b.1.val % s.size.val + (a - b.1.val)) (by omega)
  have hr := at_mod (b.1.val / s.size.val) s.size.val (b.1.val % s.size.val + (a - b.1.val)) (by omega)
  rw [← e] at hq hr
  unfold number
  rw [hq, hr]
  omega

/-- No byte belongs to both. -/
def Apart (a b : Blk) : Prop := a.1.val + a.2.val ≤ b.1.val ∨ b.1.val + b.2.val ≤ a.1.val

theorem Apart.symm {a b : Blk} (h : Apart a b) : Apart b a := Or.symm h

/-- Two chunks that share no byte have different numbers. -/
theorem number_apart (s : regions.Regions) (hz : 0 < s.size.val) (bs : List Blk) (h : Aligned s bs) (a b : Blk)
    (ha : a ∈ bs) (hb : b ∈ bs) (ha0 : 0 < a.2.val) (hb0 : 0 < b.2.val) (hab : Apart a b) :
    number s.size.val a.1.val ≠ number s.size.val b.1.val := by
  intro e
  have h1 := (h.start a ha).1
  have h2 := (h.start b hb).1
  have l1 := Nat.mod_lt a.1.val hz
  have l2 := Nat.mod_lt b.1.val hz
  unfold number at e
  have q1 := at_div (a.1.val / s.size.val) ((s.size.val + 65535) / 65536) (a.1.val % s.size.val / 65536) (by omega)
  have q2 := at_div (b.1.val / s.size.val) ((s.size.val + 65535) / 65536) (b.1.val % s.size.val / 65536) (by omega)
  have r1 := at_mod (a.1.val / s.size.val) ((s.size.val + 65535) / 65536) (a.1.val % s.size.val / 65536) (by omega)
  have r2 := at_mod (b.1.val / s.size.val) ((s.size.val + 65535) / 65536) (b.1.val % s.size.val / 65536) (by omega)
  rw [e] at q1 r1
  have hq : a.1.val / s.size.val = b.1.val / s.size.val := q1.symm.trans q2
  have hr : a.1.val % s.size.val / 65536 = b.1.val % s.size.val / 65536 := r1.symm.trans r2
  have d1 := Nat.div_add_mod a.1.val s.size.val
  have d2 := Nat.div_add_mod b.1.val s.size.val
  rw [hq] at d1
  rcases hab with h | h <;> omega

/-! ## Any number of vCPUs -/

/-- Something of a vCPU's: its number, and the bytes. -/
abbrev Owned := Nat × Blk

/-- The cache and its vCPUs. `given` and `published` are the proofs' own books: the chunks and the blocks in
the regions that hold code, each with the vCPU it was given to or that published it. -/
structure Cache where
  regions : regions.Regions
  /-- The chunk each vCPU fills. -/
  own : Nat → chunks.Chunk
  given : List Owned
  published : List Owned

/-- One vCPU's chunk is replaced. -/
def Cache.setOwn (c : Cache) (cpu : Nat) (k : chunks.Chunk) : Nat → chunks.Chunk :=
  fun v => if v = cpu then k else c.own v

/-- What the vCPUs do, each step by itself. -/
inductive Act where
  /-- The vCPU asks for a chunk for a block, and fills that one from now on if it gets it. -/
  | Take (cpu : Nat) (len : U32)
  /-- The vCPU places a block in its chunk, keeps the place and publishes the block. -/
  | Publish (cpu : Nat) (len : U32)
  /-- The vCPU places a block and doesn't publish it. -/
  | Drop (cpu : Nat) (len : U32)
  /-- The oldest region is emptied, and with it each vCPU's chunk whose next block would go there. Any
  `others` may be emptied too, such as a chunk that ended just where that region does. -/
  | Evict (others : Nat → Bool)

def Cache.step (c : Cache) : Act → Result Cache
  | .Take cpu len => do
    let (t, s) ← chunks.Regions.chunk c.regions len
    match t with
    | .Chunk k => do
      let n ← k.left
      ok { regions := s, own := c.setOwn cpu k, given := c.given ++ [(cpu, (k.next, n))], published := c.published }
    | _ => ok { c with regions := s }
  | .Publish cpu len => do
    let p ← (c.own cpu).place len
    match p with
    | some a => do
      let k ← (c.own cpu).keep len
      ok { c with own := c.setOwn cpu k, published := c.published ++ [(cpu, (a, len))] }
    | none => ok c
  | .Drop cpu len => do
    let _ ← (c.own cpu).place len
    ok c
  | .Evict others => do
    let (r, s) ← c.regions.evict
    let stays := fun (o : Owned) => decide (o.2.1.val / c.regions.size.val ≠ r.val)
    ok { regions := s
         own := fun v =>
           if (c.own v).next.val / c.regions.size.val = r.val ∨ others v = true then chunks.Chunk.EMPTY else c.own v
         given := c.given.filter stays
         published := c.published.filter stays }

def Cache.run : List Act → Cache → Result Cache
  | [], c => ok c
  | act :: acts, c => do
    let c ← c.step act
    Cache.run acts c

/-- Block `b` lies in `g`, which is the same vCPU's. -/
def LiesIn (b g : Owned) : Prop :=
  g.1 = b.1 ∧ g.2.1.val ≤ b.2.1.val ∧ b.2.1.val + b.2.2.val ≤ g.2.1.val + g.2.2.val

/-- What holds of every reachable cache. -/
structure Sound (c : Cache) : Prop where
  held : Inv c.regions (c.given.map Prod.snd)
  aligned : Aligned c.regions (c.given.map Prod.snd)
  wf : ∀ v, ChunkWf (c.own v)
  /-- What is left of a vCPU's chunk is the end of one it was given. -/
  rest : ∀ v, (c.own v).next.val < (c.own v).end.val →
    ∃ g ∈ c.given, g.1 = v ∧ g.2.1.val ≤ (c.own v).next.val ∧ (c.own v).end.val = g.2.1.val + g.2.2.val
  lies : ∀ b ∈ c.published, 0 < b.2.2.val ∧ ∃ g ∈ c.given, LiesIn b g
  /-- No block is in what is left of any vCPU's chunk. -/
  free : ∀ b ∈ c.published, ∀ v, (c.own v).next.val < (c.own v).end.val →
    b.2.1.val + b.2.2.val ≤ (c.own v).next.val ∨ (c.own v).end.val ≤ b.2.1.val
  apart : c.published.Pairwise fun a b => Apart a.2 b.2

/-- Held chunks share no byte. -/
theorem Sound.given_apart {c : Cache} (h : Sound c) : c.given.Pairwise fun a b => Apart a.2 b.2 := by
  have := h.held.order.imp_of_mem fun ha hb hab =>
    before_apart c.regions _ _ (h.held.inside _ ha) (h.held.inside _ hb) hab
  exact List.pairwise_map.1 this

/-- Two chunks given to different vCPUs share no byte. -/
theorem Sound.owners_apart {c : Cache} (h : Sound c) {a b : Owned} (ha : a ∈ c.given) (hb : b ∈ c.given)
    (hne : a.1 ≠ b.1) : Apart a.2 b.2 := by
  have : ∀ (l : List Owned), l.Pairwise (fun a b => Apart a.2 b.2) → a ∈ l → b ∈ l → Apart a.2 b.2 := by
    intro l hl
    induction hl with
    | nil => simp
    | cons h1 _ ih =>
      intro ha hb
      rcases List.mem_cons.1 ha with rfl | ha'
      · rcases List.mem_cons.1 hb with rfl | hb'
        · exact absurd rfl hne
        · exact h1 _ hb'
      · rcases List.mem_cons.1 hb with rfl | hb'
        · exact (h1 _ ha').symm
        · exact ih ha' hb'
  exact this _ h.given_apart ha hb

/-- Bytes of a block that is inside a region are in the region where it starts. -/
theorem region_same (z : Nat) (b : Blk) (hin : b.1.val % z + b.2.val ≤ z) (a : Nat) (h1 : b.1.val ≤ a)
    (h2 : a < b.1.val + b.2.val) : a / z = b.1.val / z := by
  have hd := Nat.div_add_mod b.1.val z
  rw [Nat.mul_comm] at hd
  have hq := at_div (b.1.val / z) z (b.1.val % z + (a - b.1.val)) (by omega)
  rwa [show b.1.val / z * z + (b.1.val % z + (a - b.1.val)) = a by omega] at hq

theorem take_sound (c : Cache) (cpu : Nat) (len : U32) (h : Sound c) :
    c.step (.Take cpu len) ⦃ c' => c'.regions.size = c.regions.size ∧ Sound c' ⦄ := by
  simp only [Cache.step]
  step with chunk_spec c.regions _ len h.held as ⟨t, s, hz, _, ht⟩
  cases t with
  | Full => rw [ht.1, spec_ok]; exact ⟨rfl, h⟩
  | Never => rw [ht, spec_ok]; exact ⟨rfl, h⟩
  | Chunk k =>
    obtain ⟨hk, _, n, he, hn0, _, _, _, hinv, hal⟩ := ht
    simp only
    step with chunk_left_spec k hk as ⟨n', hn'⟩
    have : n' = n := UScalar.eq_of_val_eq (by omega)
    subst this
    have hmap : (c.given ++ [(cpu, (k.next, n'))]).map Prod.snd = c.given.map Prod.snd ++ [(k.next, n')] := by simp
    have hnew : ∀ g ∈ c.given, Apart g.2 (k.next, n') := by
      intro g hg
      have hg' : g.2 ∈ c.given.map Prod.snd := List.mem_map_of_mem hg
      exact before_apart s _ _ (hinv.inside _ (List.mem_append_left _ hg')) (hinv.inside _ (by simp))
        ((List.pairwise_append.1 hinv.order).2.2 _ hg' _ (by simp))
    refine ⟨hz, ⟨by rw [hmap]; exact hinv, by rw [hmap]; exact hal h.aligned, ?_, ?_, ?_, ?_, h.apart⟩⟩
    · intro v
      simp only [Cache.setOwn]
      split
      · exact hk
      · exact h.wf v
    · intro v
      simp only [Cache.setOwn]
      split
      · rename_i e
        intro _
        exact ⟨(cpu, (k.next, n')), by simp, e.symm, le_refl _, he⟩
      · intro hv
        obtain ⟨g, hg, h1⟩ := h.rest v hv
        exact ⟨g, List.mem_append_left _ hg, h1⟩
    · intro b hb
      obtain ⟨h0, g, hg, h1⟩ := h.lies b hb
      exact ⟨h0, g, List.mem_append_left _ hg, h1⟩
    · intro b hb v
      simp only [Cache.setOwn]
      split
      · intro _
        obtain ⟨h0, g, hg, _, h2, h3⟩ := h.lies b hb
        have := hnew g hg
        simp only [Apart] at this
        omega
      · exact h.free b hb v

theorem publish_sound (c : Cache) (cpu : Nat) (len : U32) (h : Sound c) :
    c.step (.Publish cpu len) ⦃ c' => c'.regions.size = c.regions.size ∧ Sound c' ⦄ := by
  simp only [Cache.step]
  step with chunk_place_spec (c.own cpu) len (h.wf cpu) as ⟨p, hp, ha⟩
  cases p with
  | none => rw [spec_ok]; exact ⟨rfl, h⟩
  | some a =>
    obtain ⟨rfl, _, hend⟩ := ha a rfl
    obtain ⟨hl0, hl1⟩ := hp.1 ⟨_, rfl⟩
    simp only
    step with chunk_keep_spec (c.own cpu) len (h.wf cpu) as ⟨k, hk, hke, hk1, hk2, _⟩
    have hk2 := hk2 hl1
    have hroom : (c.own cpu).next.val < (c.own cpu).end.val := by omega
    obtain ⟨g, hg, hgo, hg1, hg2⟩ := h.rest cpu hroom
    refine ⟨h.held, h.aligned, ?_, ?_, ?_, ?_, ?_⟩
    · intro v
      simp only [Cache.setOwn]
      split
      · exact hk
      · exact h.wf v
    · intro v
      simp only [Cache.setOwn]
      split
      · rename_i e
        intro _
        exact ⟨g, hg, hgo.trans e.symm, by omega, by rw [hke]; exact hg2⟩
      · exact h.rest v
    · intro b hb
      rcases List.mem_append.1 hb with hb | hb
      · exact h.lies b hb
      · simp only [List.mem_singleton] at hb
        subst hb
        exact ⟨hl0, g, hg, hgo, hg1, by simp only; omega⟩
    · intro b hb v
      simp only [Cache.setOwn]
      rcases List.mem_append.1 hb with hb | hb
      · split
        · intro _
          have := h.free b hb cpu hroom
          rw [hke]
          omega
        · exact h.free b hb v
      · simp only [List.mem_singleton] at hb
        subst hb
        split
        · intro _
          exact Or.inl hk2
        · rename_i hne
          intro hv
          obtain ⟨g', hg', hgo', h1, h2⟩ := h.rest v hv
          have := h.owners_apart hg hg' (by rw [hgo, hgo']; exact fun e => hne e.symm)
          simp only [Apart] at this
          simp only
          omega
    · refine List.pairwise_append.2 ⟨h.apart, by simp, ?_⟩
      intro b hb x hx
      simp only [List.mem_singleton] at hx
      subst hx
      have := h.free b hb cpu hroom
      simp only [Apart]
      omega

theorem evict_sound (c : Cache) (others : Nat → Bool) (h : Sound c) :
    c.step (.Evict others) ⦃ c' => c'.regions.size = c.regions.size ∧ Sound c' ⦄ := by
  simp only [Cache.step]
  have hev := spec_both (evict_spec c.regions _ h.held) (evict_used c.regions h.held.wf)
  step with hev as ⟨r, s, hz, _, gone, kept, he, hgone, hkept, hinv, _, hu⟩
  have hmap : (c.given.filter fun o => decide (o.2.1.val / c.regions.size.val ≠ r.val)).map Prod.snd = kept := by
    have : (c.given.filter fun o => decide (o.2.1.val / c.regions.size.val ≠ r.val)).map Prod.snd =
        (c.given.map Prod.snd).filter fun b => decide (b.1.val / c.regions.size.val ≠ r.val) := by
      rw [List.filter_map]; rfl
    rw [this, he, List.filter_append, List.filter_eq_nil_iff.2 (by simpa using hgone),
      List.filter_eq_self.2 (by simpa using hkept), List.nil_append]
  have inside (g : Owned) (hg : g ∈ c.given) : g.2.1.val % c.regions.size.val + g.2.2.val ≤ c.regions.size.val :=
    (h.held.inside g.2 (List.mem_map_of_mem hg)).2.2.1
  refine ⟨hz, ⟨by simp only [hmap]; exact hinv, ⟨?_, ?_⟩, ?_, ?_, ?_, ?_, h.apart.filter _⟩⟩
  · have := h.aligned.used
    simp only [hz]
    omega
  · intro b hb
    simp only [hmap] at hb
    simp only [hz]
    exact h.aligned.start b (by rw [he]; exact List.mem_append_right _ hb)
  · intro v
    simp only
    split
    · exact empty_wf.1
    · exact h.wf v
  · intro v
    simp only
    split
    · have := empty_wf.2
      omega
    · rename_i hne
      intro hv
      obtain ⟨g, hg, h1, h2, h3⟩ := h.rest v hv
      refine ⟨g, List.mem_filter.2 ⟨hg, ?_⟩, h1, h2, h3⟩
      have := region_same _ g.2 (inside g hg) _ h2 (by omega)
      rw [this] at hne
      simpa using fun e => hne (Or.inl e)
  · intro b hb
    obtain ⟨hb, hstay⟩ := List.mem_filter.1 hb
    obtain ⟨h0, g, hg, h1, h2, h3⟩ := h.lies b hb
    refine ⟨h0, g, List.mem_filter.2 ⟨hg, ?_⟩, h1, h2, h3⟩
    have := region_same _ g.2 (inside g hg) _ h2 (by omega)
    rwa [this] at hstay
  · intro b hb v
    simp only
    split
    · have := empty_wf.2
      omega
    · exact h.free b (List.mem_filter.1 hb).1 v

/-- No step panics, and each leaves a sound cache. -/
theorem step_sound (c : Cache) (a : Act) (h : Sound c) :
    c.step a ⦃ c' => c'.regions.size = c.regions.size ∧ Sound c' ⦄ := by
  cases a with
  | Take cpu len => exact take_sound c cpu len h
  | Publish cpu len => exact publish_sound c cpu len h
  | Evict others => exact evict_sound c others h
  | Drop cpu len =>
    simp only [Cache.step]
    step with chunk_place_spec (c.own cpu) len (h.wf cpu) as ⟨p, _, _⟩
    exact h

theorem steps_sound (acts : List Act) (c : Cache) (h : Sound c) :
    Cache.run acts c ⦃ c' => c'.regions.size = c.regions.size ∧ Sound c' ⦄ := by
  induction acts generalizing c with
  | nil => simp [Cache.run, h]
  | cons a acts ih =>
    unfold Cache.run
    step with step_sound c a h as ⟨c1, hz, h1⟩
    apply spec_mono (ih c1 h1)
    rintro c2 ⟨h2, h3⟩
    exact ⟨h2.trans hz, h3⟩

/-- A new cache of `bytes` bytes whose vCPUs have no chunk yet, after `acts`. -/
def Cache.after (bytes : U32) (acts : List Act) : Result (Option Cache) := do
  let r ← regions.Regions.new bytes
  match r with
  | none => ok none
  | some s => do
    let c ← Cache.run acts { regions := s, own := fun _ => chunks.Chunk.EMPTY, given := [], published := [] }
    ok (some c)

theorem after_sound (bytes : U32) (acts : List Act) :
    Cache.after bytes acts ⦃ r => ∀ c, r = some c → Sound c ∧ 16 * c.regions.size.val ≤ bytes.val ⦄ := by
  unfold Cache.after
  have hnew := spec_both (new_spec bytes) (new_used bytes)
  step with hnew as ⟨r, hr, hu⟩
  cases r with
  | none => simp
  | some s =>
    obtain ⟨hinv, h16, _⟩ := hr
    simp only
    have hused : s.used.val % 65536 = 0 := by rw [hu s rfl]
    have h0 : Sound { regions := s, own := fun _ => chunks.Chunk.EMPTY, given := [], published := [] } :=
      ⟨hinv, ⟨Or.inl hused, by simp⟩, fun _ => empty_wf.1,
        fun _ hv => absurd hv (by have := empty_wf.2; simp only; omega), by simp, by simp, by simp⟩
    step with steps_sound acts _ h0 as ⟨c, hz, h⟩
    intro c' e
    simp only [Option.some.injEq] at e
    subst e
    exact ⟨h, by rw [hz]; exact h16⟩

/-- The numbers of chunks, whatever is taken and evicted from `new` on. `chunk_of` never panics for an offset in
the cache, gives every offset of a chunk the same number, below 16 times `chunks_each` and so below 65,536, and
two chunks that are held at once have different numbers. -/
theorem numbers_spec (bytes : U32) (acts : List Act) :
    Cache.after bytes acts ⦃ r => ∀ c, r = some c →
      (∀ a : U32, a.val < 16 * c.regions.size.val → chunks.Regions.chunk_of c.regions a ⦃ n =>
        chunks.Regions.chunks_each c.regions ⦃ each => n.val < 16 * each.val ∧ 16 * each.val ≤ 65536 ⦄ ∧
        ∀ g ∈ c.given, g.2.1.val ≤ a.val → a.val < g.2.1.val + g.2.2.val →
          n.val = number c.regions.size.val g.2.1.val ⦄) ∧
      c.given.Pairwise fun a b =>
        number c.regions.size.val a.2.1.val ≠ number c.regions.size.val b.2.1.val ⦄ := by
  apply spec_mono (after_sound bytes acts)
  intro r hr c e
  obtain ⟨h, _⟩ := hr c e
  refine ⟨?_, ?_⟩
  · intro a ha
    apply spec_mono (chunk_of_spec c.regions h.held.wf a ha)
    rintro n ⟨hn, hlt⟩
    refine ⟨?_, ?_⟩
    · apply spec_mono (chunks_each_spec c.regions h.held.wf)
      rintro each ⟨he, he'⟩
      exact ⟨by rw [he]; exact hlt, he'⟩
    · intro g hg h1 h2
      have hg' : g.2 ∈ c.given.map Prod.snd := List.mem_map_of_mem hg
      rw [hn]
      exact number_inside c.regions _ h.aligned g.2 hg' (h.held.inside _ hg').2.2.1 _ h1 h2
  · refine h.given_apart.imp_of_mem ?_
    intro a b ha hb hab
    have ha' : a.2 ∈ c.given.map Prod.snd := List.mem_map_of_mem ha
    have hb' : b.2 ∈ c.given.map Prod.snd := List.mem_map_of_mem hb
    exact number_apart c.regions h.held.wf.size0 _ h.aligned _ _ ha' hb' (h.held.inside _ ha').1
      (h.held.inside _ hb').1 hab

/-- The code cache with any number of vCPUs, from `new` on, whatever they take, publish, drop and evict and in
whatever order. Nothing panics, and:
- each published block lies in a chunk that was given to the vCPU that published it,
- each chunk is inside the cache's bytes and inside one region,
- no two held chunks overlap,
- no two published blocks overlap, whoever's they are and whichever chunks they are in,
- what is left of a vCPU's chunk is the end of one it was given, with no block in it. -/
theorem vcpus_spec (bytes : U32) (acts : List Act) :
    Cache.after bytes acts ⦃ r => ∀ c, r = some c →
      (∀ b ∈ c.published, ∃ g ∈ c.given, LiesIn b g) ∧
      (∀ g ∈ c.given, g.2.1.val + g.2.2.val ≤ bytes.val ∧
        g.2.1.val % c.regions.size.val + g.2.2.val ≤ c.regions.size.val) ∧
      (c.given.Pairwise fun a b => Apart a.2 b.2) ∧
      (c.published.Pairwise fun a b => Apart a.2 b.2) ∧
      ∀ v, (c.own v).next.val < (c.own v).end.val →
        (∃ g ∈ c.given, g.1 = v ∧ g.2.1.val ≤ (c.own v).next.val ∧
          (c.own v).end.val = g.2.1.val + g.2.2.val) ∧
        ∀ b ∈ c.published, b.2.1.val + b.2.2.val ≤ (c.own v).next.val ∨ (c.own v).end.val ≤ b.2.1.val ⦄ := by
  apply spec_mono (after_sound bytes acts)
  intro r hr c e
  obtain ⟨h, h16⟩ := hr c e
  refine ⟨fun b hb => (h.lies b hb).2, ?_, h.given_apart, h.apart, fun v hv => ⟨h.rest v hv, fun b hb => h.free b hb v hv⟩⟩
  intro g hg
  obtain ⟨_, h2, h3, _, _⟩ := h.held.inside g.2 (List.mem_map_of_mem hg)
  refine ⟨?_, h3⟩
  have hm := mul_le_15 _ c.regions.size.val h2
  have hd := Nat.div_add_mod g.2.1.val c.regions.size.val
  rw [Nat.mul_comm] at hd
  omega

end simee.x86math
