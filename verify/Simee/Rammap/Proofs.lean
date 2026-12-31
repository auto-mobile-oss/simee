/-
Proofs about `crates/emu-rammap`, which guest addresses are RAM and where the x86 loader puts a
kernel (docs/verification.md). `Simee/Rammap/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale, so these theorems are
about the code `emu-hvf`'s `GuestRam` and `emu-vmm`'s `x86::boot` run.

The guest picks every address and length, and a kernel image's bytes are its header, so no theorem
assumes anything of them. A theorem of the form `f x ⦃ r => P r ⦄` says `f x` never panics or
overflows, and `P` holds of what it returns.
-/
import Aeneas
import Simee.Rammap.Code.Funs

open Aeneas Aeneas.Std Result WP

namespace simee.rammap

attribute [local simp] PAGE GRANULE LEGACY_HOLE ACPI_ADDR KERNEL_MIN_ADDR LOW_RAM_END HIGH_RAM_START
  MIN_RAM core.num.U64.MAX U64.rMax

/-! ## A device's bounds check -/

/-- Guest address `a` has memory behind it: it is in the reservation and not in the hole. -/
def IsRam (ram : Ram) (a : Nat) : Prop :=
  ram.base.val ≤ a ∧ a < ram.base.val + ram.len.val ∧
    ¬(ram.base.val + ram.hole_start.val ≤ a ∧ a < ram.base.val + ram.hole_end.val)

/-- The two shapes `GuestRam` makes: a hole that isn't empty, or none (it starts past the end). -/
def Shaped (ram : Ram) : Prop :=
  ram.hole_start.val < ram.hole_end.val ∨ ram.len.val ≤ ram.hole_start.val

/-- `ram_offset` never panics, for any address and length. It accepts a range that isn't empty
exactly when every byte of it is RAM, and what it returns is the address's distance from the base,
with the whole range inside the reservation. -/
theorem ram_offset_spec (ram : Ram) (addr n : U64) (h : Shaped ram) :
    ram_offset ram addr n ⦃ r =>
      (0 < n.val → (r.isSome ↔ ∀ i < n.val, IsRam ram (addr.val + i))) ∧
      ∀ off, r = some off →
        off.val + ram.base.val = addr.val ∧ off.val + n.val ≤ ram.len.val ⦄ := by
  unfold Shaped at h
  unfold ram_offset IsRam
  step*
  all_goals simp_all
  all_goals first
    | (intro hn; refine ⟨0, hn, ?_⟩; omega)
    | (intro hn; refine ⟨n.val - 1, by omega, ?_⟩; omega)
    | (intro hn; by_cases hh : ram.hole_start.val ≤ off.val
       · exact ⟨0, hn, by omega⟩
       · exact ⟨ram.hole_start.val - off.val, by omega, by omega⟩)
    | (refine ⟨?_, ?_⟩ <;> intros <;> omega)

/-- `stub_page` never panics, for any addresses a guest picks. What it accepts is a page address in
one of the windows, so never in the stub's region between them, and the offset is the physical
page's own, with the whole page inside the reservation and all of it RAM. -/
theorem stub_page_spec (ram : Ram) (w : Windows) (va pa : U64) (h : Shaped ram) :
    stub_page ram w va pa ⦃ r => ∀ off, r = some off →
      va.val % PAGE.val = 0 ∧ pa.val % PAGE.val = 0 ∧
      (va.val ≤ w.low_top.val ∨ (w.high_bottom.val ≤ va.val ∧ va.val ≤ w.high_top.val)) ∧
      off.val + ram.base.val = pa.val ∧ off.val + PAGE.val ≤ ram.len.val ∧
      (∀ i < PAGE.val, IsRam ram (pa.val + i)) ⦄ := by
  unfold stub_page
  have s := ram_offset_spec ram pa PAGE h
  step*
  all_goals simp_all
  all_goals intros
  all_goals scalar_tac

/-- Two addresses never share an offset. -/
theorem offsets_apart (ram : Ram) (a b n m off : U64) (h : Shaped ram)
    (ha : ram_offset ram a n = ok (some off)) (hb : ram_offset ram b m = ok (some off)) : a = b := by
  have sa := ram_offset_spec ram a n h
  have sb := ram_offset_spec ram b m h
  rw [ha] at sa; rw [hb] at sb
  simp only [spec_ok] at sa sb
  have := (sa.2 off rfl).1
  have := (sb.2 off rfl).1
  scalar_tac

/-- `split` never panics. What it makes has the hole between two pieces that aren't empty, ends at an
address, and so has the shape `ram_offset_spec` asks for. -/
theorem split_spec (base low high_base high : U64) :
    split base low high_base high ⦃ r => ∀ ram, r = some ram →
      Shaped ram ∧ ram.base = base ∧ ram.hole_start = low ∧ 0 < low.val ∧ 0 < high.val ∧
      ram.base.val + ram.hole_end.val = high_base.val ∧ low.val < ram.hole_end.val ∧
      ram.len.val = ram.hole_end.val + high.val ∧ ram.base.val + ram.len.val < 2 ^ 64 ⦄ := by
  unfold split Shaped
  step*
  all_goals simp_all
  all_goals scalar_tac

/-! ## The x86 board's map -/

@[step]
theorem low_ram_spec (ram : U64) : low_ram ram ⦃ r => r.val = min ram.val (2 ^ 31) ⦄ := by
  unfold low_ram
  split
  all_goals simp_all
  all_goals scalar_tac

/-- Address `a` is RAM on a board with `ram` bytes: up to 2 GiB from 0, the rest from 4 GiB. -/
def BoardRam (ram a : Nat) : Prop := a < min ram (2 ^ 31) ∨ (2 ^ 32 ≤ a ∧ a + 2 ^ 31 < 2 ^ 32 + ram)

/-- `e820` never panics. Its entries are in order and don't overlap, each ends at an address, and
every address the board has is in one while none names an address the board doesn't have. -/
theorem e820_spec (ram : U64) :
    e820 ram ⦃ r =>
      (r = none ↔ ram.val < 2 ^ 24 ∨ ram.val % 4096 ≠ 0 ∨ 2 ^ 64 - 2 ^ 32 ≤ ram.val - 2 ^ 31) ∧
      ∀ m, r = some m →
        m.val.Pairwise (fun a b => a.addr.val + a.size.val ≤ b.addr.val) ∧
        (∀ e ∈ m.val, e.addr.val + e.size.val < 2 ^ 64) ∧
        ∀ a, BoardRam ram.val a ↔ ∃ e ∈ m.val, e.addr.val ≤ a ∧ a < e.addr.val + e.size.val ⦄ := by
  unfold e820 BoardRam
  step*
  all_goals simp_all [Array.make]
  all_goals first
    | omega
    | (split_ands <;> omega)

/-! ## The loader -/

theorem up_is_multiple (v t : Nat) (h : 0 < t) : (v + (t - v % t)) % t = 0 := by
  have e : v + (t - v % t) = t * (v / t + 1) := by
    have := Nat.mod_lt v h
    have := Nat.div_add_mod v t
    rw [Nat.mul_add]; omega
  rw [e]; exact Nat.mul_mod_right t _

/-- `align_up` never panics: the least multiple of `to` from `v` up, or nothing when that is past the
last address. -/
@[step]
theorem align_up_spec (v to' : U64) :
    align_up v to' ⦃ r =>
      (r = none → 0 < to'.val ∧ 2 ^ 64 ≤ v.val + (to'.val - v.val % to'.val)) ∧
      ∀ a, r = some a → v.val ≤ a.val ∧ (0 < to'.val → a.val % to'.val = 0 ∧ a.val < v.val + to'.val) ⦄ := by
  unfold align_up
  step*
  all_goals simp_all
  all_goals first
    | omega
    | scalar_tac
    | (intro h; refine ⟨up_is_multiple _ _ h, ?_⟩; have := Nat.mod_lt v.val h; omega)

/-- `load_addr` never panics, and never names an address below 1 MiB. A relocatable kernel's is a
multiple of its alignment, from the address it prefers up. -/
theorem load_addr_spec (relocatable : Bool) (preferred : U64) (alignment linked : U32) :
    load_addr relocatable preferred alignment linked ⦃ r => ∀ a, r = some a →
      2 ^ 20 ≤ a.val ∧
      (relocatable = true → preferred.val ≤ a.val ∧ (0 < alignment.val → a.val % alignment.val = 0)) ∧
      (relocatable = false → a.val = linked.val) ⦄ := by
  have ca : (UScalar.cast .U64 alignment).val = alignment.val := by
    have := alignment.hBounds; simp [UScalar.cast_val_eq]; scalar_tac
  have cl : (UScalar.cast .U64 linked).val = linked.val := by
    have := linked.hBounds; simp [UScalar.cast_val_eq]; scalar_tac
  unfold load_addr
  cases relocatable
  · step*
    simp_all
  · simp only [ite_true]
    split
    all_goals step*
    all_goals simp_all
    all_goals omega

/-- `kernel_need` covers both the bytes copied and the memory the header asks for. -/
theorem kernel_need_spec (image : U64) (init_size : U32) :
    kernel_need image init_size ⦃ r => r.val = max image.val init_size.val ⦄ := by
  unfold kernel_need
  step*
  all_goals simp_all
  all_goals scalar_tac

/-- `kernel_end` never panics, and answers exactly when the kernel ends in low RAM. -/
theorem kernel_end_spec (load need ram : U64) :
    kernel_end load need ram ⦃ r =>
      (r = none ↔ min ram.val (2 ^ 31) < load.val + need.val) ∧
      ∀ e, r = some e → e.val = load.val + need.val ⦄ := by
  unfold kernel_end
  step*
  all_goals simp_all
  scalar_tac

/-- `initrd_addr` never panics. The initrd is on a page boundary, from the kernel's end up, and all of
it is in low RAM and at addresses the kernel can use. -/
theorem initrd_addr_spec (size k_end : U64) (max' : U32) (ram : U64) :
    initrd_addr size k_end max' ram ⦃ r => ∀ a, r = some a →
      a.val % 4096 = 0 ∧ k_end.val ≤ a.val ∧ a.val + size.val ≤ min ram.val (2 ^ 31) ∧
      a.val + size.val ≤ max'.val + 1 ⦄ := by
  unfold initrd_addr
  step*
  split
  all_goals step*
  all_goals simp_all
  all_goals omega

/-- Whatever a kernel image's header says, what the loader accepts doesn't overlap: everything it
puts below 1 MiB ends before the kernel, and the kernel's bytes and the memory it asks for end
before the initrd, which ends in low RAM. -/
theorem loader_apart (relocatable : Bool) (preferred image size ram : U64)
    (alignment linked init_size max' : U32) (load need k_end at' : U64)
    (hl : load_addr relocatable preferred alignment linked = ok (some load))
    (hn : kernel_need image init_size = ok need)
    (he : kernel_end load need ram = ok (some k_end))
    (hi : initrd_addr size k_end max' ram = ok (some at')) :
    2 ^ 20 ≤ load.val ∧ load.val + image.val ≤ at'.val ∧ load.val + init_size.val ≤ at'.val ∧
      at'.val + size.val ≤ min ram.val (2 ^ 31) := by
  have sl := load_addr_spec relocatable preferred alignment linked
  have sn := kernel_need_spec image init_size
  have se := kernel_end_spec load need ram
  have si := initrd_addr_spec size k_end max' ram
  rw [hl] at sl; rw [hn] at sn; rw [he] at se; rw [hi] at si
  simp only [spec_ok] at sl sn se si
  have h1 := (sl load rfl).1
  have h2 := se.2 k_end rfl
  have h3 := si at' rfl
  omega

end simee.rammap
