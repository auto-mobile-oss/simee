/-
Proofs about `crates/emu-erofsmath`, the address arithmetic of EROFS editing (docs/verification.md).
`Simee/Erofsmath/Code/` is Aeneas's translation of that crate: scripts/verify.sh regenerates it and
fails when the committed copy is stale, so these theorems are about the code `emu-ext4`'s `erofs`
editor runs.

The image is whatever its author left, so no theorem assumes anything of a superblock field, an
inode number, a size or a directory entry. Each is stated with Aeneas's `⦃ ⦄` triple: the function
returns (no panic, overflow or division by zero) and its result satisfies the postcondition.
-/
import Aeneas
import Simee.Erofsmath.Code.Funs

open Aeneas Aeneas.Std Result

namespace simee.erofsmath

/-- A `u64` is below 2^64. -/
theorem u64_lt (a : U64) : a.val < 2 ^ 64 := by
  have := a.hBounds
  simp only [UScalarTy.U64_numBits_eq] at this
  omega

/-- `block_size`: 2^bits for the block sizes edited (4 to 64 KiB), nothing for any other. -/
@[step]
theorem block_size_spec (bits : U8) :
    block_size bits ⦃ r => match r with
      | some b => 12 ≤ bits.val ∧ bits.val ≤ 16 ∧ b.val = 2 ^ bits.val
      | none => bits.val < 12 ∨ 16 < bits.val ⦄ := by
  unfold block_size
  have := bits.hBounds
  split <;> simp_all <;>
    first
    | exact ⟨by decide, by decide, by decide⟩
    | (rename_i h1 h2 h3 h4 h5
       change ¬ bits.val = 12 at h1
       change ¬ bits.val = 13 at h2
       change ¬ bits.val = 14 at h3
       change ¬ bits.val = 15 at h4
       change ¬ bits.val = 16 at h5
       omega)

/-- `ceil_div` never panics, even for a block of 0, and is the least multiple of `block` at or
above `x`. -/
@[step]
theorem ceil_div_spec (x block : U64) :
    ceil_div x block ⦃ r => 0 < block.val →
      x.val ≤ r.val * block.val ∧ r.val * block.val < x.val + block.val ⦄ := by
  unfold ceil_div
  by_cases h0 : block = 0#u64
  · simp [h0]
  · simp only [h0, reduceIte]
    have hb : 0 < block.val := by scalar_tac
    have hd := Nat.div_add_mod x.val block.val
    have hm := Nat.mod_lt x.val hb
    have hle : x.val / block.val * block.val ≤ x.val := Nat.div_mul_le_self _ _
    have hc : block.val * (x.val / block.val) = x.val / block.val * block.val := Nat.mul_comm _ _
    step as ⟨q, hq⟩
    step as ⟨i, hi⟩
    split
    · simp only [WP.spec_ok]
      intro _
      have : i.val = 0 := by scalar_tac
      rw [hq]
      omega
    · rename_i hne
      have hi0 : x.val % block.val ≠ 0 := by
        intro h; apply hne; scalar_tac
      have h2 : 2 ≤ block.val := by omega
      have hq2 : q.val * 2 ≤ q.val * block.val := Nat.mul_le_mul_left _ h2
      have hqle : q.val * block.val ≤ x.val := by rw [hq]; exact hle
      have hmax : q.val + 1 ≤ U64.max := by
        have := u64_lt x
        simp only [U64.max, U64.numBits_def, UScalarTy.U64_numBits_eq]
        omega
      step as ⟨r, hr⟩
      have e : (q.val + 1) * block.val = q.val * block.val + block.val := by
        rw [Nat.add_mul, Nat.one_mul]
      rw [hr, e]
      rw [hq] at hqle ⊢
      omega

/-- `2 ^ bits` is between 4096 and 65536 for the block sizes edited. -/
theorem pow_bounds (bits : Nat) (h1 : 12 ≤ bits) (h2 : bits ≤ 16) : 4096 ≤ 2 ^ bits ∧ 2 ^ bits ≤ 65536 := by
  constructor
  · calc 4096 = 2 ^ 12 := by norm_num
      _ ≤ 2 ^ bits := Nat.pow_le_pow_right (by norm_num) h1
  · calc 2 ^ bits ≤ 2 ^ 16 := Nat.pow_le_pow_right (by norm_num) h2
      _ = 65536 := by norm_num

/-- `layout` never panics or overflows, whatever the superblock says. A superblock it accepts has
a block size of 4 to 64 KiB, blocks that end inside the image and a metadata area that starts
inside it. The shared xattr area is where its block says. New blocks start at or past both the
filesystem's end and the free range's start, less than a block past the later of them, and end
inside the image and the free range. -/
@[step]
theorem layout_spec (bits : U8) (blocks meta_blk xattr_blk : U32) (len free_start free_end : U64) :
    layout bits blocks meta_blk xattr_blk len free_start free_end ⦃ r => match r with
      | none => True
      | some l => 12 ≤ bits.val ∧ bits.val ≤ 16 ∧ l.block.val = 2 ^ bits.val ∧
          l.meta.val = meta_blk.val * l.block.val ∧ l.xattr_area.val = xattr_blk.val * l.block.val ∧
          blocks.val * l.block.val ≤ len.val ∧ l.meta.val < len.val ∧
          blocks.val * l.block.val ≤ l.next.val * l.block.val ∧
          free_start.val ≤ l.next.val * l.block.val ∧
          l.next.val * l.block.val < max free_start.val (blocks.val * l.block.val) + l.block.val ∧
          l.end.val * l.block.val ≤ len.val ∧ l.end.val * l.block.val ≤ free_end.val ⦄ := by
  unfold layout
  step as ⟨o, ho⟩
  split
  · simp
  · rename_i b hb
    obtain ⟨h1, h2, h3⟩ := ho
    have hp := pow_bounds bits.val h1 h2
    have hbpos : 0 < hb.val := by omega
    step*
    have hi : i.val = blocks.val := by simp [i_post, UScalar.cast_val_eq]; scalar_tac
    have hi1 : i1.val = meta_blk.val := by simp [i1_post, UScalar.cast_val_eq]; scalar_tac
    have hi2 : i2.val = xattr_blk.val := by simp [i2_post, UScalar.cast_val_eq]; scalar_tac
    rw [hi] at fs_end_post
    rw [hi1] at meta_post
    rw [hi2] at xattr_area_post
    split
    all_goals step*
    all_goals split
    all_goals step as ⟨e, he⟩
    all_goals
      have hn := next_post hbpos
      have hd1 := Nat.div_mul_le_self free_end.val hb.val
      have hd2 := Nat.div_mul_le_self len.val hb.val
      refine ⟨h1, h2, h3, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
      all_goals scalar_tac

/-- `inode_at` never panics or overflows, even for an inode number at the end of the address
space. It gives `meta + 32 * nid` exactly when an inode header of up to 64 bytes there ends inside
the image. -/
@[step]
theorem inode_at_spec (nid mt len : U64) :
    inode_at nid mt len ⦃ r => match r with
      | some a => a.val = nid.val * 32 + mt.val ∧ a.val + 64 ≤ len.val
      | none => len.val < nid.val * 32 + mt.val + 64 ⦄ := by
  unfold inode_at SLOT MAX_HEAD
  have hl := u64_lt len
  step as ⟨o, ho⟩
  rcases o with _ | o1
  · simp only [WP.spec_ok]
    scalar_tac
  · step as ⟨o2, ho2⟩
    rcases o2 with _ | a
    · simp only [WP.spec_ok]
      scalar_tac
    · step as ⟨o3, ho3⟩
      rcases o3 with _ | e
      · simp only [WP.spec_ok]
        scalar_tac
      · simp only at ho ho2 ho3
        by_cases h : e ≤ len
        · simp only [h, reduceIte, WP.spec_ok]
          scalar_tac
        · simp only [h, reduceIte, WP.spec_ok]
          scalar_tac

/-- `new_nid` never panics or overflows: the number it gives is the slot, counted from the
metadata area, at which block `at` starts. -/
@[step]
theorem new_nid_spec (a block mt : U64) :
    new_nid a block mt ⦃ r => match r with
      | some n => n.val * 32 + mt.val = a.val * block.val
      | none => True ⦄ := by
  unfold new_nid SLOT
  step as ⟨o, ho⟩
  rcases o with _ | o1
  · simp only [WP.spec_ok]
  · simp only at ho
    by_cases h : o1 < mt
    · simp only [h, reduceIte, WP.spec_ok]
    · simp only [h, reduceIte]
      step as ⟨d, hd⟩
      step as ⟨m, hm⟩
      split
      · simp only [WP.spec_ok]
      · step as ⟨q, hq⟩
        have := Nat.div_add_mod d.val 32
        have hm0 : d.val % 32 = 0 := by scalar_tac
        scalar_tac

/-- A number `new_nid` gave names the new inode where it was put: `inode_at` finds its block, as
long as the header ends inside the image. -/
theorem new_nid_found (nid mt len : U64) (x : Nat) (h : nid.val * 32 + mt.val = x) (hl : x + 64 ≤ len.val) :
    inode_at nid mt len ⦃ r => ∃ a, r = some a ∧ a.val = x ⦄ := by
  have := inode_at_spec nid mt len
  step as ⟨r, hr⟩
  rcases r with _ | a
  · simp only at hr
    omega
  · simp only at hr
    exact ⟨a, rfl, by omega⟩

/-- `read_range` never panics or overflows: it gives the range's end exactly when all of it is
inside the image. -/
@[step]
theorem read_range_spec (off n len : U64) :
    read_range off n len ⦃ r => match r with
      | some e => e.val = off.val + n.val ∧ e.val ≤ len.val
      | none => len.val < off.val + n.val ⦄ := by
  unfold read_range
  have hl := u64_lt len
  step as ⟨o, ho⟩
  rcases o with _ | e
  · simp only [WP.spec_ok]
    scalar_tac
  · simp only at ho
    by_cases h : e ≤ len
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac

/-- `block_range` never panics or overflows: the first and last block of a non-empty range, and
every byte of the range is in one of the blocks between them. -/
@[step]
theorem block_range_spec (off n block : U64) :
    block_range off n block ⦃ r => match r with
      | some (f, l) => 0 < n.val ∧ 0 < block.val ∧ f.val = off.val / block.val ∧
          l.val = (off.val + n.val - 1) / block.val ∧ f.val ≤ l.val ∧
          ∀ q, q < n.val → f.val ≤ (off.val + q) / block.val ∧ (off.val + q) / block.val ≤ l.val
      | none => n.val = 0 ∨ block.val = 0 ∨ 2 ^ 64 ≤ off.val + n.val ⦄ := by
  unfold block_range
  by_cases hn : n = 0#u64
  · simp [hn]
  · by_cases hb : block = 0#u64
    · simp [hn, hb]
    · simp only [hn, hb, reduceIte]
      have hn' : 0 < n.val := by scalar_tac
      have hb' : 0 < block.val := by scalar_tac
      step as ⟨i, hi⟩
      step as ⟨o, ho⟩
      rcases o with _ | e
      · simp only [WP.spec_ok]
        scalar_tac
      · simp only at ho
        step as ⟨f, hf⟩
        step as ⟨l, hl⟩
        refine ⟨hn', hb', hf, ?_, ?_, ?_⟩
        · rw [hl]; congr 1; scalar_tac
        · rw [hf, hl]
          apply Nat.div_le_div_right
          scalar_tac
        · intro q hq
          rw [hf, hl]
          constructor
          · apply Nat.div_le_div_right; omega
          · apply Nat.div_le_div_right; scalar_tac

/-- `staged_piece` never panics or overflows. A piece it gives is non-empty and inside both the
read's `n` bytes and block `b`, and it joins the same bytes: byte `within` of the block is byte
`at` of the read. -/
@[step]
theorem staged_piece_spec (b off n block : U64) :
    staged_piece b off n block ⦃ r => match r with
      | some p => 0 < p.len.val ∧ p.at.val + p.len.val ≤ n.val ∧ p.within.val + p.len.val ≤ block.val ∧
          b.val * block.val + p.within.val = off.val + p.at.val
      | none => True ⦄ := by
  unfold staged_piece
  step as ⟨o, ho⟩
  rcases o with _ | s
  · simp only [WP.spec_ok]
  · step as ⟨o1, ho1⟩
    rcases o1 with _ | s1
    · simp only [WP.spec_ok]
    · step as ⟨o2, ho2⟩
      rcases o2 with _ | e
      · simp only [WP.spec_ok]
      · simp only at ho ho1 ho2
        dsimp only
        split <;> split
        all_goals step*
        all_goals scalar_tac

/-- Every byte of a read is in a block `staged_piece` gives a piece of: the pieces of the blocks
`block_range` names cover the read. -/
theorem staged_piece_covers (b off n block : U64) (q : Nat) (hq : q < n.val) (hb : 0 < block.val)
    (hbq : b.val = (off.val + q) / block.val) (hfit : off.val + n.val + block.val ≤ U64.max) :
    staged_piece b off n block ⦃ r =>
      ∃ p, r = some p ∧ p.at.val ≤ q ∧ q < p.at.val + p.len.val ⦄ := by
  have hbd := Nat.div_add_mod (off.val + q) block.val
  have hm := Nat.mod_lt (off.val + q) hb
  have hc : block.val * ((off.val + q) / block.val) = (off.val + q) / block.val * block.val := Nat.mul_comm _ _
  have hmax : off.val + n.val + block.val ≤ U64.max := hfit
  unfold staged_piece
  step as ⟨o, ho⟩
  rcases o with _ | s
  · simp only [WP.spec_ok]
    rw [hbq] at ho
    simp at ho
    scalar_tac
  · step as ⟨o1, ho1⟩
    rcases o1 with _ | s1
    · simp only [WP.spec_ok]
      scalar_tac
    · step as ⟨o2, ho2⟩
      rcases o2 with _ | e
      · simp only [WP.spec_ok]
        scalar_tac
      · simp only at ho ho1 ho2
        have hs : s.val = b.val * block.val := by scalar_tac
        have hs2 : s.val ≤ off.val + q := by rw [hbq] at hs; omega
        have hs3 : off.val + q < s.val + block.val := by rw [hbq] at hs; omega
        dsimp only
        split <;> split
        all_goals step*
        all_goals refine ⟨_, rfl, ?_, ?_⟩
        all_goals scalar_tac

/-- `write_piece` never panics or overflows. A piece it gives is non-empty and inside one block
that lies wholly inside the image, starts at the cursor (`off + pos`) and stays within the bytes
left to write; it either ends the data or fills the block to its end, so the next piece starts at
the next block. -/
@[step]
theorem write_piece_spec (off pos total block len : U64) :
    write_piece off pos total block len ⦃ r => match r with
      | some p => pos.val < total.val ∧ 0 < block.val ∧ 0 < p.len.val ∧ p.within.val + p.len.val ≤ block.val ∧
          p.len.val ≤ total.val - pos.val ∧ p.block.val * block.val + p.within.val = off.val + pos.val ∧
          (p.block.val + 1) * block.val ≤ len.val ∧
          (p.len.val = total.val - pos.val ∨ p.within.val + p.len.val = block.val)
      | none => block.val = 0 ∨ total.val ≤ pos.val ∨ U64.max < off.val + pos.val ∨
          len.val < ((off.val + pos.val) / block.val + 1) * block.val ⦄ := by
  unfold write_piece
  by_cases hb : block = 0#u64
  · simp [hb]
  · by_cases hp : pos ≥ total
    · simp only [hb, hp, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [hb, hp, reduceIte]
      have hb' : 0 < block.val := by scalar_tac
      step as ⟨o, ho⟩
      rcases o with _ | a
      · simp only [WP.spec_ok]
        scalar_tac
      · simp only at ho
        step as ⟨b, hbq⟩
        step as ⟨within, hw⟩
        step as ⟨room, hr⟩
        step as ⟨left, hl⟩
        have hd := Nat.div_add_mod a.val block.val
        have hm := Nat.mod_lt a.val hb'
        have hc : block.val * (a.val / block.val) = a.val / block.val * block.val := Nat.mul_comm _ _
        have hbm : b.val * block.val + within.val = a.val := by
          rw [hbq, hw]; omega
        have hqa : (off.val + pos.val) / block.val = b.val := by rw [← ho.2.1, hbq]
        split
        all_goals
          step as ⟨o1, ho1⟩
          rcases o1 with _ | s
          · simp only [WP.spec_ok]
            right; right; right
            simp only at ho1
            have : b.val + 1 ≤ (b.val + 1) * block.val := Nat.le_mul_of_pos_right _ hb'
            have := u64_lt len
            rw [hqa]
            scalar_tac
          · step as ⟨o2, ho2⟩
            rcases o2 with _ | e
            · simp only [WP.spec_ok]
              right; right; right
              have := u64_lt len
              have h1 := ho1.2.1
              have : s.val * block.val > len.val := by scalar_tac
              rw [h1] at this
              rw [hqa]
              exact this
            · simp only at ho1 ho2
              have hmul : s.val * block.val = b.val * block.val + block.val := by
                rw [ho1.2.1, Nat.add_mul, Nat.one_mul]
              by_cases hover : e > len
              · simp only [hover, reduceIte, WP.spec_ok]
                right; right; right
                have he : e.val = (b.val + 1) * block.val := by rw [ho2.2.1, ho1.2.1]
                rw [hqa]
                scalar_tac
              · simp only [hover, reduceIte, WP.spec_ok]
                scalar_tac

/-- The superblock (128 bytes at byte 1024) is written inside block 0 in one piece, whatever the
block size and image length, as long as the image holds the block. -/
theorem superblock_write (block len : U64) (hb : 4096 ≤ block.val) (hl : block.val ≤ len.val) :
    write_piece SUPERBLOCK 0#u64 SUPERBLOCK_LEN block len ⦃ r =>
      ∃ p, r = some p ∧ p.block.val = 0 ∧ p.within.val = 1024 ∧ p.len.val = 128 ⦄ := by
  unfold SUPERBLOCK SUPERBLOCK_LEN
  step as ⟨r, hr⟩
  rcases r with _ | p
  · exfalso
    simp only at hr
    have : ((1024 : Nat) + 0) / block.val = 0 := Nat.div_eq_of_lt (by omega)
    scalar_tac
  · simp only at hr
    obtain ⟨_, _, h3, h4, h5, h6, h7, h8⟩ := hr
    have h128 : p.len.val = 128 := by
      simp at h5
      rcases h8 with h | h
      · simp at h; omega
      · simp at h6 h5 ⊢; omega
    have hb0 : p.block.val = 0 := by
      by_contra hne
      have : block.val ≤ p.block.val * block.val := Nat.le_mul_of_pos_left _ (by omega)
      simp at h6
      omega
    refine ⟨p, rfl, hb0, ?_, h128⟩
    simp at h6
    rw [hb0] at h6
    omega

/-- `alloc_range` never panics or overflows: it takes `n` blocks from `next` exactly when they all
fit before `end`, and the next free block is `next + n`. -/
@[step]
theorem alloc_range_spec (next n e : U64) :
    alloc_range next n e ⦃ r => match r with
      | some x => x.val = next.val + n.val ∧ x.val ≤ e.val
      | none => e.val < next.val + n.val ⦄ := by
  unfold alloc_range
  have hl := u64_lt e
  step as ⟨o, ho⟩
  rcases o with _ | x
  · simp only [WP.spec_ok]
    scalar_tac
  · simp only at ho
    by_cases h : x ≤ e
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac

/-- `data_block` never panics or overflows: data block `i` of a new file is block `at + 1 + i`,
inside the `1 + data_blocks` blocks that start at `at`. -/
@[step]
theorem data_block_spec (a i data_blocks : U64) :
    data_block a i data_blocks ⦃ r => match r with
      | some k => i.val < data_blocks.val ∧ k.val = a.val + 1 + i.val ∧
          a.val < k.val ∧ k.val < a.val + 1 + data_blocks.val
      | none => data_blocks.val ≤ i.val ∨ U64.max < a.val + 1 + i.val ⦄ := by
  unfold data_block
  by_cases h : i ≥ data_blocks
  · simp only [h, reduceIte, WP.spec_ok]
    scalar_tac
  · simp only [h, reduceIte]
    step as ⟨o, ho⟩
    rcases o with _ | f
    · simp only [WP.spec_ok]
      scalar_tac
    · simp only at ho
      simp only [WP.spec_ok]
      have := U64.checked_add_bv_spec f i
      split at this
      · rename_i z hz
        rw [hz]
        simp only
        scalar_tac
      · rename_i hz
        rw [hz]
        simp only
        scalar_tac

/-- `new_inode` never panics or overflows. It refuses a header that doesn't fit its block (the
copy used to panic). Inline, the header and data are both inside the block; otherwise the data
fits the `data_blocks` blocks that follow, and no fewer. -/
@[step]
theorem new_inode_spec (head data block : U64) :
    new_inode head data block ⦃ r => match r with
      | some n => head.val ≤ block.val ∧
          (n.inline = true → head.val + data.val ≤ block.val ∧ n.data_blocks.val = 0) ∧
          (n.inline = false → block.val < head.val + data.val ∧
            (0 < block.val → data.val ≤ n.data_blocks.val * block.val ∧
              n.data_blocks.val * block.val < data.val + block.val))
      | none => block.val < head.val ⦄ := by
  unfold new_inode
  by_cases h : head > block
  · simp only [h, reduceIte, WP.spec_ok]
    scalar_tac
  · simp only [h, reduceIte]
    have hb : head.val ≤ block.val := by scalar_tac
    step as ⟨o, ho⟩
    rcases o with _ | x
    · simp only at ho
      simp only [bind_ok, Bool.false_eq_true, reduceIte]
      step as ⟨d, hd⟩
      refine ⟨hb, by simp, fun _ => ⟨by scalar_tac, ?_⟩⟩
      intro hpos
      have := hd hpos
      exact this
    · simp only at ho
      by_cases hx : x ≤ block
      · simp only [bind_ok, hx, decide_true, reduceIte, WP.spec_ok]
        refine ⟨hb, fun _ => ⟨by scalar_tac, rfl⟩, by simp⟩
      · simp only [bind_ok, hx, decide_false, Bool.false_eq_true, reduceIte]
        step as ⟨d, hd⟩
        refine ⟨hb, by simp, fun _ => ⟨by scalar_tac, ?_⟩⟩
        exact hd

/-- `head_len` is 64 exactly for the extended version (bit 0), else 32. -/
@[step]
theorem head_len_spec (format : U16) :
    head_len format ⦃ r => (r.val = 64 ∨ r.val = 32) ∧ (r.val = 64 ↔ format.val % 2 = 1) ⦄ := by
  unfold head_len
  step as ⟨i, hi⟩
  have hi' : i.val = format.val % 2 := by
    rw [hi, UScalar.val_and]
    simp [Nat.and_one_is_mod]
  have hm := Nat.mod_lt format.val (show 0 < 2 by norm_num)
  by_cases h : i = 0#u16
  · simp only [h, bne_self_eq_false, Bool.false_eq_true, reduceIte, WP.spec_ok]
    have : i.val = 0 := by rw [h]; rfl
    scalar_tac
  · have : i != 0#u16 := by simpa using h
    simp only [this, reduceIte, WP.spec_ok]
    have : i.val ≠ 0 := by intro hz; apply h; scalar_tac
    scalar_tac

/-- `xattr_len` never panics or overflows: 0 for no xattrs, else the 12-byte header and 4 bytes
for each shared id after the first count. -/
@[step]
theorem xattr_len_spec (icount : U16) :
    xattr_len icount ⦃ r => (icount.val = 0 → r.val = 0) ∧
      (0 < icount.val → r.val = 12 + (icount.val - 1) * 4) ∧ r.val ≤ 12 + 65534 * 4 ⦄ := by
  unfold xattr_len
  have := icount.hBounds
  by_cases h : icount = 0#u16
  · simp [h]
  · simp only [h, reduceIte]
    step as ⟨i, hi⟩
    have hi' : i.val = icount.val := by simp [hi, UScalar.cast_val_eq]; scalar_tac
    step*
    refine ⟨fun h0 => by scalar_tac, fun _ => by scalar_tac, by scalar_tac⟩

/-- `inline_tail` never panics or overflows. The whole blocks `full` and the tail `len` make up
the size, the tail is shorter than a block and starts where the inode's header and xattrs end, and
it lies inside one block: the data of a `FLAT_INLINE` file is read from inside the inode's block. -/
@[step]
theorem inline_tail_spec (a head xattrs size block : U64) :
    inline_tail a head xattrs size block ⦃ r => match r with
      | some t => 0 < block.val ∧ t.full.val + t.len.val = size.val ∧ t.full.val % block.val = 0 ∧
          t.len.val < block.val ∧ t.tail_at.val = a.val + head.val + xattrs.val ∧
          t.tail_at.val % block.val + t.len.val ≤ block.val ∧
          t.tail_at.val + t.len.val ≤ (t.tail_at.val / block.val + 1) * block.val
      | none => block.val = 0 ∨ U64.max < a.val + head.val + xattrs.val ∨
          block.val < (a.val + head.val + xattrs.val) % block.val + size.val % block.val ⦄ := by
  unfold inline_tail
  by_cases hb : block = 0#u64
  · simp [hb]
  · simp only [hb, reduceIte]
    have hb' : 0 < block.val := by scalar_tac
    step as ⟨i, hi⟩
    have hdm : i.val * block.val ≤ size.val := by rw [hi]; exact Nat.div_mul_le_self _ _
    have hmax : i.val * block.val ≤ U64.max := by have := u64_lt size; scalar_tac
    step as ⟨full, hf⟩
    have hle : full.val ≤ size.val := by rw [hf]; exact hdm
    step as ⟨len, hl⟩
    step as ⟨o, ho⟩
    rcases o with _ | h
    · simp only [WP.spec_ok]
      scalar_tac
    · step as ⟨o1, ho1⟩
      rcases o1 with _ | t
      · simp only [WP.spec_ok]
        scalar_tac
      · have hmod1 := Nat.mod_lt t.val hb'
        step as ⟨i1, hi1⟩
        step as ⟨i2, hi2⟩
        simp only at ho ho1
        have hdm2 := Nat.div_add_mod size.val block.val
        have hmod := Nat.mod_lt size.val hb'
        have hmod2 := Nat.mod_lt t.val hb'
        have hfm : full.val % block.val = 0 := by
          rw [hf, hi, Nat.mul_comm]; exact Nat.mul_mod_right _ _
        have hlen : len.val = size.val % block.val := by
          have hc : block.val * (size.val / block.val) = size.val / block.val * block.val := Nat.mul_comm _ _
          rw [hl, hf, hi]; omega
        have hdt := Nat.div_add_mod t.val block.val
        have hct : block.val * (t.val / block.val) = t.val / block.val * block.val := Nat.mul_comm _ _
        have hmul : (t.val / block.val + 1) * block.val = t.val / block.val * block.val + block.val := by
          rw [Nat.add_mul, Nat.one_mul]
        by_cases hg : len > i2
        · simp only [hg, reduceIte, WP.spec_ok]
          right; right
          have ht : t.val = a.val + head.val + xattrs.val := by scalar_tac
          rw [← ht]
          scalar_tac
        · simp only [hg, reduceIte, WP.spec_ok]
          have ht : t.val = a.val + head.val + xattrs.val := by scalar_tac
          refine ⟨hb', ?_, hfm, ?_, ht, ?_, ?_⟩
          · omega
          · omega
          · scalar_tac
          · have hg' : len.val ≤ i2.val := by scalar_tac
            omega

/-- `data_start` never panics or overflows: block `raw` starts at `raw * block`. -/
@[step]
theorem data_start_spec (raw : U32) (block : U64) :
    data_start raw block ⦃ r => match r with
      | some a => a.val = raw.val * block.val
      | none => U64.max < raw.val * block.val ⦄ := by
  unfold data_start
  have := raw.hBounds
  step as ⟨i, hi⟩
  have hi' : i.val = raw.val := by simp [hi, UScalar.cast_val_eq]; scalar_tac
  have h := U64.checked_mul_bv_spec i block
  split at h
  · rename_i z hz
    rw [hz]
    simp only
    scalar_tac
  · rename_i hz
    rw [hz]
    simp only
    scalar_tac

/-- `shared_xattr_at`: the shared xattr area plus 4 bytes per id, or nothing past 64 bits. -/
@[step]
theorem shared_xattr_at_spec (area : U64) (id : U32) :
    shared_xattr_at area id ⦃ r => match r with
      | some a => a.val = area.val + id.val * 4
      | none => U64.max < area.val + id.val * 4 ⦄ := by
  unfold shared_xattr_at
  have := id.hBounds
  step as ⟨i, hi⟩
  step as ⟨i1, hi1⟩
  have hi' : i.val = id.val := by simp [hi, UScalar.cast_val_eq]; scalar_tac
  have h := U64.checked_add_bv_spec area i1
  split at h
  · rename_i z hz
    rw [hz]
    simp only
    scalar_tac
  · rename_i hz
    rw [hz]
    simp only
    scalar_tac

/-- `shared_id`: shared id `i` of an xattr body of `body_len` bytes is at `12 + 4 i`, and refused
exactly when its 4 bytes pass the body's end. -/
@[step]
theorem shared_id_spec (i body_len : U64) :
    shared_id i body_len ⦃ r => match r with
      | some a => a.val = 12 + i.val * 4 ∧ a.val + 4 ≤ body_len.val
      | none => 65535 < i.val ∨ body_len.val < 12 + i.val * 4 + 4 ⦄ := by
  unfold shared_id
  by_cases h : i > 65535#u64
  · simp only [h, reduceIte, WP.spec_ok]
    scalar_tac
  · simp only [h, reduceIte]
    have : i.val ≤ 65535 := by scalar_tac
    step*
/-- An inline xattr entry is its 4-byte header, name and value padded to a multiple of 4. -/
@[step]
theorem xattr_entry_len_spec (name_len : U8) (value_len : U16) :
    xattr_entry_len name_len value_len ⦃ r =>
      r.val = (4 + name_len.val + value_len.val + 3) / 4 * 4 ⦄ := by
  unfold xattr_entry_len
  have := name_len.hBounds
  have := value_len.hBounds
  step*

/-- `inline_entry`: the end of the entry at `at` is inside the body, exactly when it is. -/
@[step]
theorem inline_entry_spec (a body_len : U64) (name_len : U8) (value_len : U16) :
    inline_entry a body_len name_len value_len ⦃ r => match r with
      | some e => e.val = a.val + (4 + name_len.val + value_len.val + 3) / 4 * 4 ∧ e.val ≤ body_len.val
      | none => body_len.val < a.val + (4 + name_len.val + value_len.val + 3) / 4 * 4 ⦄ := by
  unfold inline_entry
  have hl := u64_lt body_len
  have := name_len.hBounds
  have := value_len.hBounds
  step as ⟨l, hlq⟩
  step as ⟨o, ho⟩
  rcases o with _ | e
  · simp only [WP.spec_ok]
    scalar_tac
  · simp only at ho
    by_cases h : e ≤ body_len
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac

/-- `dir_entries`: a directory block whose first name is at `first` holds `first / 12` entries,
when `first` is a multiple of 12 inside the block. -/
@[step]
theorem dir_entries_spec (first blk_len : U64) :
    dir_entries first blk_len ⦃ r => match r with
      | some n => 12 ≤ first.val ∧ first.val = n.val * 12 ∧ first.val < blk_len.val
      | none => first.val < 12 ∨ first.val % 12 ≠ 0 ∨ blk_len.val ≤ first.val ⦄ := by
  unfold dir_entries DIRENT
  by_cases h1 : first < 12#u64
  · simp only [h1, reduceIte, WP.spec_ok]
    scalar_tac
  · simp only [h1, reduceIte]
    step as ⟨m, hm⟩
    split
    · simp only [WP.spec_ok]
      scalar_tac
    · split
      · simp only [WP.spec_ok]
        scalar_tac
      · step as ⟨q, hq⟩
        have := Nat.div_add_mod first.val 12
        have hm0 : first.val % 12 = 0 := by scalar_tac
        scalar_tac

/-- `dir_name_span` holds exactly for a name after the dirents, not backwards and inside the
block. -/
@[step]
theorem dir_name_span_spec (first start e blk_len : U64) :
    dir_name_span first start e blk_len ⦃ r =>
      r = true ↔ first.val ≤ start.val ∧ start.val ≤ e.val ∧ e.val ≤ blk_len.val ⦄ := by
  unfold dir_name_span
  by_cases h1 : start ≥ first
  · by_cases h2 : start ≤ e
    · simp only [h1, h2, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h1, h2, reduceIte, WP.spec_ok]
      scalar_tac
  · simp only [h1, reduceIte, WP.spec_ok]
    scalar_tac

/-- `dir_step` never panics or overflows. Whatever the block already holds, the block it leaves
holds at most `block` bytes: an entry that fits adds its dirent and name, one that doesn't starts
a new block holding just it, and one bigger than a block is refused. -/
@[step]
theorem dir_step_spec (used name_len block : U64) :
    dir_step used name_len block ⦃ r => match r with
      | .Fits u => u.val = used.val + name_len.val + 12 ∧ u.val ≤ block.val
      | .NewBlock u => u.val = name_len.val + 12 ∧ u.val ≤ block.val ∧ block.val < used.val + u.val
      | .TooBig => block.val < name_len.val + 12 ⦄ := by
  unfold dir_step DIRENT
  step as ⟨o, ho⟩
  rcases o with _ | n
  · simp only [WP.spec_ok]
    have := u64_lt block
    scalar_tac
  · simp only at ho
    by_cases h : n > block
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h, reduceIte]
      step as ⟨o1, ho1⟩
      rcases o1 with _ | u
      · simp only [WP.spec_ok]
        scalar_tac
      · simp only at ho1
        by_cases hu : u ≤ block
        · simp only [hu, reduceIte, WP.spec_ok]
          scalar_tac
        · simp only [hu, reduceIte, WP.spec_ok]
          scalar_tac

/-- `dir_name_at`: a name of `name_len` bytes at `name_at` is inside the block and its offset is
written exactly in 16 bits. -/
@[step]
theorem dir_name_at_spec (name_at name_len block : U64) :
    dir_name_at name_at name_len block ⦃ r => match r with
      | some w => w.val = name_at.val ∧ name_at.val + name_len.val ≤ block.val ∧ name_at.val ≤ 65535
      | none => block.val < name_at.val + name_len.val ∨ 65535 < name_at.val ⦄ := by
  unfold dir_name_at
  have hl := u64_lt block
  step as ⟨o, ho⟩
  rcases o with _ | e
  · simp only [WP.spec_ok]
    scalar_tac
  · simp only at ho
    by_cases h : e > block
    · simp only [h, reduceIte, WP.spec_ok]
      scalar_tac
    · simp only [h, reduceIte]
      by_cases h2 : name_at > 65535#u64
      · simp only [h2, reduceIte, WP.spec_ok]
        scalar_tac
      · simp only [h2, reduceIte]
        step as ⟨w, hw⟩
        have hw' : w.val = name_at.val := by
          simp [hw, UScalar.cast_val_eq]
          scalar_tac
        scalar_tac

/-! ## The loops the editor writes around these functions -/

/-- `Editor::write_at`'s loop: each step takes `write_piece`'s piece at the cursor, the cursor then
moves on by its length. `none` when a piece is refused or the fuel runs out. -/
def write_walk (off total block len : U64) : Nat → U64 → Result (Option (List (U64 × WritePiece)))
  | 0, _ => ok none
  | fuel + 1, pos => do
    let r ← write_piece off pos total block len
    match r with
    | none => ok none
    | some p => do
      let pos' ← pos + p.len
      if pos' >= total then ok (some [(pos, p)])
      else do
        let rest ← write_walk off total block len fuel pos'
        match rest with
        | none => ok none
        | some l => ok (some ((pos, p) :: l))

/-- A write that is not refused stages exactly the bytes asked: the lengths of its pieces add up
to the bytes left to write, every byte from the cursor to the end is in a piece, and each piece lies
inside one block that is inside the image, at the address `off + pos` its cursor names. -/
theorem write_walk_spec (off total block len : U64) (fuel : Nat) (pos : U64) (hpos : pos.val < total.val) :
    write_walk off total block len fuel pos ⦃ r => ∀ ps, r = some ps →
      (ps.map (fun x => x.2.len.val)).sum = total.val - pos.val ∧
      (∀ x ∈ ps, x.2.block.val * block.val + x.2.within.val = off.val + x.1.val ∧
        x.2.within.val + x.2.len.val ≤ block.val ∧ (x.2.block.val + 1) * block.val ≤ len.val ∧
        pos.val ≤ x.1.val ∧ x.1.val + x.2.len.val ≤ total.val) ∧
      (∀ q, pos.val ≤ q → q < total.val → ∃ x ∈ ps, x.1.val ≤ q ∧ q < x.1.val + x.2.len.val) ⦄ := by
  induction fuel generalizing pos with
  | zero =>
    unfold write_walk
    simp
  | succ fuel ih =>
    unfold write_walk
    step as ⟨r, hr⟩
    rcases r with _ | p
    · simp
    · obtain ⟨_, hb, hlen, hw, hle, haddr, hbl, hend⟩ := hr
      step as ⟨pos', hpos'⟩
      split
      · rename_i hdone
        have heq : p.len.val = total.val - pos.val := by scalar_tac
        simp only [WP.spec_ok]
        intro ps hps
        simp only [Option.some.injEq] at hps
        subst hps
        refine ⟨by simp; omega, ?_, ?_⟩
        · intro x hx
          simp at hx
          subst hx
          refine ⟨by simpa using haddr, hw, hbl, le_refl _, by dsimp only; omega⟩
        · intro q hq1 hq2
          exact ⟨(pos, p), by simp, hq1, by dsimp only; omega⟩
      · rename_i hlt
        have hlt' : pos'.val < total.val := by scalar_tac
        have h := ih pos' hlt'
        step with h as ⟨rest, hrest⟩
        rcases rest with _ | l
        · simp
        · simp only [WP.spec_ok]
          intro ps hps
          simp only [Option.some.injEq] at hps
          subst hps
          obtain ⟨hs, hall, hcov⟩ := hrest l rfl
          refine ⟨?_, ?_, ?_⟩
          · simp only [List.map_cons, List.sum_cons]
            omega
          · intro x hx
            rcases List.mem_cons.1 hx with rfl | hx
            · exact ⟨haddr, hw, hbl, le_refl _, by dsimp only; omega⟩
            · obtain ⟨a1, a2, a3, a4, a5⟩ := hall x hx
              exact ⟨a1, a2, a3, by omega, a5⟩
          · intro q hq1 hq2
            by_cases hq : q < pos'.val
            · exact ⟨(pos, p), List.mem_cons_self .., hq1, by dsimp only; omega⟩
            · obtain ⟨x, hx, hx1⟩ := hcov q (by omega) hq2
              exact ⟨x, List.mem_cons_of_mem _ hx, hx1⟩

/-- `Editor::write_at` stages every byte it is given, inside the image. -/
theorem write_at_spec (off total block len : U64) (hpos : 0 < total.val) :
    write_walk off total block len total.val 0#u64 ⦃ r => ∀ ps, r = some ps →
      (ps.map (fun x => x.2.len.val)).sum = total.val ∧
      (∀ x ∈ ps, x.2.block.val * block.val + x.2.within.val = off.val + x.1.val ∧
        (x.2.block.val + 1) * block.val ≤ len.val) ⦄ := by
  have h := write_walk_spec off total block len total.val 0#u64 (by scalar_tac)
  apply WP.spec_mono h
  intro r hr ps hps
  obtain ⟨h1, h2, _⟩ := hr ps hps
  refine ⟨by simpa using h1, fun x hx => ?_⟩
  obtain ⟨a1, _, a3, _⟩ := h2 x hx
  exact ⟨a1, a3⟩

/-- `pack_dir`'s loop over the names' lengths: how many bytes the last block holds. `none` when an
entry is bigger than a block. -/
def pack_walk (block : U64) : U64 → List U64 → Result (Option U64)
  | used, [] => ok (some used)
  | used, l :: ls => do
    let s ← dir_step used l block
    match s with
    | .TooBig => ok none
    | .Fits u => pack_walk block u ls
    | .NewBlock u => pack_walk block u ls

/-- Packing never panics or overflows for any entries. Every block it fills holds at most `block`
bytes, and it refuses exactly when some entry is bigger than a block. -/
theorem pack_walk_spec (block : U64) (ls : List U64) (used : U64) (hu : used.val ≤ block.val) :
    pack_walk block used ls ⦃ r => (∀ u, r = some u → u.val ≤ block.val) ∧
      (r = none → ∃ l ∈ ls, block.val < l.val + 12) ⦄ := by
  induction ls generalizing used with
  | nil => simp [pack_walk, hu]
  | cons l ls ih =>
    unfold pack_walk
    step as ⟨s, hs⟩
    cases s with
    | TooBig =>
      simp only [WP.spec_ok]
      refine ⟨by simp, fun _ => ⟨l, by simp, by omega⟩⟩
    | Fits u =>
      obtain ⟨h1, h2⟩ := hs
      have h := ih u h2
      step with h as ⟨r, hr1, hr2⟩
      refine ⟨hr1, fun hn => ?_⟩
      obtain ⟨l', hl', hl2⟩ := hr2 hn
      exact ⟨l', List.mem_cons_of_mem _ hl', hl2⟩
    | NewBlock u =>
      obtain ⟨h1, h2, h3⟩ := hs
      have h := ih u h2
      step with h as ⟨r, hr1, hr2⟩
      refine ⟨hr1, fun hn => ?_⟩
      obtain ⟨l', hl', hl2⟩ := hr2 hn
      exact ⟨l', List.mem_cons_of_mem _ hl', hl2⟩
