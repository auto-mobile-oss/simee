//! A display list ([`List`]) as numbers in one array, for a canvas to paint: no object for each shape.
//!
//! A shape is [`STRIDE`] numbers, and shapes follow one another in painting order:
//!
//! | | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 |
//! |---|---|---|---|---|---|---|---|---|
//! | rectangle | 0 | role | x | y | width | height | | |
//! | line, square ends | 1 | role | x1 | y1 | x2 | y2 | width | |
//! | mark, round ends | 2 | role | x1 | y1 | x2 | y2 | width | |
//! | path | 3 | role | points | | | | width | |
//! | text | 4 | role | x | y | width | height | | its number |
//!
//! After a path come its points, two numbers each, and then the next shape. A mark whose two ends are one place
//! is a dot. A role is its number in [`roles`], and a text its number among [`texts`].

use serde::Serialize;
use sim_recording::recording::client::MAX_TRACKS;
use sim_recording::timeline::Track;
use sim_recording::timeline::lanes::{PERF_METRICS, Tone};
use sim_recording::timeline::list::{List, Role, Shape};

pub const STRIDE: usize = 8;

/// The roles without a lane, a tone or a metric. The others follow them.
const PLAIN: [Role; 13] = [
    Role::Ruler,
    Role::Tick,
    Role::Label,
    Role::Divider,
    Role::Video,
    Role::Lines,
    Role::Error,
    Role::Attachment,
    Role::AttachmentStart,
    Role::AttachmentName,
    Role::Range,
    Role::Pointer,
    Role::Playhead,
];
const DOTS: usize = PLAIN.len();
const TONES: usize = Tone::ALL.len();
const BARS: usize = DOTS + Track::ALL.len() * TONES;
const SPREADS: usize = BARS + Track::ALL.len() * TONES;
const METRICS: usize = SPREADS + PERF_METRICS.len();
/// The clients' lanes, as many as a recording draws: for each its dots, then its bars.
const CLIENTS: usize = METRICS + PERF_METRICS.len();

/// The number of a role.
fn number(role: Role) -> usize {
    // Both enums are numbered in their `ALL`'s order, which a test checks.
    let toned = |first: usize, track: Track, tone: Tone| match track {
        Track::Client(i) => CLIENTS + (usize::from(i) * 2 + usize::from(first == BARS)) * TONES + tone as usize,
        _ => first + track.index() * TONES + tone as usize,
    };
    match role {
        Role::Ruler => 0,
        Role::Tick => 1,
        Role::Label => 2,
        Role::Divider => 3,
        Role::Video => 4,
        Role::Lines => 5,
        Role::Error => 6,
        Role::Attachment => 7,
        Role::AttachmentStart => 8,
        Role::AttachmentName => 9,
        Role::Range => 10,
        Role::Pointer => 11,
        Role::Playhead => 12,
        Role::Dot(track, tone) => toned(DOTS, track, tone),
        Role::Bar(track, tone) => toned(BARS, track, tone),
        Role::Spread(metric) => SPREADS + metric,
        Role::Metric(metric) => METRICS + metric,
    }
}

/// What a role is, for a page to pick its color once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RoleInfo {
    pub role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<&'static str>,
    /// Which client's lane, by [`crate::recording::Recording::lanes`]' number: `track` is `client` for all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metric: Option<&'static str>,
}

/// Every role in the order of its [`number`]. Loops, not chained iterators: those are 4 KB of code.
fn all() -> Vec<Role> {
    let mut all = PLAIN.to_vec();
    for track in Track::ALL {
        all.extend(Tone::ALL.map(|tone| Role::Dot(track, tone)));
    }
    for track in Track::ALL {
        all.extend(Tone::ALL.map(|tone| Role::Bar(track, tone)));
    }
    for metric in 0..PERF_METRICS.len() {
        all.push(Role::Spread(metric));
    }
    for metric in 0..PERF_METRICS.len() {
        all.push(Role::Metric(metric));
    }
    for track in (0..MAX_TRACKS as u8).map(Track::Client) {
        all.extend(Tone::ALL.map(|tone| Role::Dot(track, tone)));
        all.extend(Tone::ALL.map(|tone| Role::Bar(track, tone)));
    }
    all
}

fn tone_name(tone: Tone) -> &'static str {
    match tone {
        Tone::Plain => "plain",
        Tone::Ok => "ok",
        Tone::Redirect => "redirect",
        Tone::ClientError => "client-error",
        Tone::ServerError => "server-error",
        Tone::Failed => "failed",
        Tone::Crash => "crash",
    }
}

fn info(role: Role) -> RoleInfo {
    let plain = |role| RoleInfo { role, track: None, client: None, tone: None, metric: None };
    let toned = |role, track: Track, tone| {
        let client = if let Track::Client(i) = track { Some(i) } else { None };
        RoleInfo { track: Some(track.name()), client, tone: Some(tone_name(tone)), ..plain(role) }
    };
    let of = |role, metric: usize| RoleInfo { metric: PERF_METRICS.get(metric).copied(), ..plain(role) };
    match role {
        Role::Ruler => plain("ruler"),
        Role::Tick => plain("tick"),
        Role::Label => plain("label"),
        Role::Divider => plain("divider"),
        Role::Video => plain("video"),
        Role::Lines => plain("lines"),
        Role::Error => plain("error"),
        Role::Attachment => plain("attachment"),
        Role::AttachmentStart => plain("attachment-start"),
        Role::AttachmentName => plain("attachment-name"),
        Role::Range => plain("range"),
        Role::Pointer => plain("pointer"),
        Role::Playhead => plain("playhead"),
        Role::Dot(track, tone) => toned("dot", track, tone),
        Role::Bar(track, tone) => toned("bar", track, tone),
        Role::Spread(metric) => of("spread", metric),
        Role::Metric(metric) => of("metric", metric),
    }
}

/// Every role, by its number.
pub fn roles() -> Vec<RoleInfo> {
    all().into_iter().map(info).collect()
}

/// `list` as numbers.
pub fn shapes(list: &List) -> Vec<f32> {
    let mut out = Vec::with_capacity(list.shapes.len() * STRIDE + list.points.len() * 2);
    let mut texts = 0;
    for shape in &list.shapes {
        let role = number(shape.role()) as f32;
        let two = |kind: f32, [x1, y1]: [f32; 2], [x2, y2]: [f32; 2], width: f32| [kind, role, x1, y1, x2, y2, width, 0.0];
        match shape {
            Shape::Rect { at: [x, y, w, h], .. } => out.extend([0.0, role, *x, *y, *w, *h, 0.0, 0.0]),
            Shape::Line { from, to, width, .. } => out.extend(two(1.0, *from, *to, *width)),
            Shape::Mark { from, to, width, .. } => out.extend(two(2.0, *from, *to, *width)),
            Shape::Path { points, width, .. } => {
                let points = list.points.get(points.clone()).unwrap_or_default();
                out.extend([3.0, role, points.len() as f32, 0.0, 0.0, 0.0, *width, 0.0]);
                out.extend(points.iter().flatten());
            }
            Shape::Text { at: [x, y, w, h], .. } => {
                out.extend([4.0, role, *x, *y, *w, *h, 0.0, texts as f32]);
                texts += 1;
            }
        }
    }
    out
}

/// Whether `c` changes the lines or the direction of the text around it, and not only its own: a recording could write
/// one thing and have another read.
fn is_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The texts of `list`, a line each. A line break or another control character in one is a space, those that turn the
/// direction of text too.
pub fn texts(list: &List) -> String {
    let mut out = String::new();
    let all = list.shapes.iter().filter_map(|s| if let Shape::Text { text, .. } = s { Some(text) } else { None });
    for (i, text) in all.enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.extend(text.chars().map(|c| if is_control(c) { ' ' } else { c }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_roles_number_is_its_place_in_the_list_of_roles() {
        for (i, role) in all().into_iter().enumerate() {
            assert_eq!(number(role), i, "{role:?}");
        }
        let roles = roles();
        assert_eq!(roles.len(), CLIENTS + MAX_TRACKS * 2 * TONES);
        assert!((0..roles.len()).all(|i| !roles[..i].contains(&roles[i])), "each is another");
        assert_eq!(roles[number(Role::Bar(Track::Network, Tone::ClientError))].tone, Some("client-error"));
        let last = roles[number(Role::Bar(Track::Client(15), Tone::Failed))];
        assert_eq!((last.role, last.track, last.client, last.tone), ("bar", Some("client"), Some(15), Some("failed")));
        assert_eq!(roles[number(Role::Metric(2))].metric, Some("cpu.pct"));
    }

    #[test]
    fn a_list_is_numbers_in_painting_order() {
        let at = [1.0, 2.0, 3.0, 4.0];
        let text = |text: &str| Shape::Text { at, text: text.into(), role: Role::Label };
        let list = List {
            shapes: vec![
                Shape::Rect { at, role: Role::Video },
                text("0:01"),
                Shape::Path { points: 1..3, width: 1.5, role: Role::Metric(0) },
                Shape::Mark { from: [5.0, 6.0], to: [5.0, 6.0], width: 7.0, role: Role::Playhead },
                text("a\nb\tc\u{202e}d\u{2067}\u{5d0}\u{200f}"),
                Shape::Line { from: [5.0, 6.0], to: [8.0, 6.0], width: 0.5, role: Role::Tick },
            ],
            points: vec![[9.0, 9.0], [10.0, 11.0], [12.0, 13.0]],
            size: [100.0, 50.0],
        };
        let metric = METRICS as f32;
        #[rustfmt::skip]
        let want = [
            0.0, 4.0, 1.0, 2.0, 3.0, 4.0, 0.0, 0.0,
            4.0, 2.0, 1.0, 2.0, 3.0, 4.0, 0.0, 0.0,
            3.0, metric, 2.0, 0.0, 0.0, 0.0, 1.5, 0.0, 10.0, 11.0, 12.0, 13.0,
            2.0, 12.0, 5.0, 6.0, 5.0, 6.0, 7.0, 0.0,
            4.0, 2.0, 1.0, 2.0, 3.0, 4.0, 0.0, 1.0,
            1.0, 1.0, 5.0, 6.0, 8.0, 6.0, 0.5, 0.0,
        ];
        assert_eq!(shapes(&list), want);
        assert_eq!(texts(&list), "0:01\na b c d \u{5d0} ");
    }
}
