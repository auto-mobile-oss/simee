/-
Proofs about `crates/emu-blockmath`, the block arithmetic of sparse images and ext4
(docs/verification.md). `Simee/Blockmath/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `emu-sparse`'s `zero_runs` and `emu-ext4`'s formatter, reader and editor run.

A guest writes the images, and a filesystem's superblock, bitmaps and extent trees are whatever
was left there, so no theorem assumes anything of them. The walks (`scan`, `search`, `leaves`)
are the loops the callers write around these functions, stated over the flags and entries they
read.
-/
import Aeneas
import Simee.Blockmath.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.blockmath

/-- `close_run` never panics: a hole exactly from `start` to `e` when that is at least 16 blocks
(65536 bytes), otherwise nothing. -/
@[step]
theorem close_run_spec (start e : U64) :
    close_run start e ⦃ r => match r with
      | .Keep => e.val < start.val ∨ e.val - start.val < 65536
      | .Hole o l => o = start ∧ start.val ≤ e.val ∧ l.val = e.val - start.val ∧ 65536 ≤ l.val ⦄ := by
  unfold close_run
  simp only [MIN_RUN_BLOCKS, BLOCK]
  step*

/-- `bit` never panics: byte `i / 8`, mask `2^(i % 8)`. -/
@[step]
theorem bit_spec (i : U64) :
    bit i ⦃ b => b.byte.val = i.val / 8 ∧ b.mask.val = 2 ^ (i.val % 8) ⦄ := by
  unfold bit
  step*
  have hk : i2.val < 8 := by omega
  have hsz : U8.size = 256 := by simp [U8.size_def, U8.numBits]
  have hp : 2 ^ i2.val < 2 ^ 8 := Nat.pow_lt_pow_right (by decide) hk
  rw [Nat.shiftLeft_eq, one_mul, hsz, Nat.mod_eq_of_lt (by omega)] at i3_post
  refine ⟨i1_post, ?_⟩
  rw [i3_post, i2_post]

/-- Two different bits of a bitmap never share a byte and a mask. -/
theorem bit_injective (i j : Nat) (h : i ≠ j) : i / 8 ≠ j / 8 ∨ 2 ^ (i % 8) ≠ 2 ^ (j % 8) := by
  by_cases hb : i / 8 = j / 8
  · right
    intro hm
    have := Nat.pow_right_injective (le_refl 2) hm
    omega
  · exact Or.inl hb

/-- Every bit of a bitmap of `n` bytes is inside it. -/
theorem bit_inside (i n : Nat) (h : i < 8 * n) : i / 8 < n := by omega

/-- `group_span` never panics or overflows, whatever the superblock says: a group it returns
starts where group `g` starts, holds at least one block and at most a group's, ends inside the
filesystem, and is short only when it is the last. -/
theorem group_span_spec (fdb g pg blocks : U64) :
    group_span fdb g pg blocks ⦃ r => match r with
      | .Past => True
      | .Blocks start count => start.val = fdb.val + g.val * pg.val ∧ 0 < count.val ∧
          count.val ≤ pg.val ∧ start.val + count.val ≤ blocks.val ∧
          (count.val = pg.val ∨ start.val + count.val = blocks.val) ⦄ := by
  unfold group_span
  split
  · simp
  split
  · simp
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  split
  · simp
  have hle : g.val * pg.val ≤ blocks.val - fdb.val := by
    have h1 : g.val ≤ i.val / pg.val := by scalar_tac
    calc g.val * pg.val ≤ i.val / pg.val * pg.val := Nat.mul_le_mul_right _ h1
      _ ≤ i.val := Nat.div_mul_le_self _ _
      _ = blocks.val - fdb.val := by scalar_tac
  step*
  all_goals scalar_tac

/-- `free_run` never panics or overflows: a found run starts `n - 1` blocks before block `i`,
which is free, and extends a run of `n - 1` free blocks; a count grows by one only on a free
block. -/
@[step]
theorem free_run_spec (run i : U64) (free : Bool) (n : U64) :
    free_run run i free n ⦃ r => match r with
      | .Counting r' => r'.val = 0 ∨ (free = true ∧ run.val ≤ i.val ∧ r'.val = run.val + 1)
      | .Found first => free = true ∧ run.val ≤ i.val ∧ run.val + 1 = n.val ∧
          first.val + n.val = i.val + 1 ⦄ := by
  unfold free_run
  have hm : core.num.U64.MAX = 18446744073709551615#u64 := by rfl
  rw [hm]
  step*

/-- `extent_len` never panics: the field, less 32768 for an unwritten extent, never over 32768. -/
@[step]
theorem extent_len_spec (raw : U16) :
    extent_len raw ⦃ r => r.val ≤ 32768 ∧ (raw.val ≤ 32768 → r.val = raw.val) ∧
      (32768 < raw.val → r.val = raw.val - 32768) ⦄ := by
  unfold extent_len
  simp only [UNWRITTEN]
  have := raw.hBounds
  step*

/-- `extent_unwritten` holds exactly for length fields over 32768. -/
@[step]
theorem extent_unwritten_spec (raw : U16) :
    extent_unwritten raw ⦃ r => r = true ↔ 32768 < raw.val ⦄ := by
  unfold extent_unwritten
  simp only [UNWRITTEN]
  step*

/-- `extent_start` never overflows: the 48-bit block number the two fields make. -/
@[step]
theorem extent_start_spec (hi : U16) (lo : U32) :
    extent_start hi lo ⦃ r => r.val = hi.val * 4294967296 + lo.val ⦄ := by
  unfold extent_start
  have := hi.hBounds
  have := lo.hBounds
  step*

/-- `leaf_run` never panics or overflows: an accepted entry starts at or after `next`, is 1 to
32768 blocks long, and maps no block past the filesystem's end. -/
@[step]
theorem leaf_run_spec (next : U64) (logical : U32) (raw hi : U16) (lo : U32) (blocks : U64) :
    leaf_run next logical raw hi lo blocks ⦃ r => match r with
      | .Corrupt => True
      | .Run l p len => l.val = logical.val ∧ next.val ≤ l.val ∧ 0 < len.val ∧ len.val ≤ 32768 ∧
          (p.val = 0 ∨ p.val + len.val ≤ blocks.val) ⦄ := by
  unfold leaf_run
  step*
  have hl : logical1.val = logical.val := by
    simp [logical1_post, UScalar.cast_val_eq]
    scalar_tac
  scalar_tac

/-! ## The zero-run scan -/

/-- What a punch adds to the list of holes. -/
def holes : Punch → List (U64 × U64)
  | .Keep => []
  | .Hole o l => [(o, l)]

/-- `zero_runs`'s walk: one zero flag per whole block from offset `pos`, then the open run closed
where the whole blocks end. -/
def scan (run : Option U64) (pos : U64) : List Bool → Result (List (U64 × U64))
  | [] => match run with
    | none => ok []
    | some s => do let p ← close_run s pos; ok (holes p)
  | z :: zs => do
    let (run', p) ← scan_block run pos z
    let pos' ← pos + 4096#u64
    let rest ← scan run' pos' zs
    ok (holes p ++ rest)

/-- A byte in block `k` of the rest of the scan is in block `k + 1` of the whole. -/
theorem block_later (z : Bool) (zs : List Bool) (pos p k : Nat) (hk : k < zs.length)
    (hz : zs[k]? = some true) (h1 : pos + 4096 + 4096 * k ≤ p) (h2 : p < pos + 4096 + 4096 * k + 4096) :
    ∃ k, k < zs.length + 1 ∧ (z :: zs)[k]? = some true ∧ pos + 4096 * k ≤ p ∧
      p < pos + 4096 * k + 4096 :=
  ⟨k + 1, by omega, by simpa using hz, by omega, by omega⟩

/-- A byte in the scan's first block, when that block is zero. -/
theorem block_first (z : Bool) (zs : List Bool) (pos p : Nat) (hz : z = true) (h1 : pos ≤ p)
    (h2 : p < pos + 4096) :
    ∃ k, k < zs.length + 1 ∧ (z :: zs)[k]? = some true ∧ pos + 4096 * k ≤ p ∧
      p < pos + 4096 * k + 4096 :=
  ⟨0, by omega, by simp [hz], by omega, by omega⟩

/-- The scan never fails while its offsets fit in a `u64`, punches only runs of at least 16
blocks, and every byte it punches is in the run open when it started, or in a block flagged
zero. -/
theorem scan_spec (zs : List Bool) (run : Option U64) (pos : U64)
    (hrun : ∀ s, run = some s → s.val ≤ pos.val)
    (hfit : pos.val + 4096 * zs.length ≤ 18446744073709551615) :
    scan run pos zs ⦃ r => ∀ h ∈ r, 65536 ≤ h.2.val ∧ ∀ p, h.1.val ≤ p → p < h.1.val + h.2.val →
      (∃ s, run = some s ∧ s.val ≤ p ∧ p < pos.val) ∨
      (∃ k, k < zs.length ∧ zs[k]? = some true ∧ pos.val + 4096 * k ≤ p ∧
        p < pos.val + 4096 * k + 4096) ⦄ := by
  induction zs generalizing run pos with
  | nil =>
    cases run with
    | none => simp [scan]
    | some s =>
      unfold scan
      step as ⟨q, hq⟩
      cases q with
      | Keep => simp [holes]
      | Hole o l =>
        obtain ⟨h0, h1, h2, h3⟩ := hq
        subst h0
        simp only [holes, List.mem_singleton, forall_eq]
        refine ⟨h3, fun p hp1 hp2 => Or.inl ⟨_, rfl, hp1, by omega⟩⟩
  | cons z zs ih =>
    simp only [List.length_cons] at hfit ⊢
    have later := fun p k hk hz h1 h2 => block_later z zs pos.val p k hk hz h1 h2
    have first := fun hz p h1 h2 => block_first z zs pos.val p hz h1 h2
    unfold scan
    cases run with
    | none =>
      cases z with
      | false =>
        simp only [scan_block, Bool.false_eq_true, reduceIte]
        step as ⟨pos', hpos'⟩
        have h := ih none pos' (by simp) (by omega)
        step with h as ⟨rest, hrest⟩
        simp only [holes, List.nil_append]
        intro hh hm
        obtain ⟨h1, h2⟩ := hrest hh hm
        refine ⟨h1, fun p hp1 hp2 => ?_⟩
        rcases h2 p hp1 hp2 with ⟨s, hs, _⟩ | ⟨k, hk, hz, hk1, hk2⟩
        · simp at hs
        · exact Or.inr (later p k hk hz (by omega) (by omega))
      | true =>
        simp only [scan_block, reduceIte]
        step as ⟨pos', hpos'⟩
        have h := ih (some pos) pos' (by simp; omega) (by omega)
        step with h as ⟨rest, hrest⟩
        simp only [holes, List.nil_append]
        intro hh hm
        obtain ⟨h1, h2⟩ := hrest hh hm
        refine ⟨h1, fun p hp1 hp2 => ?_⟩
        rcases h2 p hp1 hp2 with ⟨s, hs, hs1, hs2⟩ | ⟨k, hk, hz, hk1, hk2⟩
        · simp at hs; subst hs
          exact Or.inr (first rfl p hs1 (by omega))
        · exact Or.inr (later p k hk hz (by omega) (by omega))
    | some s =>
      have hs := hrun s rfl
      cases z with
      | false =>
        simp only [scan_block, Bool.false_eq_true, reduceIte]
        step as ⟨q, hq⟩
        step as ⟨pos', hpos'⟩
        have h := ih none pos' (by simp) (by omega)
        step with h as ⟨rest, hrest⟩
        intro hh hm
        rcases List.mem_append.1 hm with hm | hm
        · cases q with
          | Keep => simp [holes] at hm
          | Hole o l =>
            obtain ⟨h0, _, h2, h3⟩ := hq
            simp only [holes, List.mem_singleton] at hm
            subst hm h0
            exact ⟨h3, fun p hp1 hp2 => Or.inl ⟨_, rfl, hp1, by simp at hp2; omega⟩⟩
        · obtain ⟨h1, h2⟩ := hrest hh hm
          refine ⟨h1, fun p hp1 hp2 => ?_⟩
          rcases h2 p hp1 hp2 with ⟨s, hs, _⟩ | ⟨k, hk, hz, hk1, hk2⟩
          · simp at hs
          · exact Or.inr (later p k hk hz (by omega) (by omega))
      | true =>
        simp only [scan_block, reduceIte]
        step as ⟨pos', hpos'⟩
        have h := ih (some s) pos' (by simp; omega) (by omega)
        step with h as ⟨rest, hrest⟩
        simp only [holes, List.nil_append]
        intro hh hm
        obtain ⟨h1, h2⟩ := hrest hh hm
        refine ⟨h1, fun p hp1 hp2 => ?_⟩
        rcases h2 p hp1 hp2 with ⟨s', hs', hs1, hs2⟩ | ⟨k, hk, hz, hk1, hk2⟩
        · simp at hs'; subst hs'
          by_cases hp : p < pos.val
          · exact Or.inl ⟨_, rfl, hs1, hp⟩
          · exact Or.inr (first rfl p (by omega) (by omega))
        · exact Or.inr (later p k hk hz (by omega) (by omega))

/-- `zero_runs` from a file's start: every hole it punches is at least 16 blocks long and every
byte in it is in a block it read as all zero. -/
theorem scan_zero_only (zs : List Bool) (hfit : 4096 * zs.length ≤ 18446744073709551615) :
    scan none 0#u64 zs ⦃ r => ∀ h ∈ r, 65536 ≤ h.2.val ∧ ∀ p, h.1.val ≤ p → p < h.1.val + h.2.val →
      ∃ k, k < zs.length ∧ zs[k]? = some true ∧ 4096 * k ≤ p ∧ p < 4096 * k + 4096 ⦄ := by
  apply WP.spec_mono (scan_spec zs none 0#u64 (by simp) (by simpa using hfit))
  intro r hr h hh
  obtain ⟨h1, h2⟩ := hr h hh
  refine ⟨h1, fun p hp1 hp2 => ?_⟩
  rcases h2 p hp1 hp2 with ⟨s, hs, _⟩ | ⟨k, hk, hz, hk1, hk2⟩
  · simp at hs
  · exact ⟨k, hk, hz, by simpa using hk1, by simpa using hk2⟩

/-! ## The free-block search -/

/-- `alloc_blocks`'s search through one group: bit `i` onward of `bits` (true when free), with
`fuel` blocks left in the group. -/
def search (bits : List Bool) (n : U64) (run i : U64) : Nat → Result (Option U64)
  | 0 => ok none
  | fuel + 1 => do
    let q ← free_run run i (bits.getD i.val false) n
    match q with
    | FreeRun.Found first => ok (some first)
    | FreeRun.Counting r => do
      let i' ← i + 1#u64
      search bits n r i' fuel

/-- The search never fails, and the first block it finds starts `n` free blocks, all before the
group's end. -/
theorem search_spec (bits : List Bool) (n : U64) (fuel : Nat) (run i : U64)
    (hrun : run.val ≤ i.val) (hfree : ∀ k, i.val - run.val ≤ k → k < i.val → bits.getD k false = true)
    (hfit : i.val + fuel ≤ 18446744073709551615) :
    search bits n run i fuel ⦃ r => ∀ first, r = some first → first.val + n.val ≤ i.val + fuel ∧
      ∀ k, first.val ≤ k → k < first.val + n.val → bits.getD k false = true ⦄ := by
  induction fuel generalizing run i with
  | zero => simp [search]
  | succ fuel ih =>
    unfold search
    step as ⟨q, hq⟩
    cases q with
    | Found first =>
      obtain ⟨hf, hr, hn, h1⟩ := hq
      simp only [WP.spec_ok, Option.some.injEq, forall_eq']
      refine ⟨by omega, fun k hk1 hk2 => ?_⟩
      by_cases hk : k < i.val
      · exact hfree k (by omega) hk
      · have : k = i.val := by omega
        subst this
        exact hf
    | Counting r =>
      step as ⟨i', hi'⟩
      have h := ih r i' (by
          rcases hq with h0 | ⟨_, _, h1⟩ <;> omega) (by
          intro k hk1 hk2
          rcases hq with h0 | ⟨hf, hr, h1⟩
          · omega
          · by_cases hk : k < i.val
            · exact hfree k (by omega) hk
            · have : k = i.val := by omega
              subst this
              exact hf) (by omega)
      step with h as ⟨res, hres⟩
      rename_i first hfirst
      obtain ⟨h1, h2⟩ := hres first hfirst
      exact ⟨by omega, h2⟩

/-! ## Extent tree leaves -/

/-- An extent walk's leaf entries, in order, as `walk` and `extents` read them: the runs, or none
when an entry is refused. -/
def leaves (blocks next : U64) : List (U32 × U16 × U16 × U32) → Result (Option (List (U64 × U64 × U64)))
  | [] => ok (some [])
  | (l, raw, hi, lo) :: es => do
    let q ← leaf_run next l raw hi lo blocks
    match q with
    | LeafRun.Corrupt => ok none
    | LeafRun.Run lg p len => do
      let next' ← lg + len
      let rest ← leaves blocks next' es
      match rest with
      | none => ok none
      | some rest => ok (some ((lg, p, len) :: rest))

/-- The walk never fails, and the runs it accepts start at or after `next`, map blocks only inside
the filesystem, and never overlap: each ends before the next one starts. -/
theorem leaves_spec (blocks : U64) (es : List (U32 × U16 × U16 × U32)) (next : U64) :
    leaves blocks next es ⦃ r => ∀ out, r = some out →
      (∀ x ∈ out, next.val ≤ x.1.val ∧ (x.2.1.val = 0 ∨ x.2.1.val + x.2.2.val ≤ blocks.val)) ∧
      out.Pairwise (fun a b => a.1.val + a.2.2.val ≤ b.1.val) ⦄ := by
  induction es generalizing next with
  | nil => simp [leaves]
  | cons e es ih =>
    obtain ⟨l, raw, hi, lo⟩ := e
    unfold leaves
    step as ⟨q, hq⟩
    cases q with
    | Corrupt => simp
    | Run lg p len =>
      obtain ⟨hl, hn, h0, hlen, hp⟩ := hq
      have := l.hBounds
      step as ⟨next', hnext'⟩
      have h := ih next'
      step with h as ⟨res, hres⟩
      cases res with
      | none => simp
      | some rest =>
        simp only [WP.spec_ok, Option.some.injEq, forall_eq']
        obtain ⟨h1, h2⟩ := hres rest rfl
        refine ⟨?_, ?_⟩
        · intro x hx
          rcases List.mem_cons.1 hx with rfl | hx
          · exact ⟨hn, hp⟩
          · have := h1 x hx
            exact ⟨by omega, this.2⟩
        · refine List.Pairwise.cons (fun y hy => ?_) h2
          have := h1 y hy
          dsimp only
          omega

end simee.blockmath
