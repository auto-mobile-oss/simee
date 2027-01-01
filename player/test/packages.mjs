// What player/js may install, checked without installing it: the packages the owner allowed, at exact versions, every one
// from npm's own registry with an integrity hash, and the settings that keep install scripts off. The lock file is what
// `npm ci` believes, so nothing it says about itself is taken on trust.
const REGISTRY = "https://registry.npmjs.org/";

/** The direct dependencies the owner allowed (#6293). A new one needs their yes, then a line here. */
export const ALLOWED = [
  "@base-ui/react",
  "@tailwindcss/vite",
  "@types/react",
  "@types/react-dom",
  "@vitejs/plugin-react",
  "class-variance-authority",
  "clsx",
  "lucide-react",
  "radix-ui",
  "react",
  "react-dom",
  "tailwind-merge",
  "tailwindcss",
  "typescript",
  "vite",
];

/** All of .npmrc, comments aside: npm takes the last of two lines, and `@scope:registry` moves a scope elsewhere. */
const NPMRC = [
  `registry=${REGISTRY}`,
  "ignore-scripts=true",
  "save-exact=true",
  "engine-strict=true",
  "audit=false",
  "fund=false",
  "update-notifier=false",
];

/** What is wrong with a package.json, its package-lock.json and .npmrc; empty when nothing is. */
export function problems(manifest, lock, npmrc) {
  const out = [];
  for (const kind of ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]) {
    for (const [name, version] of Object.entries(manifest[kind] ?? {})) {
      if (!ALLOWED.includes(name)) out.push(`${name}: not in the list of allowed packages`);
      // A peer dependency is the page's own copy, so it is a range.
      if (kind !== "peerDependencies" && !/^\d+\.\d+\.\d+$/.test(version)) out.push(`${name}: "${version}" isn't an exact version`);
    }
  }
  for (const key of ["overrides", "workspaces"]) if (manifest[key]) out.push(`package.json has ${key}`);

  if (lock.lockfileVersion !== 3) out.push(`package-lock.json is version ${lock.lockfileVersion}, not 3`);
  for (const [at, p] of Object.entries(lock.packages)) {
    if (at === "") {
      if (p.name !== manifest.name) out.push(`package-lock.json is for ${p.name}, not ${manifest.name}`);
      continue;
    }
    const cut = at.lastIndexOf("node_modules/");
    const name = at.slice(cut + "node_modules/".length);
    // Inside its parent's archive, which the parent's hash covers: the parent says so, and there is nothing to fetch.
    const parent = cut > 0 ? lock.packages[at.slice(0, cut - 1)] : undefined;
    const bundled = Array.isArray(parent?.bundleDependencies) && parent.bundleDependencies.includes(name);
    if (bundled && !p.link && p.resolved === undefined && p.integrity === undefined) continue;
    if (p.link) {
      out.push(`${at}: a link`);
      continue;
    }
    // Semver and nothing more: `8.4.6/../../evil` would make an address of its own.
    if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(p.version ?? "")) out.push(`${at}: "${p.version}" isn't a version`);
    const archive = `${REGISTRY}${name}/-/${name.split("/").at(-1)}-${p.version}.tgz`;
    if (cut < 0 || p.resolved !== archive) out.push(`${at}: from ${p.resolved ?? "nowhere"}, not ${archive}`);
    if (!/^sha512-[A-Za-z0-9+/]{86}==$/.test(p.integrity ?? "")) out.push(`${at}: no sha512 integrity hash`);
  }

  const settings = npmrc.split("\n").map((l) => l.trim()).filter((l) => l && !/^[#;]/.test(l));
  for (const want of NPMRC) if (!settings.includes(want)) out.push(`.npmrc doesn't say ${want}`);
  settings.forEach((l, i) => {
    if (!NPMRC.includes(l) || settings.indexOf(l) !== i) out.push(`.npmrc has a line of its own: ${l}`);
  });

  if (manifest.private !== true) out.push('package.json isn\'t "private": true: publishing needs the owner\'s yes');
  for (const script of ["preinstall", "install", "postinstall", "prepare"]) {
    if (manifest.scripts?.[script]) out.push(`package.json has a ${script} script`);
  }
  return out;
}
