/-
Proofs about `crates/emu-elfmath`, the arithmetic of loading an Android library (docs/verification.md),
one file for each of its modules. `Simee/Elfmath/Code/` is Aeneas's translation of that crate:
scripts/verify.sh regenerates it and fails when the committed copy is stale.

The file's author writes every number and string these functions read, so no theorem assumes
anything of them. One of the form `f x ⦃ r => P r ⦄` says `f x` never panics or overflows, ends,
and `P` holds of what it returns.
-/
import Simee.Elfmath.Arm64
import Simee.Elfmath.Bytes
import Simee.Elfmath.Image
import Simee.Elfmath.Jni
import Simee.Elfmath.Layout
import Simee.Elfmath.Relocate
import Simee.Elfmath.X86_64
