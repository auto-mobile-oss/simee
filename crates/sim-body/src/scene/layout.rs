//! Where the scene's devices stand (#156): `arrange` places a list of bodies in a row, a grid or a
//! fan, from their real sizes, or keeps the positions a client set (`free`).
//!
//! Positions are millimeters on the stage's floor plane: `x` to the right and `z` toward the
//! viewer (the way a device at no turn faces), with the origin at the middle of the placed
//! devices' centers. `yaw` is degrees about the vertical, positive turning a device's face toward
//! its own right. No device is scaled: a phone beside a head unit is as much smaller as the real
//! ones are (as `body::arrange` does for a pair).
//!
//! The same input always gives the same placement, and no two devices of the row, grid and fan
//! layouts overlap; a `free` one stands where the client put it, so overlaps there are its own.

/// How the scene's devices are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// Side by side, in the order given.
    #[default]
    Row,
    /// Rows of about as many as there are rows, the first row in front.
    Grid,
    /// On an arc, each turned to face its middle.
    Fan,
    /// Where the client put each; one with no position stands where `row` would put it.
    Free,
}

impl Layout {
    pub const ALL: [Layout; 4] = [Layout::Row, Layout::Grid, Layout::Fan, Layout::Free];

    pub fn name(self) -> &'static str {
        match self {
            Layout::Row => "row",
            Layout::Grid => "grid",
            Layout::Fan => "fan",
            Layout::Free => "free",
        }
    }

    /// A layout by its name (any case).
    pub fn parse(s: &str) -> Option<Layout> {
        let s = s.trim().to_ascii_lowercase();
        Layout::ALL.into_iter().find(|l| l.name() == s)
    }

    /// The parse, or an error naming the layouts.
    pub fn parse_or_explain(s: &str) -> Result<Layout, String> {
        Layout::parse(s).ok_or_else(|| {
            let names: Vec<&str> = Layout::ALL.iter().map(|l| l.name()).collect();
            format!("unknown layout `{s}`; the layouts are {}", names.join(", "))
        })
    }
}

/// The room between two devices' footprints, mm. An estimate, as [`crate::body::PAIR_GAP`].
pub const GAP_MM: f32 = 30.0;
/// The room between two rows of a grid, mm, beyond the deeper device's thickness.
pub const ROW_GAP_MM: f32 = 150.0;
/// The angle between neighbors on a fan's arc, degrees, at most.
pub const FAN_STEP_DEG: f32 = 20.0;
/// The widest a fan spreads, degrees from its first device to its last.
pub const FAN_SPAN_DEG: f32 = 120.0;
/// The most devices a scene holds.
pub const MAX_DEVICES: usize = 32;
/// How far from the origin a position may be, mm.
pub const POSITION_LIMIT_MM: f32 = 100_000.0;

/// A device to place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    /// Its body's width, height and thickness, mm (`Body::size`).
    pub size: [f32; 3],
    /// Where the client put it (`free` only), mm.
    pub at: Option<[f32; 2]>,
}

/// Where a device stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The center of its footprint on the floor, mm: x right, z toward the viewer.
    pub position: [f32; 2],
    /// Degrees about the vertical.
    pub yaw: f32,
}

/// The placement of `items`, in order.
pub fn arrange(layout: Layout, items: &[Item]) -> Vec<Placement> {
    let mut out = match layout {
        Layout::Row | Layout::Free => row(items),
        Layout::Grid => grid(items),
        Layout::Fan => fan(items),
    };
    if layout == Layout::Free {
        // A device with no position stands in a row to the right of the placed ones (a row of
        // its own, centered, when none is placed), so a new member never lands on a placed one.
        let right = items.iter().filter_map(|i| i.at.map(|at| at[0] + i.size[0] / 2.0)).fold(f32::MIN, f32::max);
        let loose: Vec<usize> = (0..items.len()).filter(|i| items[*i].at.is_none()).collect();
        let mut row = row(&loose.iter().map(|i| items[*i]).collect::<Vec<_>>());
        if right > f32::MIN {
            let left = row.first().map_or(0.0, |p| p.position[0] - items[loose[0]].size[0] / 2.0);
            for p in &mut row {
                p.position[0] += right + GAP_MM - left;
            }
        } else {
            center(&mut row);
        }
        for (p, i) in row.into_iter().zip(&loose) {
            out[*i] = p;
        }
        for (p, item) in out.iter_mut().zip(items) {
            if let Some(at) = item.at {
                p.position = at;
            }
        }
    } else {
        center(&mut out);
    }
    out
}

/// Shifts every placement so the middle of their centers' box is the origin.
fn center(ps: &mut [Placement]) {
    if ps.is_empty() {
        return;
    }
    let mid = |k: usize| {
        let (lo, hi) = ps.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.position[k]), hi.max(p.position[k])));
        (lo + hi) / 2.0
    };
    let (mx, mz) = (mid(0), mid(1));
    for p in ps {
        p.position = [p.position[0] - mx, p.position[1] - mz];
    }
}

fn row(items: &[Item]) -> Vec<Placement> {
    let mut x = 0.0;
    let mut prev = 0.0;
    items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let w = it.size[0];
            x += if i == 0 { 0.0 } else { prev / 2.0 + GAP_MM + w / 2.0 };
            prev = w;
            Placement { position: [x, 0.0], yaw: 0.0 }
        })
        .collect()
}

fn grid(items: &[Item]) -> Vec<Placement> {
    let n = items.len();
    let cols = (n as f32).sqrt().ceil().max(1.0) as usize;
    let wide = items.iter().map(|i| i.size[0]).fold(0.0, f32::max);
    let deep = items.iter().map(|i| i.size[2]).fold(0.0, f32::max);
    let (pitch_x, pitch_z) = (wide + GAP_MM, deep + ROW_GAP_MM);
    (0..n)
        .map(|i| {
            let (c, r) = (i % cols, i / cols);
            // The first row stands in front: toward the viewer, +z.
            Placement { position: [c as f32 * pitch_x, -(r as f32) * pitch_z], yaw: 0.0 }
        })
        .collect()
}

fn fan(items: &[Item]) -> Vec<Placement> {
    let n = items.len();
    if n < 2 {
        return vec![Placement { position: [0.0, 0.0], yaw: 0.0 }; n];
    }
    let step = FAN_STEP_DEG.min(FAN_SPAN_DEG / (n - 1) as f32).to_radians();
    // The chord between neighbors must clear their widths, and the thickness of each turned by a
    // step; the arc's radius is the one that gives the widest need its chord.
    let need = items
        .windows(2)
        .map(|w| (w[0].size[0] + w[1].size[0]) / 2.0 + GAP_MM + (w[0].size[2] + w[1].size[2]) / 2.0 * (step / 2.0).sin())
        .fold(0.0, f32::max);
    let radius = need / (2.0 * (step / 2.0).sin());
    (0..n)
        .map(|i| {
            let theta = (i as f32 - (n - 1) as f32 / 2.0) * step;
            Placement { position: [radius * theta.sin(), -radius * theta.cos()], yaw: -theta.to_degrees() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(size: [f32; 3]) -> Item {
        Item { size, at: None }
    }

    /// Real bodies' sizes: a phone, a larger phone, a tablet, a watch, a head unit's box.
    fn sizes() -> Vec<Item> {
        [[71.5, 149.6, 8.3], [77.6, 163.0, 8.9], [178.5, 247.6, 5.9], [45.0, 50.0, 10.7], [350.0, 160.0, 120.0], [71.5, 149.6, 8.3]]
            .map(item)
            .to_vec()
    }

    /// Whether two footprints (width by thickness, turned by yaw about their centers) overlap, by
    /// the separating axis test on the floor plane.
    fn overlap(a: (&Item, &Placement), b: (&Item, &Placement)) -> bool {
        let corners = |(it, p): (&Item, &Placement)| {
            let (s, c) = p.yaw.to_radians().sin_cos();
            let (hw, ht) = (it.size[0] / 2.0, it.size[2] / 2.0);
            // A device's right is (cos, -sin) in (x, z); its front is (sin, cos).
            let right = [c, -s];
            let front = [s, c];
            [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(u, v): (f32, f32)| {
                [p.position[0] + u * hw * right[0] + v * ht * front[0], p.position[1] + u * hw * right[1] + v * ht * front[1]]
            })
        };
        let axes = |p: &Placement| {
            let (s, c) = p.yaw.to_radians().sin_cos();
            [[c, -s], [s, c]]
        };
        let (ca, cb) = (corners(a), corners(b));
        axes(a.1).into_iter().chain(axes(b.1)).all(|ax| {
            let proj = |cs: &[[f32; 2]; 4]| {
                cs.iter().map(|c| c[0] * ax[0] + c[1] * ax[1]).fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
            };
            let (pa, pb) = (proj(&ca), proj(&cb));
            pa.0 < pb.1 && pb.0 < pa.1
        })
    }

    fn no_overlaps(items: &[Item], ps: &[Placement]) {
        for i in 0..items.len() {
            for j in i + 1..items.len() {
                assert!(!overlap((&items[i], &ps[i]), (&items[j], &ps[j])), "{i} and {j}: {ps:?}");
            }
        }
    }

    #[test]
    fn layouts_parse_by_name_and_say_the_choices() {
        assert_eq!(Layout::parse(" Fan "), Some(Layout::Fan));
        assert!(Layout::ALL.iter().all(|l| Layout::parse(l.name()) == Some(*l)));
        assert!(Layout::parse_or_explain("stack").expect_err("unknown").contains("row, grid, fan, free"));
    }

    #[test]
    fn a_row_spaces_by_the_real_widths_in_order_around_the_origin() {
        let items = [item([70.0, 150.0, 8.0]), item([180.0, 250.0, 6.0]), item([50.0, 50.0, 10.0])];
        let ps = arrange(Layout::Row, &items);
        let gaps: Vec<f32> = ps
            .windows(2)
            .zip(items.windows(2))
            .map(|(p, i)| p[1].position[0] - p[0].position[0] - (i[0].size[0] + i[1].size[0]) / 2.0)
            .collect();
        assert_eq!(gaps, vec![GAP_MM, GAP_MM]);
        assert!(ps.iter().all(|p| p.position[1] == 0.0 && p.yaw == 0.0));
        // Centered: the first and last centers are mirror images.
        assert!((ps[0].position[0] + ps[2].position[0]).abs() < 1e-3);
    }

    #[test]
    fn row_grid_and_fan_never_overlap_for_any_count() {
        for layout in [Layout::Row, Layout::Grid, Layout::Fan] {
            for n in 0..=sizes().len() * 3 {
                let items: Vec<Item> = sizes().into_iter().cycle().take(n).collect();
                let ps = arrange(layout, &items);
                assert_eq!(ps.len(), n);
                no_overlaps(&items, &ps);
            }
        }
    }

    #[test]
    fn a_grid_is_as_square_as_it_can_be_with_the_first_row_in_front() {
        let items = vec![item([70.0, 150.0, 8.0]); 5];
        let ps = arrange(Layout::Grid, &items);
        let zs: Vec<f32> = ps.iter().map(|p| p.position[1]).collect();
        // 3 columns: three in front, two behind.
        assert_eq!(zs.iter().filter(|z| **z == zs[0]).count(), 3);
        assert!(zs[3] < zs[0], "the second row is behind the first: {zs:?}");
        assert_eq!(ps[0].position[0], ps[3].position[0], "columns line up");
        let mid = |k: usize| {
            let v: Vec<f32> = ps.iter().map(|p| p.position[k]).collect();
            (v.iter().cloned().fold(f32::MAX, f32::min) + v.iter().cloned().fold(f32::MIN, f32::max)) / 2.0
        };
        assert!(mid(0).abs() < 1e-3 && mid(1).abs() < 1e-3, "centered on the origin");
    }

    #[test]
    fn a_fan_turns_each_device_toward_the_middle_and_a_single_one_stays_put() {
        let items = vec![item([70.0, 150.0, 8.0]); 3];
        let ps = arrange(Layout::Fan, &items);
        assert!(ps[0].yaw > 0.0 && ps[2].yaw < 0.0 && ps[1].yaw.abs() < 1e-3, "{ps:?}");
        assert!((ps[0].position[0] + ps[2].position[0]).abs() < 1e-3, "mirrored");
        assert_eq!(ps[0].yaw, -ps[2].yaw);
        assert_eq!(arrange(Layout::Fan, &items[..1]), vec![Placement { position: [0.0, 0.0], yaw: 0.0 }]);
        // Many devices stay within the span.
        let many = arrange(Layout::Fan, &vec![item([70.0, 150.0, 8.0]); 20]);
        assert!((many[0].yaw - many[19].yaw).abs() <= FAN_SPAN_DEG + 1e-3);
    }

    #[test]
    fn free_keeps_what_was_set_and_puts_the_rest_where_a_row_would() {
        let items = [Item { size: [70.0, 150.0, 8.0], at: Some([400.0, -50.0]) }, item([70.0, 150.0, 8.0]), item([70.0, 150.0, 8.0])];
        let ps = arrange(Layout::Free, &items);
        assert_eq!(ps[0].position, [400.0, -50.0]);
        // The loose ones stand in a row beyond the placed one, clear of it and of each other.
        assert_eq!(ps[1].position, [400.0 + 35.0 + GAP_MM + 35.0, 0.0]);
        assert_eq!(ps[2].position[0] - ps[1].position[0], 70.0 + GAP_MM);
        no_overlaps(&items, &ps);
        // With none placed, a centered row.
        let none = arrange(Layout::Free, &[item([70.0, 150.0, 8.0]), item([70.0, 150.0, 8.0])]);
        assert_eq!(none[0].position[0], -none[1].position[0]);
    }

    #[test]
    fn the_same_input_gives_the_same_placement() {
        for layout in Layout::ALL {
            assert_eq!(arrange(layout, &sizes()), arrange(layout, &sizes()));
        }
        assert!(arrange(Layout::Grid, &[]).is_empty());
    }
}
