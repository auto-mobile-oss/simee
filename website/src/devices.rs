//! Device concepts: every form factor on both platforms, from `sim_core::form_factor` itself:
//! the support matrix with its reasons, each kind's reference profile and inputs. The outlines
//! are drawn to each profile's aspect and shape.

use rune::{El, LineCap, Shape as Drawing, canvas, col, el, row, text};
use sim_core::device_icons::{self as icons, BOX, Icon};
use sim_core::form_factor::{Density, FormFactor, InputMethod, Kind, Profile, Shape, matrix};
use sim_core::platform::Platform;

use crate::content::REPO;
use crate::tokens::*;
use crate::ui::{link_text, prose, section};

pub fn page(bp: Bp) -> El {
    let mut page = col()
        .key("devices")
        .w_full()
        .pt(if bp.phone() { 28.0 } else { 44.0 })
        .child(text("Device concepts").key("dev-h1").role("heading").level(1).font(bp.title()).color(fg()).wrap())
        .child(
            prose(
                "dev-lede",
                "A device is a platform and a form factor, with a reference profile and its inputs. Generated from `sim-core`.",
                BODY,
                fg(),
            )
            .mt(12.0),
        );
    let rows = matrix();
    for (n, ff) in FormFactor::ALL.into_iter().enumerate() {
        let mut cells = if bp.phone() { col() } else { row().items_start() }.key(format!("{}-row", ff.as_str())).w_full().gap(24.0);
        for platform in [Platform::Ios, Platform::Android] {
            let Some((_, _, kind)) = rows.iter().find(|(f, p, _)| *f == ff && *p == platform) else { continue };
            let cell = match kind {
                Ok(kind) => supported(kind),
                Err(why) => refused(ff, platform, why.reason),
            };
            cells = cells.child(if bp.phone() { cell.w_full() } else { cell.w(0.0).grow(1.0) });
        }
        page = page.child(section(ff.as_str(), &(n + 1).to_string(), ff.label(), bp).child(cells));
    }
    page.child(
        row()
            .key("dev-more")
            .gap(18.0)
            .mt(32.0)
            .flex_wrap()
            .child(link_text("dev-doc", "Form factors in depth", "/docs/form-factors/", BODY))
            .child(link_text("dev-src", "form_factor.rs", &format!("{REPO}/blob/main/crates/sim-core/src/form_factor.rs"), BODY)),
    )
}

fn platform_label(p: Platform) -> &'static str {
    match p {
        Platform::Ios => "Apple",
        Platform::Android => "Android",
    }
}

fn supported(kind: &Kind) -> El {
    let profile = kind.profile();
    let key = format!("{}-{}", kind.form_factor.as_str(), kind.platform.as_str());
    let mut facts = col()
        .key(format!("{key}-facts"))
        .gap(2.0)
        .w(0.0)
        .grow(1.0)
        .child(text(kind.label()).key(format!("{key}-h")).role("heading").level(3).font(BOLD).color(fg()).wrap().mb(2.0))
        .child(fact(&key, "screen", &format!("{} × {} px, {}", profile.width, profile.height, density(profile.density))))
        .child(fact(&key, "shape", shape(profile.shape)))
        .child(fact(&key, "inputs", &inputs(&profile.inputs, kind.platform)));
    if let Some(fold) = profile.fold {
        facts = facts.child(fact(&key, "folded", &format!("{} × {} px outer screen", fold.folded_width, fold.folded_height)));
    }
    row().key(key.clone()).role("article").gap(16.0).items_start().child(silhouette(&key, &profile)).child(facts)
}

fn refused(ff: FormFactor, platform: Platform, reason: &str) -> El {
    let key = format!("{}-{}", ff.as_str(), platform.as_str());
    col()
        .key(key.clone())
        .role("article")
        .gap(2.0)
        .child(
            text(format!("No {} {}", platform_label(platform), ff.label().to_lowercase()))
                .key(format!("{key}-h"))
                .role("heading")
                .level(3)
                .font(BOLD)
                .color(fg())
                .wrap(),
        )
        .child(text(capitalize(reason)).key(format!("{key}-why")).font(BODY.italic()).color(fg2()).wrap())
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    let out: String = c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect());
    if out.ends_with('.') { out } else { format!("{out}.") }
}

fn fact(key: &str, name: &str, value: &str) -> El {
    row()
        .key(format!("{key}-{name}"))
        .gap(10.0)
        .w_full()
        .child(text(name.to_owned()).font(SMALL.italic()).color(fg2()).w(52.0))
        .child(text(value.to_owned()).font(SMALL).color(fg()).wrap().w(0.0).grow(1.0))
}

fn density(d: Density) -> String {
    match d {
        Density::Dpi(dpi) => format!("{dpi} dpi"),
        Density::Scale(s) => format!("@{s}x"),
    }
}

fn shape(s: Shape) -> &'static str {
    match s {
        Shape::Rectangle => "rectangle",
        Shape::Rounded => "rounded corners",
        Shape::Round => "round",
    }
}

fn inputs(list: &[InputMethod], platform: Platform) -> String {
    list.iter().map(|i| i.label(platform)).collect::<Vec<_>>().join(", ")
}

/// What the device looks like, in the shared icon's box ([`sim_core::device_icons`], which the
/// desktop's create-device window draws too): a car for automotive, a Vision Pro or glasses for
/// vision, else the screen at its natural orientation (its aspect from the profile's pixels,
/// corners from its shape, a hinge line on a foldable).
fn silhouette(key: &str, p: &Profile) -> El {
    let frame = col().key(format!("{key}-sil")).size(BOX, BOX).items_center().justify_center().a11y_hidden();
    match icons::icon(p) {
        Icon::Drawn(d) => {
            let shape = Drawing::new().view_box(BOX, BOX).stroke_svg(d, icons::STROKE, LineCap::Round, fg());
            frame.child(canvas(shape).key(format!("{key}-drawn")).size(BOX, BOX))
        }
        Icon::Screen { width, height, radius, hinge } => {
            let mut screen = el().key(format!("{key}-screen")).size(width, height).radius(radius).border(icons::STROKE, fg());
            if hinge {
                screen = screen
                    .items_center()
                    .justify_center()
                    .child(el().key(format!("{key}-hinge")).w(1.0).h(height - icons::HINGE_INSET).fill(fg2()));
            }
            frame.child(screen)
        }
    }
}
