use pulldown_cmark::{Event, Options, Parser, Tag};
use rune::{Env, Runtime};

use crate::content::{self, DOCS, Doc, block_keys, outline, resolve_links, site_url, slug};
use crate::tokens::Bp;
use crate::{Route, State, view};

fn page(route: Route, width: f32) -> Runtime<State> {
    let mut rt = Runtime::new(State::at(route), view, (width, 900.0), Env::new(true, 2.0));
    for _ in 0..3 {
        rt.frame(0.0);
    }
    rt
}

fn paths(rt: &Runtime<State>) -> Vec<String> {
    rt.elements().into_iter().filter(|e| !e.exiting).map(|e| e.path).collect()
}

/// The static page keeps the narrowest width's tree and switches styles with `@media`, so every
/// width a page is exported at must build the same elements.
#[test]
fn every_page_builds_the_same_tree_at_every_breakpoint() {
    let widths: Vec<f32> = Bp::EXPORT.split(',').map(|w| w.parse().unwrap()).chain([1400.0]).collect();
    for (path, route) in Route::all().into_iter().chain([("/404".to_owned(), Route::NotFound)]) {
        let narrow = paths(&page(route, widths[0]));
        assert!(narrow.iter().any(|p| p.ends_with("main")), "{path} has no main: {narrow:?}");
        for &w in &widths[1..] {
            let wide = paths(&page(route, w));
            let only: Vec<_> = wide.iter().filter(|p| !narrow.contains(p)).chain(narrow.iter().filter(|p| !wide.contains(p))).collect();
            assert!(only.is_empty(), "{path} at {w}: {only:?}");
        }
    }
}

#[test]
fn routes_parse_with_and_without_slashes() {
    assert_eq!(Route::parse("/"), Route::Home);
    assert_eq!(Route::parse("/index.html"), Route::Home);
    assert_eq!(Route::parse("/docs"), Route::Docs);
    assert_eq!(Route::parse("/docs/android/"), Route::Doc(Doc::find("android").unwrap()));
    assert_eq!(Route::parse("/docs/android/index.html"), Route::Doc(Doc::find("android").unwrap()));
    assert_eq!(Route::parse("/docs/research/"), Route::NotFound);
    assert_eq!(Route::parse("/devices/"), Route::Devices);
    assert_eq!(Route::parse("/nope"), Route::NotFound);
}

#[test]
fn every_published_route_parses_back_to_itself() {
    for (path, route) in Route::all() {
        assert_eq!(Route::parse(&path), route, "{path}");
    }
}

#[test]
fn every_doc_has_a_title_and_a_summary() {
    for doc in DOCS {
        assert_ne!(doc.title(), doc.slug, "{} has no # title", doc.slug);
        assert!(!doc.summary().is_empty(), "{} has no first paragraph", doc.slug);
    }
}

#[test]
fn links_resolve_to_site_pages_images_and_github() {
    assert_eq!(site_url("android.md#performance-notes", "docs"), "/docs/android/#performance-notes");
    assert_eq!(site_url("docs/benchmarks.md#frame-pacing", ""), "/docs/benchmarks/#frame-pacing");
    assert_eq!(site_url("desktop.png", "docs"), "/img/desktop.png");
    assert_eq!(site_url("docs/desktop.png", ""), "/img/desktop.png");
    assert_eq!(site_url("../README.md", "docs"), "/");
    assert_eq!(site_url("research/bluetooth.md", "docs"), "https://github.com/auto-mobile-oss/simee/blob/main/docs/research/bluetooth.md");
    assert_eq!(
        site_url("../crates/sim-core/src/form_factor.rs", "docs"),
        "https://github.com/auto-mobile-oss/simee/blob/main/crates/sim-core/src/form_factor.rs"
    );
    assert_eq!(site_url("https://example.com/a.md", "docs"), "https://example.com/a.md");
    assert_eq!(site_url("#toolsets", "docs"), "#toolsets");
}

#[test]
fn link_titles_survive_resolving() {
    // Table 1's source icons carry their host and date as a link title; the site resolved the
    // destination with the title still in it, which made the anchor junk.
    let md = "[\u{2197}](docs/benchmarks.md#frame-pacing \"Android: M3 Max, 2026-11-25\")";
    let out = resolve_links(md, "");
    assert_eq!(out, "[\u{2197}](/docs/benchmarks/#frame-pacing \"Android: M3 Max, 2026-11-25\")");
    assert_eq!(content::link_titles(&out), [("/docs/benchmarks/#frame-pacing".to_owned(), "Android: M3 Max, 2026-11-25".to_owned())]);
}

#[test]
fn table_1_has_measures_as_rows_and_a_source_icon_per_platform() {
    let perf = content::readme_section("Performance");
    let header = perf.lines().find(|l| l.starts_with('|')).expect("README ## Performance has a table");
    let cells: Vec<&str> = header.trim_matches('|').split('|').map(str::trim).collect();
    assert_eq!(cells, ["Measure", "simee, Android / iOS", "Android emulator (QEMU), software graphics", "Simulator.app", "Source"]);
    // Each source is an icon whose tooltip names the platform, host and date, not file names in
    // the cell.
    // The Performance section's prose below the table has links too; only the table's carry a
    // platform and a date.
    let table: String = perf.lines().filter(|l| l.starts_with('|')).map(|l| format!("{l}\n")).collect();
    let table_links: Vec<String> = Parser::new_ext(&resolve_links(&table, ""), Options::ENABLE_TABLES)
        .filter_map(|event| match event {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.into_string()),
            _ => None,
        })
        .collect();
    assert!(!table_links.is_empty(), "Table 1 has no links");
    let rt = page(Route::Home, 1400.0);
    let in_table = |e: &rune::ElementInfo| {
        !e.exiting && e.path.contains("t1-md") && e.role == "link" && e.key.as_ref().is_some_and(|k| table_links.iter().any(|l| l == k))
    };
    let sources: Vec<_> = rt.elements().into_iter().filter(in_table).collect();
    assert!(sources.len() >= 2, "Table 1 has no source links");
    for e in &sources {
        let help = e.help.as_deref().unwrap_or_else(|| panic!("{:?} has no tooltip", e.key));
        assert!(help.contains("2026-") && (help.starts_with("Android") || help.starts_with("iOS")), "{help}");
    }
    assert!(sources.iter().any(|e| e.help.as_deref().is_some_and(|h| h.starts_with("iOS"))), "no iOS source");
    for event in Parser::new_ext(&table, Options::ENABLE_TABLES) {
        if let Event::Text(t) | Event::Code(t) = event {
            assert!(!t.contains("scripts/") && !t.contains(".md"), "a file name shows in Table 1: {t}");
        }
    }
}

#[test]
fn links_in_code_are_left_alone() {
    let md = "See [cli](cli.md) and `[x](cli.md)`.\n```\n[y](cli.md)\n```\n";
    assert_eq!(resolve_links(md, "docs"), "See [cli](/docs/cli/) and `[x](cli.md)`.\n```\n[y](cli.md)\n```\n");
}

#[test]
fn no_published_doc_links_to_a_relative_path() {
    // Every relative link in a published doc becomes a site page, a site image or GitHub.
    for doc in DOCS {
        let body = doc.body();
        for (i, _) in body.match_indices("](") {
            let target = &body[i + 2..];
            let target = &target[..target.find(')').unwrap_or(target.len())];
            let ok = target.starts_with('/')
                || target.starts_with('#')
                || target.contains("://")
                || target.starts_with("mailto:")
                || target.contains('`')
                || target.contains(' ');
            assert!(ok || body[..i].matches("```").count() % 2 == 1, "{}: {target}", doc.slug);
        }
    }
}

#[test]
fn anchors_match_github() {
    assert_eq!(slug("Performance notes"), "performance-notes");
    assert_eq!(slug("Boot to `sys.boot_completed` with emu's devices"), "boot-to-sysboot_completed-with-emus-devices");
    assert_eq!(slug("API 29 and 30: first boots and idle host CPU"), "api-29-and-30-first-boots-and-idle-host-cpu");
    let keys = block_keys("# A\n\npara\n\n## B\n\n- x\n\n## B\n\n```\n## not\n```\n");
    assert_eq!(keys, [(0, "a".to_owned()), (11, "b".to_owned()), (22, "b-1".to_owned())]);
    assert_eq!(outline("## One\n\ntext\n\n## Two `x`\n"), [("one".to_owned(), "One".to_owned()), ("two-x".to_owned(), "Two x".to_owned())]);
}

#[test]
fn the_readme_sections_the_home_page_shows_exist() {
    for heading in crate::home::README_SECTIONS.into_iter().chain(["Compared with the stock tools", "Not yet"]) {
        let md = content::readme_section(heading);
        assert!(md.lines().count() > 2, "README has no ## {heading}");
    }
    assert!(content::readme_lede().starts_with("iOS simulators and Android emulators"));
    // The abstract is prose, never the README's HTML (its `<img>` mark showed as text).
    assert!(content::readme_lede_code().starts_with("iOS simulators and Android emulators"), "{}", content::readme_lede_code());
}

#[test]
fn themes_cycle_and_round_trip() {
    use crate::theme::Theme;
    let mut t = Theme::System;
    for want in [Theme::Light, Theme::Dark, Theme::System] {
        t = t.next();
        assert_eq!(t, want);
        assert_eq!(Theme::parse(t.as_str()), t);
    }
    assert!(Theme::System.dark(true) && !Theme::System.dark(false));
    assert!(Theme::Dark.dark(false) && !Theme::Light.dark(true));
}

#[test]
fn rune_starts_from_the_theme_the_page_already_shows() {
    use crate::theme::Theme;
    // The head script's data-theme wins; localStorage covers a page where it didn't run.
    assert_eq!(Theme::chosen(Some("dark"), Some("light")), Theme::Dark);
    assert_eq!(Theme::chosen(None, Some("light")), Theme::Light);
    assert_eq!(Theme::chosen(Some("bogus"), Some("dark")), Theme::Dark);
    assert_eq!(Theme::chosen(None, Some("system")), Theme::System);
    assert_eq!(Theme::chosen(None, None), Theme::System);
}

/// Every page is `index.html` filled in (scripts/build.sh), so its head script is every page's.
#[test]
fn the_saved_theme_applies_before_anything_paints() {
    let template = include_str!("../index.html");
    let head = &template[..template.find("</head>").unwrap()];
    let script = head.find("localStorage.getItem(\"simee-theme\")").expect("the head reads the saved theme");
    // Before any stylesheet, font or the export's CSS, so the first paint is already themed.
    for later in ["<style", "<link", "<!-- rune:css -->"] {
        assert!(head.find(later).is_some_and(|at| at > script), "{later} comes before the theme script");
    }
    assert!(head[script..].contains("document.documentElement.dataset.theme = t"));
    // The static toggle is found by the label Rune exports for it (ui::theme_toggle), and the
    // build checks every page it writes still has the script.
    assert!(head.contains("[aria-label^=\"Theme: \"]"));
    assert!(include_str!("ui.rs").contains(".label(format!(\"Theme: {}\", theme.label()))"));
    assert!(include_str!("../scripts/build.sh").contains("simee-theme"));
}

#[test]
fn code_spans_naming_repo_paths_link_to_them() {
    let md = "rerun with `scripts/bench/android-boot.sh`, see `docs/cli.md`, not `simee list` or [`scripts/x.sh`](https://example.com/y)";
    let out = resolve_links(md, "");
    assert!(
        out.contains("[`scripts/bench/android-boot.sh`](https://github.com/auto-mobile-oss/simee/blob/main/scripts/bench/android-boot.sh)"),
        "{out}"
    );
    assert!(out.contains("[`docs/cli.md`](/docs/cli/)"), "{out}");
    assert!(out.contains("`simee list`") && out.contains("[`scripts/x.sh`](https://example.com/y)"), "{out}");
    // From a doc, the path is still the repository's.
    assert!(resolve_links("`scripts/lint.sh`", "docs").contains("(https://github.com/auto-mobile-oss/simee/blob/main/scripts/lint.sh)"));
}

#[test]
fn quick_start_drops_its_table() {
    let quick = content::without_tables(&content::readme_section("Quick start"));
    assert!(!quick.lines().any(|l| l.starts_with('|')), "{quick}");
    assert!(quick.contains("simee doctor"), "{quick}");
}

/// Every page's Markdown, as (where, Markdown): the published docs, the README sections the
/// pages quote and the debugging page's section of its doc.
fn page_markdown() -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = DOCS.iter().map(|d| (d.href(), d.body())).collect();
    for heading in crate::home::README_SECTIONS.into_iter().chain(["Compared with the stock tools", "Not yet"]) {
        all.push((format!("README ## {heading}"), content::readme_section(heading)));
    }
    all.push(("/debugging/".to_owned(), content::doc_section("debugging", "iOS debug surface")));
    all
}

#[test]
fn every_image_a_page_shows_is_served() {
    // The desktop doc's `desktop.png` showed its alt text: the site resolved it but the Markdown
    // had no picture for it. Every image is one the build copies to /img/ and the app draws.
    let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs");
    for name in content::IMAGES {
        assert!(std::path::Path::new(&format!("{docs}/{name}")).is_file(), "docs/{name} is missing");
    }
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    for path in content::image_sources() {
        assert!(std::path::Path::new(&format!("{root}/{path}")).is_file(), "{path} is missing");
    }
    let mut names: Vec<_> = content::image_sources().map(|p| p.rsplit('/').next().unwrap().to_owned()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), content::IMAGES.len() + content::FIGURES.len(), "two images share a name under /img/");
    let mut seen = 0;
    for (page, md) in page_markdown() {
        for event in Parser::new_ext(&md, Options::ENABLE_TABLES) {
            match event {
                Event::Start(Tag::Image { dest_url, .. }) => {
                    let name = dest_url.strip_prefix("/img/").unwrap_or_else(|| panic!("{page}: image {dest_url} isn't served from /img/"));
                    assert!(content::IMAGES.contains(&name), "{page}: {name} isn't in content::IMAGES, so the build doesn't copy it");
                    seen += 1;
                }
                Event::Html(h) | Event::InlineHtml(h) if h.contains("<img") => panic!("{page}: an HTML <img> shows as text: {h}"),
                _ => {}
            }
        }
    }
    assert!(seen > 0, "no page shows an image: the check found nothing to check");
    // The home page memoizes its quoted sections without the pictures' state: they have none.
    for heading in crate::home::README_SECTIONS {
        assert!(!content::readme_section(heading).contains("!["), "README ## {heading} has an image");
    }
}

#[test]
fn a_docs_image_draws_its_picture() {
    let doc = Doc::find("desktop").unwrap();
    let alt = "The desktop window with iOS and Android devices";
    assert!(doc.source.contains(&format!("![{alt}](desktop.png)")), "docs/desktop.md's image changed: update this test");
    let mut rt = Runtime::new(State::with_images(Route::Doc(doc)), view, (760.0, 900.0), Env::new(true, 2.0));
    let shows_alt_text = |rt: &Runtime<State>| rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some(alt));
    let mut drawn = false;
    for i in 0..200 {
        // The cache's waker does nothing here: build the view again each frame, as a wake would.
        rt.invalidate();
        rt.frame(f64::from(i) / 60.0);
        drawn = !shows_alt_text(&rt) && rt.elements().iter().any(|e| e.role == "image" && e.label.as_deref() == Some(alt));
        if drawn {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(drawn, "the image still shows its alt text in place of the picture");
}

/// The first raw markdown or HTML in `text`: a real tag (`<br>`, `<br/>`, `<img src=...`, never
/// `<branch>` or `<browser>`, which a code block may hold) or link/image syntax.
fn raw_markup(text: &str) -> Option<&'static str> {
    for raw in ["](", "!["] {
        if text.contains(raw) {
            return Some(raw);
        }
    }
    if text.contains("<a href") {
        return Some("<a href");
    }
    for tag in ["<img", "<br", "<details"] {
        let mut rest = text;
        while let Some(i) = rest.find(tag) {
            rest = &rest[i + tag.len()..];
            // A tag name ends at `>`, `/`, whitespace or the end of the text.
            if rest.chars().next().is_none_or(|c| c == '>' || c == '/' || c.is_whitespace()) {
                return Some(tag);
            }
        }
    }
    None
}

#[test]
fn the_raw_markup_matcher_wants_real_tags() {
    for ok in ["<branch>", "git switch <branch>", "<browser>", "<imgs>", "<details-open>", "a < b"] {
        assert_eq!(raw_markup(ok), None, "{ok}");
    }
    for (bad, tag) in [
        ("<br>", "<br"),
        ("a<br/>b", "<br"),
        ("<br />", "<br"),
        ("<br", "<br"),
        ("<details>", "<details"),
        ("<img src=x>", "<img"),
        ("<branch> <br>", "<br"),
        ("<a href=x>", "<a href"),
    ] {
        assert_eq!(raw_markup(bad), Some(tag), "{bad}");
    }
    assert_eq!(raw_markup("[a](b)"), Some("]("));
    assert_eq!(raw_markup("![a"), Some("!["));
}

#[test]
fn a_doc_with_placeholders_in_code_passes_the_raw_markup_check() {
    let md = "```\ngit switch <branch>\nopen <browser>\n```\n\nUse `<branch>` or `<imgs>`.\n";
    let doc: &'static Doc = Box::leak(Box::new(Doc { slug: "scratch", group: "Scratch", source: md }));
    let mut rt = Runtime::new(State::at(Route::Doc(doc)), view, (760.0, 900.0), Env::new(true, 2.0));
    for _ in 0..3 {
        rt.frame(0.0);
    }
    let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
    assert!(texts.iter().any(|t| t.contains("<branch>")), "the placeholder isn't on the page: {texts:?}");
    for t in &texts {
        assert_eq!(raw_markup(t), None, "{t}");
    }
}

#[test]
fn no_page_shows_markdown_or_html_as_text() {
    for (path, route) in Route::all().into_iter().chain([("/404".to_owned(), Route::NotFound)]) {
        for e in page(route, 760.0).elements() {
            let Some(text) = e.text.as_deref() else { continue };
            if let Some(raw) = raw_markup(text) {
                panic!("{path}: {raw} shows as text in {}: {text:.120}", e.path);
            }
        }
    }
}

#[test]
fn every_in_site_anchor_lands_on_a_heading() {
    // `#3d-device-view` and the roadmap's `#1-boot-to-adb--done` land on their headings: Rune's
    // export keeps an id that starts with a digit (rune#2656).
    let anchors = |md: &str| content::headings(md).into_iter().map(|h| h.anchor).collect::<Vec<_>>();
    for doc in DOCS {
        let body = doc.body();
        for a in anchors(&body) {
            let id = !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            assert!(id, "{}: heading anchor {a} isn't an id the static page keeps", doc.slug);
        }
        for event in Parser::new_ext(&body, Options::ENABLE_TABLES) {
            let Event::Start(Tag::Link { dest_url, .. }) = event else { continue };
            let (target, anchor) = match dest_url.split_once('#') {
                Some(("", a)) => (doc.slug, a),
                Some((p, a)) if p.starts_with("/docs/") => (p.trim_start_matches("/docs/").trim_end_matches('/'), a),
                _ => continue,
            };
            let Some(to) = Doc::find(target) else { continue };
            assert!(anchors(&to.body()).iter().any(|x| x == anchor), "{}: {dest_url} lands on no heading of {target}", doc.slug);
        }
    }
    assert_eq!(content::site_anchor("3d-device-view"), "3d-device-view");
    assert_eq!(content::site_anchor("performance-notes"), "performance-notes");
    assert_eq!(site_url("#3d-device-view", "docs"), "#3d-device-view");
    assert_eq!(site_url("roadmap-android.md#1-boot-to-adb--done", "docs"), "/docs/roadmap-android/#1-boot-to-adb--done");
    // GitHub keeps its own anchors.
    assert_eq!(site_url("research/x.md#1-a", "docs"), "https://github.com/auto-mobile-oss/simee/blob/main/docs/research/x.md#1-a");
}

#[test]
fn every_github_link_names_a_path_in_the_repository() {
    // Code spans such as the streaming doc's `tests/publish.rs` (its crate's) and a removed
    // `scripts/ios/xcode-build.sh` became links to 404s.
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let mut checked = 0;
    for (page, md) in page_markdown() {
        for event in Parser::new_ext(&md, Options::ENABLE_TABLES) {
            let Event::Start(Tag::Link { dest_url, .. }) = event else { continue };
            let Some(path) = dest_url.strip_prefix(&format!("{}/blob/main/", content::REPO)) else { continue };
            let path = path.split('#').next().unwrap_or(path).trim_end_matches('/');
            assert!(std::path::Path::new(&format!("{repo}/{path}")).exists(), "{page}: {dest_url} names no file in the repository");
            checked += 1;
        }
    }
    assert!(checked > 0);
    assert!(!resolve_links("`tests/publish.rs`", "docs").contains("]("), "a crate-relative path linked");
}

#[test]
fn the_static_page_keeps_links_and_long_code_in_the_line() {
    // A long code span widened a phone's page. A link in a paragraph stays in the line through
    // Rune's own export CSS (every descendant of a text inline, rune#2655): no override here.
    let template = include_str!("../index.html");
    assert!(!template.contains(".t a span"), "the rune#2655 workaround is gone");
    assert!(template.contains("[data-rune-static] .t { overflow-wrap: break-word; }"));
}

#[test]
fn every_page_fits_a_phone() {
    // At phone width the running head's links didn't wrap, long link labels and tables ran past
    // the column and Figure 1's last label past the page: every page scrolled sideways. Only
    // what is inside a sideways-scrolling viewport (a wide table's rows) may be wider.
    let width = 360.0;
    for (path, route) in Route::all().into_iter().chain([("/404".to_owned(), Route::NotFound)]) {
        let wide: Vec<String> = page(route, width)
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.rect[2] > 0.0 && e.rect[0] + e.rect[2] > width + 0.5 && !e.path.contains("/scroll/"))
            .map(|e| format!("{} {:?}", e.path, e.rect))
            .collect();
        assert!(wide.is_empty(), "{path} is wider than {width}: {:#?}", &wide[..wide.len().min(8)]);
    }
}

#[test]
fn further_reading_citations_use_the_full_width() {
    // The list and its rows shrank to their content, so each link (basis 0, grow 1) laid out at
    // its min-content width: one word per line. At desktop width each citation is one line; on a
    // phone it may wrap, but beside its `[n]` marker and within the column.
    let rect = |rt: &Runtime<State>, suffix: &str| {
        rt.elements().into_iter().find(|e| !e.exiting && e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}")).rect
    };
    for (width, one_line) in [(1084.0, true), (1400.0, true), (360.0, false)] {
        let rt = page(Route::Home, width);
        let list = rect(&rt, "/refs-list");
        let single = rect(&rt, "/ref-5-a")[3];
        for i in 0..6 {
            let row = rect(&rt, &format!("/ref-{i}-row"));
            let link = rect(&rt, &format!("/ref-{i}-a"));
            assert!((row[2] - list[2]).abs() < 0.5, "ref {i} row at {width}: {row:?} in {list:?}");
            assert!(link[0] + link[2] <= list[0] + list[2] + 0.5, "ref {i} at {width} overflows: {link:?}");
            if one_line {
                assert!(link[3] <= single + 0.5, "ref {i} wraps at {width}: {link:?}, one line is {single}");
            } else {
                assert!(link[3] <= single * 3.0 + 0.5, "ref {i} wraps word by word at {width}: {link:?}");
            }
        }
    }
}

#[test]
fn demos_show_every_figure_once() {
    let mut shown: Vec<&str> = vec!["window.webp", "window-3d.webp"];
    shown.extend(crate::demos::BODIES.iter().flat_map(|(_, panels, _)| panels.iter().map(|(name, _, _)| *name)));
    let mut figures = content::FIGURES.to_vec();
    shown.sort_unstable();
    figures.sort_unstable();
    assert_eq!(shown, figures, "/demos/ and content::FIGURES disagree: the build copies only FIGURES");
}

/// The link preview (Slack, Discord, X): the template's head names a PNG or JPEG of known size
/// with alt text, and no title carries a bare `&` (Slack's hover card shows `&amp` for `&amp;`).
#[test]
fn the_head_carries_a_link_preview_image() {
    let template = include_str!("../index.html");
    let head = &template[..template.find("</head>").unwrap()];
    let meta = |attr: &str, key: &str| -> Option<&str> {
        let tag = head.find(&format!("<meta {attr}=\"{key}\""))?;
        let rest = &head[tag..];
        let at = rest.find("content=\"")? + "content=\"".len();
        Some(&rest[at..at + rest[at..].find('"')?])
    };
    let image = meta("property", "og:image").expect("og:image");
    assert_eq!(image, "__ORIGIN__/img/og.png");
    assert_eq!(meta("name", "twitter:image"), Some(image));
    assert_eq!(meta("name", "twitter:card"), Some("summary_large_image"));
    for tag in [("property", "og:image:width"), ("property", "og:image:height")] {
        assert!(meta(tag.0, tag.1).and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v > 0), "{} is a size", tag.1);
    }
    assert!(meta("property", "og:image:alt").is_some_and(|a| !a.is_empty()), "og:image:alt");
    assert_eq!(meta("name", "twitter:title"), Some("__TITLE__"));
    assert_eq!(meta("name", "twitter:description"), Some("__DESCRIPTION__"));
    // The file is the PNG the template names, at the size it declares, under 1 MB.
    let png = include_bytes!("../public/img/og.png");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap()).to_string();
    assert_eq!(meta("property", "og:image:width"), Some(be(16).as_str()));
    assert_eq!(meta("property", "og:image:height"), Some(be(20).as_str()));
    assert!(png.len() < 1_000_000, "the preview is {} bytes", png.len());
    assert!(!crate::TITLE.contains('&') && !crate::home::HEADLINE.contains('&'), "write 'and', not '&', in the titles");
}

/// The canonical origin is simee.dev in the build's default and in the deploy's, and the build
/// escapes only what an attribute needs: an apostrophe stays an apostrophe.
#[test]
fn the_canonical_origin_is_simee_dev_and_apostrophes_stay_plain() {
    let build = include_str!("../scripts/build.sh");
    assert!(build.contains("origin=${SIMEE_WEB_ORIGIN:-https://simee.dev}"));
    assert!(!build.contains("simee.fly.dev"), "the build names no other origin");
    let workflow = include_str!("../../.github/workflows/website.yml");
    assert!(workflow.contains("vars.SIMEE_WEB_ORIGIN || 'https://simee.dev'"));
    assert!(build.contains("quote=False"), "html.escape(value) alone turns ' into &#x27;");
}

#[test]
fn a_code_span_over_a_line_ending_does_not_hide_the_link_after_it() {
    let md = "Run `simee\nshutdown <avd>` then see [cli](cli.md).\n";
    assert_eq!(resolve_links(md, "docs"), "Run `simee\nshutdown <avd>` then see [cli](/docs/cli/).\n");
    // A link inside the wrapped span stays text, and the next paragraph starts clean.
    let md = "`a\n[x](cli.md)` b\n\n[y](cli.md)\n";
    assert_eq!(resolve_links(md, "docs"), "`a\n[x](cli.md)` b\n\n[y](/docs/cli/)\n");
}

#[test]
fn a_link_right_after_a_fenced_block_is_rewritten() {
    let md = "```\ncode\n```\nSee [cli](cli.md) and `scripts/lint.sh`.\n";
    let out = resolve_links(md, "docs");
    assert!(out.contains("[cli](/docs/cli/)"), "{out}");
    assert!(out.contains("[`scripts/lint.sh`](https://github.com/auto-mobile-oss/simee/blob/main/scripts/lint.sh)"), "{out}");
    assert!(out.starts_with("```\ncode\n```\n"));
}

#[test]
fn every_headline_number_is_a_cell_of_the_readme_performance_table() {
    // The hero's tiles read the README at build time: a renamed row or a reworded cell drops a
    // tile, so each must resolve, and each figure is one the README prints.
    let perf = content::readme_section(crate::home::README_SECTIONS[0]);
    for stat in &crate::home::STATS {
        let (ours, stock) = crate::home::stat_values(stat).unwrap_or_else(|| panic!("no README figures for {:?}", stat.row));
        assert!(perf.contains(&ours) && perf.contains(&stock), "{}: {ours} / {stock}", stat.row);
    }
    let rt = page(Route::Home, 1400.0);
    for i in 0..crate::home::STATS.len() {
        assert!(rt.elements().iter().any(|e| !e.exiting && e.path.ends_with(&format!("/stat-{i}"))), "tile {i} not drawn");
    }
}

#[test]
fn the_home_page_feature_links_are_site_pages() {
    for (key, _, _, href) in crate::home::FEATURES {
        assert_ne!(Route::parse(href), Route::NotFound, "{key}: {href}");
    }
}
