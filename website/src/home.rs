//! The landing page: a claim, then a figure for each thing simee does, with a line apiece, and
//! where the stock tools are still ahead. The figures move: the charts grow and the commands type
//! when they come on screen, the desktop window and the device stills change view, and
//! `public/motion.js` plays two loops. Every measured number is the README's own, read from its
//! Performance table at build time; the page adds words, never figures.

use rune::{Cx, El, SurfaceFit, TextStyle, col, el, row, text};

use crate::content::{self, REPO};
use crate::tokens::*;
use crate::ui::{centered, link_text, prose, section};
use crate::{State, pictures};

/// The hero's headline.
pub const HEADLINE: &str = "Simulators and emulators, without the baggage.";

/// The line under it.
const LEDE: &str = "iOS and Android. Headless. Your `adb` and `simctl` scripts keep working.";

/// The install line the hero shows: the README's first.
pub const INSTALL: &str = "brew install kaeawc/tap/simee";

/// The README section the charts read.
pub const README_SECTIONS: [&str; 1] = ["Performance"];

/// The desktop window's two figures, width over height (the desktop's 1340x870 window).
const WINDOW: f32 = 1340.0 / 870.0;
/// The loops' shape (480x568).
const LOOP: f32 = 480.0 / 568.0;
/// A turning still's shape (360x464).
const STILL: f32 = 360.0 / 464.0;

/// Which side of a "simee, Android / iOS" cell a number reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Android,
    Ios,
}

/// A chart: the README Performance row it reads, which side, its title, the stock tool it is set
/// against and the unit both cells are in.
pub struct Stat {
    pub row: &'static str,
    pub side: Side,
    pub label: &'static str,
    pub stock: &'static str,
    pub unit: &'static str,
}

const SCREENSHOT: &str = "Screenshot as a command, median, with `simee serve` running";

pub const STATS: [Stat; 4] = [
    Stat { row: SCREENSHOT, side: Side::Android, label: "Android screenshot", stock: "adb", unit: "ms" },
    Stat { row: SCREENSHOT, side: Side::Ios, label: "iOS screenshot", stock: "simctl", unit: "ms" },
    Stat { row: "Warm boot", side: Side::Android, label: "Android warm boot", stock: "SDK emulator*", unit: "s" },
    Stat { row: "Cold boot, a new device", side: Side::Android, label: "Android cold boot", stock: "SDK emulator*", unit: "s" },
];

/// A [`Stat`]'s figures from the README: simee's value and the stock tool's, without the units
/// and notes after them.
pub fn stat_values(stat: &Stat) -> Option<(String, String)> {
    let perf = content::readme_section(README_SECTIONS[0]);
    let cells: Vec<String> = perf
        .lines()
        .filter(|l| l.starts_with('|'))
        .map(|l| l.trim().trim_matches('|').split('|').map(|c| c.trim().replace("**", "")).collect::<Vec<_>>())
        .find(|c| c.first().map(String::as_str) == Some(stat.row))?;
    let (android, ios) = cells.get(1)?.split_once(" / ")?;
    let (ours, stock_col) = match stat.side {
        Side::Android => (android, 2),
        Side::Ios => (ios, 3),
    };
    let number = |v: &str| {
        let mut words = v.split_whitespace();
        let n = words.next()?;
        (n.parse::<f32>().is_ok() && words.next() == Some(stat.unit)).then(|| n.to_owned())
    };
    Some((number(ours)?, number(cells.get(stock_col)?)?))
}

/// How far a figure that started when it came on screen (`seen`) has got over `seconds`, 0 to 1.
/// Complete under reduced motion and in the exported page; in a browser, empty until seen.
fn progress(s: &State, cx: &Cx<State>, seen: Option<f64>, seconds: f64) -> f32 {
    if cx.is_reduced_motion() {
        return 1.0;
    }
    match seen {
        Some(t0) => ((s.t - t0) / seconds).clamp(0.0, 1.0) as f32,
        None if cfg!(target_arch = "wasm32") => 0.0,
        None => 1.0,
    }
}

pub fn page(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    col()
        .key("home")
        .w_full()
        .child(hero(s, cx, bp))
        .child(speed(s, cx, bp))
        .child(devices(s, cx, bp))
        .child(inside(s, cx, bp))
        .child(agents(s, cx, bp))
        .child(limits(bp))
}

/// A picture without a frame, holding its box at `aspect` before it arrives.
fn picture(s: &State, cx: &Cx<State>, key: &str, name: &str, alt: &str, aspect: f32) -> El {
    let mut e = el().key(key.to_owned()).role("image").label(alt.to_owned()).w_full().aspect_ratio(aspect).radius(6.0);
    if let Some(img) = pictures(s, cx).src(&format!("/img/{name}")) {
        e = e.pixels_fit(img.pixels(), SurfaceFit::Fit);
    }
    e
}

fn hero(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    let headline = if bp.phone() { TextStyle::new(32.0, 700.0).lh(38.0) } else { TextStyle::new(52.0, 700.0).lh(60.0) };
    // The window in its two views, by turns.
    let flat = !cx.is_reduced_motion() && (s.t / 5.0) as u64 % 2 == 1;
    let (name, other) = if flat { ("window.webp", "window-3d.webp") } else { ("window-3d.webp", "window.webp") };
    // Ask for the other one too, so it has arrived by its turn.
    let _ = pictures(s, cx).src(&format!("/img/{other}"));
    col()
        .key("hero")
        .role("region")
        .label("simee")
        .w_full()
        .pt(if bp.phone() { 28.0 } else { 56.0 })
        .items_center()
        .gap(14.0)
        .child(centered("headline", HEADLINE, headline, fg()).role("heading").level(1))
        .child(prose("lede", LEDE, BODY, fg2()))
        .child(actions())
        .child(
            col()
                .key("fig1")
                .role("figure")
                .w_full()
                .mt(if bp.phone() { 16.0 } else { 24.0 })
                .gap(8.0)
                .child(picture(s, cx, "fig1-window", name, "The simee desktop window with iOS and Android devices and its tools", WINDOW))
                .child(text("Every iOS and Android device in one window.").key("fig1-cap").font(SMALL).color(fg2()).wrap()),
        )
}

/// The install line and the two ways on: installing and the source.
fn actions() -> El {
    let install = row()
        .key("install")
        .gap(10.0)
        .center_y()
        .padding(12.0)
        .fill(code_bg())
        .border(1.0, rule_faint())
        .shrink()
        .child(text("$").key("install-prompt").font(MONO_15).color(fg2()).a11y_hidden())
        .child(text(INSTALL).key("install-cmd").font(MONO_15).color(fg()).selectable(true).wrap().shrink());
    let button = |key: &str, label: &str, href: String, primary: bool| {
        let b = row().key(key.to_owned()).href(href).hover_group().center_y().padding(12.0).px(18.0).radius(8.0);
        let b = if primary { b.fill(link()) } else { b.border(1.0, rule_faint()) };
        b.child(text(label.to_owned()).font(BOLD).color(if primary { bg() } else { fg() }))
    };
    row()
        .key("actions")
        .w_full()
        .gap(12.0)
        .flex_wrap()
        .justify_center()
        .center_y()
        .child(install)
        .child(button("cta-start", "Get started", format!("{REPO}/blob/main/docs/install.md"), true))
        .child(button("cta-source", "Source on GitHub", REPO.to_owned(), false))
}

/// A numbered section: its heading, one line, then the figure.
fn part(id: &str, number: &str, title: &str, line: &str, bp: Bp) -> El {
    section(id, number, title, bp).child(prose(&format!("{id}-line"), line, BODY, fg2()).mb(14.0))
}

/// One chart: simee's bar and the stock tool's, drawn to the same scale.
fn chart(i: usize, stat: &Stat, grown: f32, bp: Bp) -> Option<El> {
    let (ours, stock) = stat_values(stat)?;
    let (a, b) = (ours.parse::<f32>().ok()?, stock.parse::<f32>().ok()?);
    let max = a.max(b);
    let bar = |key: String, who: &str, value: &str, share: f32, color: rune::Color| {
        let w = (share * grown).max(0.005);
        row()
            .key(key.clone())
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(who.to_owned()).key(format!("{key}-who")).font(SMALL).color(fg()).w(112.0))
            .child(
                row()
                    .key(format!("{key}-track"))
                    .w(0.0)
                    .grow(1.0)
                    .child(el().key(format!("{key}-bar")).w(0.0).grow(w).h(14.0).fill(color))
                    .child(el().key(format!("{key}-rest")).w(0.0).grow(1.0 - w)),
            )
            .child(text(format!("{value} {}", stat.unit)).key(format!("{key}-v")).font(SMALL).color(fg()).w(72.0))
    };
    Some(
        col()
            .key(format!("stat-{i}"))
            .role("group")
            .label(format!("{}: simee {ours} {}, {} {stock} {}", stat.label, stat.unit, stat.stock, stat.unit))
            .w(0.0)
            .grow(1.0)
            // Two to a row where the page is wide.
            .min_w(if bp.phone() { 280.0 } else { 400.0 })
            .gap(4.0)
            .child(text(stat.label).key(format!("stat-{i}-l")).font(BOLD).color(fg()).wrap())
            .child(bar(format!("stat-{i}-ours"), "simee", &ours, a / max, link()))
            .child(bar(format!("stat-{i}-stock"), stat.stock, &stock, b / max, rule_faint())),
    )
}

fn speed(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    let grown = progress(s, cx, s.charts_seen, 1.1);
    let mut grid = row().key("charts").w_full().gap(28.0).flex_wrap().py(16.0).on_visible(|s: &mut State, on, _| {
        if on {
            s.charts_seen.get_or_insert(s.t);
        }
    });
    // A grid too tall to be half on a phone's screen at once still counts: `on_visible` asks
    // half of what could fit.
    for (i, stat) in STATS.iter().enumerate() {
        grid = grid.children(chart(i, stat, grown, bp));
    }
    part("speed", "1", "Speed", "The steps a test repeats all day are cheap.", bp)
        .child(el().key("charts-top").w_full().h(1.0).fill(rule()).a11y_hidden())
        .child(grid)
        .child(el().key("charts-end").w_full().h(1.0).fill(rule()).a11y_hidden())
        .child(
            text("Medians of 3 or more on one M3 Max: screenshots 2026-12-29 and 30, boots 2026-11-24. *The SDK emulator most likely drew on the CPU.")
                .key("charts-note")
                .font(SMALL)
                .color(fg2())
                .wrap()
                .mt(8.0),
        )
        .child(link_text("charts-more", "Every comparison, and how each was measured", "/benchmarks/", SMALL))
}

/// A loop's box: its poster, over which `public/motion.js` lays the video.
fn loop_box(s: &State, cx: &Cx<State>, id: &str, poster: &str, alt: &str) -> El {
    col()
        .key(format!("{id}-row"))
        .w_full()
        .items_center()
        .child(col().key(format!("{id}-frame")).w_full().max_w(420.0).child(picture(s, cx, id, poster, alt, LOOP)))
}

fn devices(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    // Each body turns a view every second and a half.
    let view = if cx.is_reduced_motion() { 0 } else { (s.t / 1.5) as usize % content::TURN_VIEWS.len() };
    let mut strip = row().key("strip").w_full().gap(8.0).flex_wrap().justify_center().mt(12.0);
    for (body, name) in content::TURN_BODIES {
        // Every view is asked for, so the next has arrived by its turn.
        for v in content::TURN_VIEWS {
            let _ = pictures(s, cx).src(&format!("/img/{}", content::turn_still(body, v)));
        }
        strip = strip.child(col().key(format!("turn-{body}-box")).w(if bp.phone() { 100.0 } else { 150.0 }).child(picture(
            s,
            cx,
            &format!("turn-{body}"),
            &content::turn_still(body, content::TURN_VIEWS[view]),
            name,
            STILL,
        )));
    }
    part("devices", "2", "Devices", "Phones, foldables, watches, tablets, TVs and cars.", bp)
        .child(loop_box(s, cx, "loop-fold", "poster-fold.webp", "An iPhone Duo, then a Pixel Fold, folding closed and opening again"))
        .child(strip)
        .child(link_text("devices-more", "Every form factor", "/devices/", SMALL).mt(10.0))
}

fn inside(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    part("inside", "3", "See inside", "Processes, sockets, files and preferences. Slow one device's network without root.", bp)
        .child(loop_box(
            s,
            cx,
            "loop-inspect",
            "poster-inspect.webp",
            "The desktop's inspector: network requests, a database table, preferences and logs, with sample data",
        ))
        .child(link_text("inside-more", "What simee shows that the stock tools don't", "/debugging/", SMALL).mt(10.0))
}

/// The commands the agents section types out.
const COMMANDS: [&str; 4] =
    ["simee boot \"iPhone 17\"", "simee tap booted 600 1300", "simee screenshot booted out.png", "simee mcp      # for your agent"];

fn agents(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    let length: usize = COMMANDS.iter().map(|c| c.len()).sum();
    // Typed at 22 characters a second, once, from when it comes on screen.
    let mut typed = (progress(s, cx, s.terminal_seen, length as f64 / 22.0) * length as f32) as usize;
    let mut lines = col().key("terminal").role("group").label(COMMANDS.join("\n")).w_full().py(12.0).on_visible(|s: &mut State, on, _| {
        if on {
            s.terminal_seen.get_or_insert(s.t);
        }
    });
    for (i, command) in COMMANDS.iter().enumerate() {
        let shown = &command[..typed.min(command.len())];
        typed -= shown.len();
        let shown = if shown.is_empty() { " " } else { shown };
        lines = lines.child(text(shown.to_owned()).key(format!("cmd-{i}")).font(MONO_13).color(fg()).wrap().selectable(true));
    }
    part("agents", "4", "Agents", "Every method is on the command line, the socket and MCP.", bp)
        .child(el().key("terminal-top").w_full().h(1.0).fill(rule()).a11y_hidden())
        .child(lines)
        .child(el().key("terminal-end").w_full().h(1.0).fill(rule()).a11y_hidden())
        .child(link_text("agents-more", "The MCP server", "/docs/mcp/", SMALL).mt(8.0))
}

/// Where the stock tools are still ahead.
const LIMITS: [(&str, &str); 4] = [
    ("Whole-machine snapshots", "SDK emulator"),
    ("Installing and launching an app, by a little", "adb"),
    ("Intel Macs", "SDK emulator"),
    ("iOS boot: level, not ahead", "simctl"),
];

fn limits(bp: Bp) -> El {
    let mut table = col().key("limits-list").role("list").w_full();
    for (i, (what, who)) in LIMITS.iter().enumerate() {
        table = table.child(
            col()
                .key(format!("limit-{i}"))
                .role("listitem")
                .w_full()
                .child(
                    row()
                        .key(format!("limit-{i}-row"))
                        .w_full()
                        .gap(12.0)
                        .py(6.0)
                        .items_start()
                        .child(text(*what).key(format!("limit-{i}-what")).font(BODY).color(fg()).wrap().w(0.0).grow(1.0))
                        .child(text(*who).key(format!("limit-{i}-who")).font(BODY).color(fg2()).wrap()),
                )
                .child(el().key(format!("limit-{i}-rule")).w_full().h(1.0).fill(rule_faint()).a11y_hidden()),
        );
    }
    part("limits", "5", "Limits", "Where the stock tools are still ahead.", bp)
        .child(table)
        .child(link_text("limits-more", "Everything that doesn't work yet", "/limitations/", SMALL).mt(10.0))
}
