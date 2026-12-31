// Whether a module is the script Node was started with, through a symlink too (`import.meta.main` needs Node 24).
import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

export function isMain(url) {
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(url));
  } catch {
    return false; // no script (`node -e`)
  }
}
