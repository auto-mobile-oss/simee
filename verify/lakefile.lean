import Lake
open Lake DSL

-- Aeneas's Lean library (and the Mathlib it pins). Its commit matches `aeneas-release`, the
-- binaries scripts/verify.sh translates with (repo-rules.toml's `aeneas` rule).
require aeneas from git
  "https://github.com/AeneasVerif/aeneas" @ "ab0f2177190919e93e9ad19ede397c239ab229eb" / "backends/lean"

package «simee-verify» where
  leanOptions := #[⟨`weak.linter.dupNamespace, false⟩]

@[default_target] lean_lib «Simee» {}
