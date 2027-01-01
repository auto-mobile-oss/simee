/-
Proofs about `crates/emu-a64math`, the arithmetic under the arm64 translator (docs/verification.md),
one file for each of its modules. `Simee/A64math/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale.

A theorem of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, and `P` holds of what
it returns.
-/
import Simee.A64math.Field
import Simee.A64math.Jumps
import Simee.A64math.Tlb
