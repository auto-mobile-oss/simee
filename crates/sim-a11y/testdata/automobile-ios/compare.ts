// AutoMobile's own converter over an iOS observe frame of simee's, to compare with `view: automobile`.
//
//   bun compare.ts <auto-mobile checkout> <raw frame> [<view frame>]
//
// For a live simulator, with nothing moving on it:
//
//   simee observe <udid> > raw.json
//   simee observe <udid> --view automobile > view.json
//
// The raw frame is `observe`'s answer, the view frame `observe {view: automobile}`'s on the same
// screen. Prints AutoMobile's top-level nodes; with a view frame, the nodes that differ, and exits 1
// when any does. The runner's half (names, what it leaves out) is written here on its own, not from
// `ios_automobile.rs`; the converter and the ids are AutoMobile's code.
const [checkout, rawPath, viewPath] = process.argv.slice(2);
const { convertToViewHierarchyResult } = await import(
  `${checkout}/src/features/observe/ios/IosHierarchyConverter.ts`
);
const read = async (path: string) => JSON.parse(await Bun.file(path).text());
const raw = await read(rawPath);

// XCUIElementType: class, role, and c(lickable), s(crollable), k (checkable), t(ext input).
const TYPES: Record<number, [string, string?, string?]> = {
  1: ["XCUIApplication"], 2: ["UIWindow"], 5: ["UIActionSheet", "", "c"], 7: ["UIAlertController", "", "c"],
  9: ["UIButton", "button", "c"], 10: ["UIView", "radio", "ck"], 12: ["UIView", "checkbox", "ck"],
  19: ["UIKeyboard"], 20: ["UIKeyboardKey", "", "c"], 21: ["UINavigationBar"], 22: ["UITabBar", "", "c"],
  24: ["UIToolbar"], 26: ["UITableView", "list", "s"], 32: ["UICollectionView", "list", "s"],
  33: ["UISlider", "slider", "c"], 35: ["UIProgressView", "progressbar"], 36: ["UIActivityIndicatorView"],
  37: ["UISegmentedControl", "", "c"], 38: ["UIPickerView", "", "c"], 40: ["UISwitch", "switch", "ck"],
  42: ["UILink", "link", "c"], 43: ["UIImageView", "image", "c"], 44: ["SBIconView", "button", "c"],
  45: ["UISearchBar", "textfield", "ct"], 46: ["UIScrollView", "", "s"], 48: ["UILabel", "text"],
  49: ["UITextField", "textfield", "ct"], 50: ["UISecureTextField", "textfield", "ct"],
  51: ["UIDatePicker", "", "c"], 52: ["UITextView", "textfield", "cst"], 58: ["WKWebView", "", "s"],
  75: ["UITableViewCell", "listitem", "c"], 79: ["UIStepper", "", "c"], 80: ["UIView", "tab", "c"],
};
const ALERTS = ["_UIAlertControllerPhoneTVMacView", "_UIAlertControllerView", "UIAlertController", "UIAlertView"];
const MODALS = ["UIAlertController", "UIActionSheet"];
const SHELL = "com.apple.springboard";

const { scale, width, height } = raw.displays[0];
const area = (b: any) => b && b.width > 0 && b.height > 0;
const anyArea = (n: any): boolean => n.children.some((c: any) => area(c.bounds) || anyArea(c));
const walk = (n: any): any[] => [n, ...n.children.flatMap(walk)];

function type(n: any): number {
  const t = n.native.automation_type ?? 0;
  if (t === 5 || t === 7) return t;
  if (ALERTS.includes(n.native.class) || ALERTS.includes(n.native.base_class)) return 7;
  if (n.native.flags?.includes("password")) return 50;
  return t === 0 && n.role === "text_field" ? 49 : t;
}
const isModal = (n: any) => [5, 7].includes(type(n));

function included(n: any): boolean {
  if (n.native.duplicate_of) return false;
  if (!area(n.bounds)) return anyArea(n);
  const { x, y, width: w, height: h } = n.bounds;
  const m = 50 * scale;
  return x < width + m && y < height + m && x + w > -m && y + h > -m;
}

let generated = 0;
function runner(n: any, modals: any[] | null): any {
  const [className, role, flags = ""] = TYPES[type(n)] ?? ["UIView"];
  const on = (v: unknown) => (v ? "true" : undefined);
  const enabled = n.enabled !== false;
  const point = (px: number) => Math.trunc(px / scale);
  const b = n.bounds;
  const children = n.children.flatMap((c: any) => {
    if (modals && isModal(c)) {
      modals.push(c);
      return [];
    }
    return included(c) ? [runner(c, modals)] : [];
  });
  return {
    className,
    text: n.label ?? undefined,
    value: flags.includes("t") ? (n.value ?? undefined) : undefined,
    resourceId: n.identifier ?? undefined,
    viewId: n.identifier ?? `00000000-0000-0000-0000-${(generated++).toString(16).padStart(12, "0")}`,
    bounds: area(b)
      ? { left: point(b.x), top: point(b.y), right: point(b.x + b.width), bottom: point(b.y + b.height) }
      : undefined,
    role: n.heading ? "heading" : role || undefined,
    hintText: n.hint ?? undefined,
    clickable: on(enabled && flags.includes("c")),
    focused: on(n.focused),
    scrollable: on(flags.includes("s")),
    password: on(n.native.flags?.includes("password")),
    checkable: on(flags.includes("k")),
    checked: on(flags.includes("k") && n.checked),
    selected: on(n.selected),
    semanticLinks: role === "link" && n.label ? [{ text: n.label, occurrence: 0 }] : undefined,
    actions: enabled && flags.includes("t") ? ["set_text", "clear_text"] : undefined,
    node: children.length > 0 ? children : undefined,
  };
}

// `containsOnlyUnprotectedScrollBarNoise`: a bare view around scroll bars only goes with them.
const isBar = (n: any) => (n.text ?? "").toLowerCase().includes("scroll bar") && !n.resourceId;
const bare = (n: any) =>
  n.className === "UIView" && !["text", "value", "resourceId", "role", "focused", "selected"].some((k) => n[k]);
function flat(n: any): any[] {
  return bare(n) ? (n.node ?? []).flatMap(flat) : [n];
}
function dropBars(n: any): any {
  const node = n.node?.map(dropBars).filter((c: any) => {
    const left = bare(c) ? flat(c) : [];
    return left.length === 0 || !left.every(isBar);
  });
  return { ...n, node: node?.length ? node : undefined };
}

// The app in front, as `ios_identity` has it: a view service's screen is its host's.
const apps = raw.windows.filter((w: any) => w.root && ["app", "alert"].includes(w.kind) && w.app !== SHELL);
const front = apps.find((w: any) => w.focused) ?? apps.sort((a: any, b: any) => b.layer - a.layer)[0];
const host = apps.find(
  (w: any) => w.app !== front?.app && walk(w.root).some((n: any) => n.native.remote_app === front?.app),
);
const bundle = (host ?? front)?.app ?? SHELL;
const modals: any[] = [];
const windows = [...raw.windows]
  .filter((w: any) => w.root)
  .sort((a: any, b: any) => a.layer - b.layer)
  .flatMap((w: any) => {
    if (w.app === bundle || (w.kind === "keyboard" && w.app === front?.app)) return [runner(w.root, modals)];
    if (w.app === SHELL && w.kind !== "keyboard") runner(w.root, modals);
    return [];
  });
const root = {
  className: "XCUIApplication",
  node: [...windows, ...modals.filter(included).map((m) => runner(m, null))].map(dropBars),
};
const tops = convertToViewHierarchyResult({ updatedAt: 0, hierarchy: root }).hierarchy.node.node ?? [];

const sorted = (v: any): any =>
  Array.isArray(v)
    ? v.map(sorted)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sorted(v[k])]))
      : v;

if (!viewPath) {
  console.log(JSON.stringify(sorted(tops), null, 1));
} else {
  const view = await read(viewPath);
  const strip = (n: any): any => ({
    $: n.$,
    ...(n.extras && { extras: n.extras }),
    ...(n.children.length > 0 && { node: n.children.map(strip) }),
  });
  const all = view.windows.flatMap((w: any) => (w.root.$ ? [w.root] : w.root.children)).map(strip);
  const ours = [
    ...all.filter((n: any) => !MODALS.includes(n.$.class)),
    ...all.filter((n: any) => MODALS.includes(n.$.class)),
  ];
  let differ = 0;
  const same = (a: any, b: any, path: string) => {
    const own = (n: any) => JSON.stringify(sorted({ $: n?.$, extras: n?.extras }));
    if (own(a) !== own(b)) {
      differ++;
      console.log(`${path}\n  AutoMobile ${own(a)}\n  simee      ${own(b)}`);
    }
    const [x, y] = [a?.node ?? [], b?.node ?? []];
    for (let i = 0; i < Math.max(x.length, y.length); i++) same(x[i], y[i], `${path}.${i}`);
  };
  same({ node: tops }, { node: ours }, "top");
  console.log(`${differ} nodes differ`);
  process.exit(differ ? 1 : 0);
}
