/-
Proofs about `crates/emu-x86math`, the arithmetic under the x86-64 translator (docs/verification.md),
one file for each of its modules. `Simee/X86math/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale.

A theorem of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what
it returns.
-/
import Simee.X86math.Chunks
import Simee.X86math.Displacement
import Simee.X86math.Lines
import Simee.X86math.Points
import Simee.X86math.Regions
import Simee.X86math.Tlb
