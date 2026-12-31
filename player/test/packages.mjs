// What player/js may install, checked without installing it: exact versions, every package from npm's own registry with
// an integrity hash, and the settings that keep install scripts off.
const REGISTRY = "https://registry.npmjs.org/";

/** What is wrong with a package.json, its package-lock.json and .npmrc; empty when nothing is. */
export function problems(manifest, lock, npmrc) {
  const out = [];
  for (const kind of ["dependencies", "devDependencies", "optionalDependencies"]) {
    for (const [name, version] of Object.entries(manifest[kind] ?? {})) {
      if (!/^\d+\.\d+\.\d+$/.test(version)) out.push(`${name}: "${version}" isn't an exact version`);
    }
  }
  if (lock.lockfileVersion !== 3) out.push(`package-lock.json is version ${lock.lockfileVersion}, not 3`);
  for (const [at, p] of Object.entries(lock.packages)) {
    if (at === "") {
      if (p.name !== manifest.name) out.push(`package-lock.json is for ${p.name}, not ${manifest.name}`);
      continue;
    }
    // Inside another package's archive, which that package's hash covers.
    if (p.inBundle) continue;
    if (p.link) out.push(`${at}: a link`);
    else if (!p.resolved?.startsWith(REGISTRY)) out.push(`${at}: from ${p.resolved ?? "nowhere"}, not ${REGISTRY}`);
    if (!p.link && !/^sha512-/.test(p.integrity ?? "")) out.push(`${at}: no sha512 integrity hash`);
  }
  const set = new Set(npmrc.split("\n").map((l) => l.trim()));
  for (const want of [`registry=${REGISTRY}`, "ignore-scripts=true"]) if (!set.has(want)) out.push(`.npmrc doesn't say ${want}`);
  if (manifest.private !== true) out.push('package.json isn\'t "private": true: publishing needs the owner\'s yes');
  for (const name of ["preinstall", "install", "postinstall", "prepare"]) {
    if (manifest.scripts?.[name]) out.push(`package.json has a ${name} script`);
  }
  return out;
}
