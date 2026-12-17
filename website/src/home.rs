//! The landing page: what simee is and why to use it, then the evidence. A hero (the headline,
//! the README's lede, the install line and the desktop window), four headline measurements, what
//! it does in six cards, then the README's own Performance table and Quick start, and where to
//! read on. Every number is the README's own, read from its Performance table at build time; the
//! page adds words, never figures.

use rune::{Cx, El, TextStyle, col, el, memo, row, text};

use crate::content::{self, REPO};
use crate::tokens::*;
use crate::ui::{MdCx, caption, link_text, markdown, prose, section};
use crate::{State, md_cx, shot};

/// The hero's headline.
pub const HEADLINE: &str = "iOS simulators and Android emulators that boot fast, run headless and answer to code.";

/// The install line the hero shows: the README's first.
pub const INSTALL: &str = "brew install kaeawc/tap/simee";

/// The README sections the page quotes.
pub const README_SECTIONS: [&str; 2] = ["Performance", "Quick start"];

/// The desktop window's screenshot, width over height (`docs/desktop.png`, 2680x1740).
const WINDOW: f32 = 2680.0 / 1740.0;

/// Which side of a "simee, Android / iOS" cell a headline number reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Android,
    // No iOS cell is a headline tile now (the README's iOS screenshot figure isn't one); kept so a
    // tile can read the iOS side again without reshaping `stat_values`.
    #[allow(dead_code)]
    Ios,
}

/// A headline measurement: the README Performance row it reads, which side, its label and the
/// stock tool it is set against (the table's column).
pub struct Stat {
    pub row: &'static str,
    pub side: Side,
    pub label: &'static str,
    pub stock: &'static str,
}

/// The four numbers the hero leads with, each a cell of the README's Performance table.
pub const STATS: [Stat; 4] = [
    Stat { row: "Cold boot, a new device", side: Side::Android, label: "Android cold boot", stock: "SDK emulator" },
    Stat { row: "Warm boot", side: Side::Android, label: "Android warm boot", stock: "SDK emulator" },
    Stat {
        row: "Peak memory of the process tree, warm (Android: RSS; iOS: `footprint`)",
        side: Side::Android,
        label: "Android peak RSS, warm",
        stock: "SDK emulator",
    },
    Stat {
        row: "Janky frames swiping the launcher, phone",
        side: Side::Android,
        label: "Android janky frames, launcher swipe",
        stock: "SDK emulator",
    },
];

/// A [`Stat`]'s figures from the README: simee's value and the stock tool's.
pub fn stat_values(stat: &Stat) -> Option<(String, String)> {
    let perf = content::readme_section(README_SECTIONS[0]);
    let cells: Vec<String> = perf
        .lines()
        .filter(|l| l.starts_with('|'))
        .map(|l| l.trim().trim_matches('|').split('|').map(|c| c.trim().replace("**", "")).collect::<Vec<_>>())
        .find(|c| c.first().map(String::as_str) == Some(stat.row))?;
    let (android, ios) = cells.get(1)?.split_once(" / ")?;
    let (ours, stock_col) = match stat.side {
        Side::Android => (android.trim(), 2),
        Side::Ios => (ios.trim(), 3),
    };
    let stock = cells.get(stock_col)?.trim();
    let measured = |v: &str| v.chars().next().is_some_and(|c| c.is_ascii_digit());
    (measured(ours) && measured(stock)).then(|| (ours.to_owned(), stock.to_owned()))
}

/// What simee does, a card each: title, text and where to read on.
pub const FEATURES: [(&str, &str, &str, &str); 6] = [
    (
        "drop-in",
        "A drop-in for the stock tools",
        "Each device looks like the stock one: `adb`, `adb emu`, `simctl` and your test harnesses drive it unchanged. Android boots unmodified SDK system images, with no Android Studio and no Java.",
        "/docs/comparison/",
    ),
    (
        "one-core",
        "Both platforms, one interface",
        "One CLI, one JSON socket API and one desktop window for iOS and Android. Every capability has a native path and a stock-tool path behind the same method, and the result says which one ran.",
        "/docs/api/",
    ),
    (
        "agents",
        "Built for automation and agents",
        "`simee mcp` turns every method into a tool an agent can call, with long jobs as tasks and a live device view. Tap, type, observe the UI tree and screenshot from code, headless.",
        "/docs/mcp/",
    ),
    (
        "inspect",
        "See inside the device",
        "Processes, sockets and traffic per process, app containers and preferences, rendering overlays, per-device network shaping without root, and audio capture without a driver.",
        "/debugging/",
    ),
    (
        "anywhere",
        "Runs where emulators couldn't",
        "Android on Apple silicon through Hypervisor.framework, on x86_64 Linux with KVM, and on Linux cloud and CI machines with no KVM and no GPU, where the stock emulator barely boots.",
        "/benchmarks/",
    ),
    (
        "form-factors",
        "Every form factor",
        "Phones, tablets, foldables, watches, TVs, cars and headsets on both platforms, each with its own inputs: hinge, Digital Crown, Siri Remote, D-pad, vehicle properties and XR head pose.",
        "/devices/",
    ),
];

pub fn page(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    // The quoted sections have no images (a test checks): the memo rebuilds for the column's
    // width, which sizes Table 1, not for a picture arriving.
    let mc = md_cx(s, cx, bp);
    let version = (bp, dark(), mc.column.to_bits());
    col().key("home").w_full().child(hero(s, cx, bp)).child(stats(bp)).child(features(bp)).child(memo("body", version, || body(&mc, bp)))
}

fn hero(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    let headline = if bp.phone() { TextStyle::new(30.0, 700.0).lh(38.0) } else { TextStyle::new(44.0, 700.0).lh(52.0) };
    col()
        .key("hero")
        .role("region")
        .label("simee")
        .w_full()
        .pt(if bp.phone() { 28.0 } else { 56.0 })
        .child(
            col()
                .key("hero-copy")
                .w_full()
                .max_w(MEASURE + 120.0)
                .gap(14.0)
                .child(text("Open source · iOS and Android · Rust").key("kicker").font(SMALL).color(link()).wrap())
                .child(text(HEADLINE).key("headline").role("heading").level(1).font(headline).color(fg()).wrap().selectable(true))
                .child(prose("lede", &content::readme_lede_code(), BODY, fg2()))
                .child(actions()),
        )
        .child(
            col()
                .key("fig1")
                .role("figure")
                .w_full()
                .mt(if bp.phone() { 28.0 } else { 40.0 })
                .gap(8.0)
                .child(shot(s, cx, "desktop.png", "The simee desktop window: iOS and Android devices in one list with an iPhone and a Pixel booted, the iPhone's screen, and its tools panel with render overlays, accessibility, hardware and audio controls", WINDOW).radius(10.0))
                .child(text("The desktop window: every iOS and Android device in one list, and the controls the stock tools keep in menus or don't have.").key("fig1-cap").font(SMALL).color(fg2()).wrap()),
        )
}

/// The install line and the two ways on: the quick start and the source.
fn actions() -> El {
    let install = row()
        .key("install")
        .gap(10.0)
        .center_y()
        .padding(12.0)
        .radius(8.0)
        .fill(code_bg())
        .border(1.0, rule_faint())
        .shrink()
        .child(text("$").key("install-prompt").font(MONO_15).color(fg2()).a11y_hidden())
        .child(text(INSTALL).key("install-cmd").font(MONO_15).color(fg()).selectable(true).wrap().shrink());
    let button = |key: &str, label: &str, href: &str, primary: bool| {
        let b = row().key(key.to_owned()).href(href).hover_group().center_y().padding(12.0).px(18.0).radius(8.0);
        let b = if primary { b.fill(link()) } else { b.border(1.0, rule_faint()) };
        b.child(text(label.to_owned()).font(BOLD).color(if primary { bg() } else { fg() }))
    };
    row()
        .key("actions")
        .w_full()
        .gap(12.0)
        .flex_wrap()
        .center_y()
        .mt(6.0)
        .child(install)
        .child(button("cta-start", "Get started", "#quick-start", true))
        .child(button("cta-source", "Source on GitHub", REPO, false))
}

/// The headline measurements, each against its stock tool.
fn stats(bp: Bp) -> El {
    let mut tiles = row().key("stats-row").w_full().gap(16.0).flex_wrap().items_stretch();
    for (i, stat) in STATS.iter().enumerate() {
        let Some((ours, stock)) = stat_values(stat) else { continue };
        tiles = tiles.child(
            col()
                .key(format!("stat-{i}"))
                .role("group")
                .label(format!("{}: {ours}, {}: {stock}", stat.label, stat.stock))
                .w(0.0)
                .grow(1.0)
                .min_w(150.0)
                .gap(4.0)
                .padding(18.0)
                .radius(10.0)
                .border(1.0, rule_faint())
                .child(text(ours).key(format!("stat-{i}-v")).font(if bp.phone() { STAT_PHONE } else { STAT }).color(link()))
                .child(text(stat.label).key(format!("stat-{i}-l")).font(BOLD).color(fg()).wrap())
                .child(text(format!("{}: {stock}", stat.stock)).key(format!("stat-{i}-s")).font(SMALL).color(fg2()).wrap()),
        );
    }
    col()
        .key("stats")
        .role("region")
        .label("Headline measurements")
        .w_full()
        .pt(if bp.phone() { 32.0 } else { 48.0 })
        .gap(10.0)
        .child(tiles)
        .child(
            row()
                .key("stats-note")
                .w_full()
                .gap(6.0)
                .flex_wrap()
                .child(
                    text("Medians of 3 or more on one M3 Max, against the stock tools on the same host and day.")
                        .key("stats-note-t")
                        .font(SMALL)
                        .color(fg2())
                        .wrap()
                        .shrink(),
                )
                .child(link_text("stats-note-a", "How each was measured", "/benchmarks/", SMALL)),
        )
}

/// What simee does, six cards.
fn features(bp: Bp) -> El {
    let mut grid = row().key("features-grid").w_full().gap(16.0).flex_wrap().items_stretch();
    for (key, title, body, href) in FEATURES {
        grid = grid.child(
            col()
                .key(format!("f-{key}"))
                .role("article")
                .w(0.0)
                .grow(1.0)
                .min_w(260.0)
                .gap(8.0)
                .padding(20.0)
                .radius(10.0)
                .border(1.0, rule_faint())
                .child(text(title).key(format!("f-{key}-h")).role("heading").level(3).font(BOLD).color(fg()).wrap())
                .child(prose(&format!("f-{key}-p"), body, SMALL, fg2()))
                .child(el().key(format!("f-{key}-gap")).grow(1.0))
                .child(link_text(&format!("f-{key}-a"), "Read more", href, SMALL)),
        );
    }
    section("why", "", "Why simee", bp).child(grid)
}

fn body(mc: &MdCx, bp: Bp) -> El {
    let performance = strip_heading(&content::readme_section(README_SECTIONS[0]));
    let quick = content::without_tables(&strip_heading(&content::readme_section(README_SECTIONS[1])));
    col()
        .key("paper")
        .w_full()
        .child(
            section("performance", "", "Performance against the stock tools", bp)
                .child(caption(
                    "t1-cap",
                    "Table 1",
                    "simee against the stock tools, a measure a row: Android against the SDK emulator (QEMU), iOS against Simulator.app.",
                ))
                .child(markdown("t1-md", &performance, mc)),
        )
        .child(section("quick-start", "", "Quick start", bp).child(markdown("qs-md", &quick, mc)))
        .child(further(bp))
}

fn strip_heading(md: &str) -> String {
    md.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_owned())
}

/// Where to read on, numbered as a paper's references.
fn further(bp: Bp) -> El {
    let refs: [(&str, &str); 6] = [
        ("Benchmarks: every comparison, its host and how to rerun it", "/benchmarks/"),
        ("Debugging: what simee shows of a device that the stock tools don't", "/debugging/"),
        ("Limitations: what doesn't work yet", "/limitations/"),
        ("Device concepts: every form factor on both platforms", "/devices/"),
        ("Documentation", "/docs/"),
        ("Source code (Apache-2.0)", REPO),
    ];
    let mut list = col().key("refs-list").role("list").w_full().gap(4.0);
    for (i, (label, href)) in refs.iter().enumerate() {
        list = list.child(
            el().key(format!("ref-{i}")).role("listitem").w_full().child(
                row()
                    .key(format!("ref-{i}-row"))
                    .w_full()
                    .gap(10.0)
                    .items_start()
                    .child(text(format!("[{}]", i + 1)).font(BODY).color(fg2()).w(30.0))
                    .child(link_text(&format!("ref-{i}-a"), label, href, BODY).w(0.0).grow(1.0)),
            ),
        );
    }
    section("further", "", "Further reading", bp).child(list)
}
