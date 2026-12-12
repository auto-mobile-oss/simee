//! Location routes (#191): a GPX or KML document, or a list of points, read into [`Point`]s, a
//! pacing [`Plan`] that says where the device is at each moment of the route (at a constant speed,
//! or at the times the route's own timestamps give), and the [`Playback`] state a player keeps
//! (playing, paused, finished) on a clock its caller reads.
//!
//! The player itself (`sim-api`'s `route.rs`) asks [`Playback::position`] at each deadline and
//! sends the [`Fix`] to the device: CoreSimulator's location on iOS, the console's `geo fix`
//! ([`geo_fix_command`]) on Android. No I/O here.

use serde_json::Value;

/// The most points a route may hold: a day's track at one point a second, with room to spare.
pub const MAX_POINTS: usize = 200_000;
/// The fastest constant speed a route plays at, m/s (about Mach 3: a test of a flight app).
pub const MAX_SPEED_MPS: f64 = 1_000.0;
/// The mean Earth radius the distances use, meters (IUGG).
const EARTH_RADIUS_M: f64 = 6_371_008.8;
/// Meters per second in one knot (the console's `geo fix` velocity unit).
const MPS_PER_KNOT: f64 = 1_852.0 / 3_600.0;

/// One point of a route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub latitude: f64,
    pub longitude: f64,
    /// Meters above sea level, when the route says.
    pub altitude: Option<f64>,
    /// When the route was at this point, seconds since the Unix epoch (or any common origin).
    pub time_s: Option<f64>,
}

impl Point {
    pub fn new(latitude: f64, longitude: f64) -> Point {
        Point { latitude, longitude, altitude: None, time_s: None }
    }

    fn check(&self, i: usize) -> Result<(), String> {
        if !(self.latitude.is_finite() && (-90.0..=90.0).contains(&self.latitude)) {
            return Err(format!("point {i}: latitude {} isn't between -90 and 90", self.latitude));
        }
        if !(self.longitude.is_finite() && (-180.0..=180.0).contains(&self.longitude)) {
            return Err(format!("point {i}: longitude {} isn't between -180 and 180", self.longitude));
        }
        if let Some(a) = self.altitude.filter(|a| !a.is_finite() || a.abs() > 100_000.0) {
            return Err(format!("point {i}: altitude {a} isn't a height in meters (within 100 km)"));
        }
        if let Some(t) = self.time_s.filter(|t| !t.is_finite()) {
            return Err(format!("point {i}: time {t} isn't a finite number of seconds"));
        }
        Ok(())
    }
}

/// Checks a parsed route: at least one point, at most [`MAX_POINTS`], each in range.
fn checked(points: Vec<Point>, what: &str) -> Result<Vec<Point>, String> {
    if points.is_empty() {
        return Err(format!("the {what} has no points"));
    }
    if points.len() > MAX_POINTS {
        return Err(format!("the {what} has {} points, over the {MAX_POINTS} a route may hold", points.len()));
    }
    for (i, p) in points.iter().enumerate() {
        p.check(i)?;
    }
    Ok(points)
}

fn parse_xml<'a>(text: &'a str, what: &str) -> Result<roxmltree::Document<'a>, String> {
    roxmltree::Document::parse(text).map_err(|e| format!("the {what} isn't well-formed XML: {e}"))
}

fn child_text<'a>(node: roxmltree::Node<'a, 'a>, name: &str) -> Option<&'a str> {
    node.children().find(|c| c.is_element() && c.tag_name().name() == name).and_then(|c| c.text()).map(str::trim)
}

fn number(text: &str, what: &str) -> Result<f64, String> {
    text.trim().parse::<f64>().map_err(|_| format!("{what} `{}` isn't a number", text.trim()))
}

/// The points of a GPX document: its track points (`trkpt`, every segment of every track in
/// order); without any, its route points (`rtept`); without those, its waypoints (`wpt`). Each
/// keeps its `ele` and `time`.
pub fn parse_gpx(text: &str) -> Result<Vec<Point>, String> {
    let doc = parse_xml(text, "GPX")?;
    if doc.root_element().tag_name().name() != "gpx" {
        return Err(format!("the GPX's root element is <{}>, not <gpx>", doc.root_element().tag_name().name()));
    }
    let of = |kind: &str| -> Result<Vec<Point>, String> {
        doc.descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == kind)
            .map(|n| {
                let attr = |a: &str| n.attribute(a).ok_or_else(|| format!("a <{kind}> has no `{a}`")).and_then(|v| number(v, a));
                let altitude = child_text(n, "ele").map(|e| number(e, "ele")).transpose()?;
                let time_s = match child_text(n, "time") {
                    Some(t) => Some(iso8601_s(t).ok_or_else(|| format!("a <{kind}>'s time `{t}` isn't an ISO 8601 date and time"))?),
                    None => None,
                };
                Ok(Point { latitude: attr("lat")?, longitude: attr("lon")?, altitude, time_s })
            })
            .collect()
    };
    let mut points = of("trkpt")?;
    if points.is_empty() {
        points = of("rtept")?;
    }
    if points.is_empty() {
        points = of("wpt")?;
    }
    checked(points, "GPX")
}

/// The points of a KML document: a `gx:Track`'s `gx:coord`s with their `when`s when it has one,
/// otherwise every `coordinates` element in order (a `LineString`'s path, a `Point`'s place), each
/// `longitude,latitude[,altitude]`. An altitude of exactly 0 in `coordinates` is KML's "clamped
/// to ground" default and is kept.
pub fn parse_kml(text: &str) -> Result<Vec<Point>, String> {
    let doc = parse_xml(text, "KML")?;
    if doc.root_element().tag_name().name() != "kml" {
        return Err(format!("the KML's root element is <{}>, not <kml>", doc.root_element().tag_name().name()));
    }
    let mut points = Vec::new();
    for track in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "Track") {
        let elements = |name: &str| track.children().filter(|c| c.is_element() && c.tag_name().name() == name).collect::<Vec<_>>();
        let (whens, coords) = (elements("when"), elements("coord"));
        if !whens.is_empty() && whens.len() != coords.len() {
            return Err(format!("a gx:Track has {} <when>s for {} <gx:coord>s", whens.len(), coords.len()));
        }
        for (i, c) in coords.iter().enumerate() {
            let text = c.text().unwrap_or("");
            let mut p = coordinate(text, ' ')?;
            if let Some(w) = whens.get(i) {
                let t = w.text().unwrap_or("").trim();
                p.time_s = Some(iso8601_s(t).ok_or_else(|| format!("a <when> `{t}` isn't an ISO 8601 date and time"))?);
            }
            points.push(p);
        }
    }
    if points.is_empty() {
        for c in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "coordinates") {
            for tuple in c.text().unwrap_or("").split_whitespace() {
                points.push(coordinate(tuple, ',')?);
            }
        }
    }
    checked(points, "KML")
}

/// One KML coordinate, `lon<sep>lat[<sep>alt]`.
fn coordinate(text: &str, sep: char) -> Result<Point, String> {
    let parts: Vec<&str> = if sep == ' ' { text.split_whitespace().collect() } else { text.split(sep).collect() };
    match parts.as_slice() {
        [lon, lat] => Ok(Point::new(number(lat, "latitude")?, number(lon, "longitude")?)),
        [lon, lat, alt] => {
            Ok(Point { altitude: Some(number(alt, "altitude")?), ..Point::new(number(lat, "latitude")?, number(lon, "longitude")?) })
        }
        _ => Err(format!("KML coordinate `{}` isn't longitude,latitude[,altitude]", text.trim())),
    }
}

/// Points given as JSON: an array of `{latitude, longitude, altitude?, time_s?}` objects (`lat`
/// and `lon` too) or of `[latitude, longitude]` / `[latitude, longitude, altitude]` arrays.
pub fn parse_points(v: &Value) -> Result<Vec<Point>, String> {
    let list = v.as_array().ok_or("`points` must be an array of {latitude, longitude} objects or [latitude, longitude] pairs")?;
    let points = list
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let num = |v: Option<&Value>, what: &str| -> Result<Option<f64>, String> {
                match v {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("point {i}: {what} {v} isn't a number")),
                }
            };
            let need = |v: Option<&Value>, what: &str| num(v, what)?.ok_or_else(|| format!("point {i} has no {what}"));
            match p {
                Value::Array(a) if (2..=3).contains(&a.len()) => Ok(Point {
                    latitude: need(a.first(), "latitude")?,
                    longitude: need(a.get(1), "longitude")?,
                    altitude: num(a.get(2), "altitude")?,
                    time_s: None,
                }),
                Value::Object(o) => Ok(Point {
                    latitude: need(o.get("latitude").or_else(|| o.get("lat")), "latitude")?,
                    longitude: need(o.get("longitude").or_else(|| o.get("lon")), "longitude")?,
                    altitude: num(o.get("altitude"), "altitude")?,
                    time_s: num(o.get("time_s"), "time_s")?,
                }),
                other => Err(format!("point {i} ({other}) isn't {{latitude, longitude}} or [latitude, longitude]")),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    checked(points, "point list")
}

/// Seconds since the Unix epoch of an ISO 8601 / RFC 3339 date and time (`2026-12-02T10:00:00Z`,
/// fractions and `+hh:mm` offsets; no zone reads as UTC), or `None`.
pub fn iso8601_s(text: &str) -> Option<f64> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', 't', ' '])?;
    let mut d = date.splitn(3, '-');
    let (y, m, day): (i64, u32, u32) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || date.len() != 10 {
        return None;
    }
    let (clock, offset_s) = if let Some(c) = rest.strip_suffix(['Z', 'z']) {
        (c, 0)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (c, off) = rest.split_at(i);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let off = &off[1..];
        let (h, mi) = off.split_once(':').unwrap_or((off.get(..2)?, off.get(2..)?));
        let (h, mi): (i64, i64) = (h.parse().ok()?, if mi.is_empty() { 0 } else { mi.parse().ok()? });
        (c, sign * (h * 3600 + mi * 60))
    } else {
        (rest, 0)
    };
    let mut c = clock.splitn(3, ':');
    let (h, mi): (i64, i64) = (c.next()?.parse().ok()?, c.next()?.parse().ok()?);
    let s: f64 = c.next().map_or(Some(0.0), |s| s.parse().ok())?;
    if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0.0..61.0).contains(&s) {
        return None;
    }
    Some((days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 - offset_s) as f64 + s)
}

/// Days from 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The great-circle distance between two points, meters (haversine).
pub fn distance_m(a: &Point, b: &Point) -> f64 {
    let (la1, la2) = (a.latitude.to_radians(), b.latitude.to_radians());
    let (dla, dlo) = (la2 - la1, (b.longitude - a.longitude).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * h.sqrt().min(1.0).asin()
}

/// The initial bearing from `a` to `b`, degrees clockwise from true north in [0, 360).
pub fn bearing_deg(a: &Point, b: &Point) -> f64 {
    let (la1, la2) = (a.latitude.to_radians(), b.latitude.to_radians());
    let dlo = (b.longitude - a.longitude).to_radians();
    let y = dlo.sin() * la2.cos();
    let x = la1.cos() * la2.sin() - la1.sin() * la2.cos() * dlo.cos();
    let deg = y.atan2(x).to_degrees().rem_euclid(360.0);
    if deg >= 360.0 { 0.0 } else { deg }
}

/// How a route is paced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pace {
    /// A constant speed along the path, m/s.
    Speed(f64),
    /// The route's own timestamps, played `rate` times as fast (1: real time).
    Timestamps { rate: f64 },
}

/// Where the device is at one moment of a route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: Option<f64>,
    /// Ground speed, m/s (0 when stopped or at the end).
    pub speed_mps: f64,
    /// Course over ground, degrees clockwise from true north.
    pub bearing_deg: f64,
    /// The index of the point this fix is past (the leg from it to the next).
    pub leg: usize,
    /// Meters along the route from its first point.
    pub distance_m: f64,
}

/// A route with the time each point is reached.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    points: Vec<Point>,
    /// Seconds from the start at which each point is reached.
    times: Vec<f64>,
    /// Meters along the route at each point.
    distances: Vec<f64>,
}

impl Plan {
    /// Paces `points`. A [`Pace::Timestamps`] needs every point's time, never going backwards.
    pub fn new(points: Vec<Point>, pace: Pace) -> Result<Plan, String> {
        let points = checked(points, "route")?;
        let mut distances = Vec::with_capacity(points.len());
        let mut along = 0.0;
        for (i, p) in points.iter().enumerate() {
            if i > 0 {
                along += distance_m(&points[i - 1], p);
            }
            distances.push(along);
        }
        let times = match pace {
            Pace::Speed(v) => {
                if !(v.is_finite() && v > 0.0 && v <= MAX_SPEED_MPS) {
                    return Err(format!("speed {v} m/s must be above 0 and at most {MAX_SPEED_MPS} m/s"));
                }
                distances.iter().map(|d| d / v).collect()
            }
            Pace::Timestamps { rate } => {
                if !(rate.is_finite() && rate > 0.0 && rate <= 1_000.0) {
                    return Err(format!("rate {rate} must be above 0 and at most 1000"));
                }
                let mut times = Vec::with_capacity(points.len());
                for (i, p) in points.iter().enumerate() {
                    let t =
                        p.time_s.ok_or_else(|| format!("point {i} has no time: give `speed` (m/s) to pace a route without timestamps"))?;
                    times.push(t);
                }
                if let Some(i) = (1..times.len()).find(|&i| times[i] < times[i - 1]) {
                    return Err(format!("point {i}'s time is before point {}'s: the timestamps must not go backwards", i - 1));
                }
                let t0 = times[0];
                times.iter().map(|t| (t - t0) / rate).collect()
            }
        };
        Ok(Plan { points, times, distances })
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// How long one pass takes, seconds.
    pub fn duration_s(&self) -> f64 {
        self.times.last().copied().unwrap_or(0.0)
    }

    /// The route's length, meters.
    pub fn distance_m(&self) -> f64 {
        self.distances.last().copied().unwrap_or(0.0)
    }

    /// Where the route is `t` seconds after its start (clamped to the route).
    pub fn at(&self, t: f64) -> Fix {
        let n = self.points.len();
        let t = t.clamp(0.0, self.duration_s());
        // The last point reached at or before `t`, skipping legs that take no time.
        let leg = self.times.partition_point(|&x| x <= t).saturating_sub(1).min(n - 1);
        let a = &self.points[leg];
        let Some(b) = self.points.get(leg + 1) else {
            let back = n.checked_sub(2).map(|i| &self.points[i]);
            return Fix {
                latitude: a.latitude,
                longitude: a.longitude,
                altitude: a.altitude,
                speed_mps: 0.0,
                bearing_deg: back.map_or(0.0, |p| bearing_deg(p, a)),
                leg,
                distance_m: self.distance_m(),
            };
        };
        let span = self.times[leg + 1] - self.times[leg];
        let f = if span > 0.0 { ((t - self.times[leg]) / span).clamp(0.0, 1.0) } else { 1.0 };
        let length = self.distances[leg + 1] - self.distances[leg];
        let lerp = |x: f64, y: f64| x + (y - x) * f;
        let altitude = match (a.altitude, b.altitude) {
            (Some(x), Some(y)) => Some(lerp(x, y)),
            (x, y) => x.or(y),
        };
        Fix {
            latitude: lerp(a.latitude, b.latitude),
            // The short way across the antimeridian.
            longitude: {
                let mut d = b.longitude - a.longitude;
                if d > 180.0 {
                    d -= 360.0;
                } else if d < -180.0 {
                    d += 360.0;
                }
                let lon = a.longitude + d * f;
                if lon > 180.0 {
                    lon - 360.0
                } else if lon < -180.0 {
                    lon + 360.0
                } else {
                    lon
                }
            },
            altitude,
            speed_mps: if span > 0.0 { length / span } else { 0.0 },
            bearing_deg: bearing_deg(a, b),
            leg,
            distance_m: self.distances[leg] + length * f,
        }
    }
}

/// A playback's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    /// Played to the end (a looped route never finishes).
    Finished,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Playing => "playing",
            State::Paused => "paused",
            State::Finished => "finished",
        }
    }
}

/// Where a playback is at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub fix: Fix,
    /// Seconds of route played, all laps.
    pub elapsed_s: f64,
    /// Completed passes of a looped route.
    pub lap: u64,
    /// How far into this pass, 0 to 1.
    pub progress: f64,
    pub state: State,
}

/// A plan being played on its caller's clock (seconds, any origin, never going backwards).
#[derive(Clone, Debug)]
pub struct Playback {
    plan: Plan,
    looped: bool,
    /// Route seconds played before the current run (the time at the last pause).
    banked_s: f64,
    /// When the current run started on the caller's clock; `None` while paused.
    since: Option<f64>,
}

impl Playback {
    /// Starts playing `plan` at `now`. A looped route of no duration (one point, or every point
    /// at one time) is refused: it would set one place forever.
    pub fn start(plan: Plan, looped: bool, now: f64) -> Result<Playback, String> {
        if looped && plan.duration_s() <= 0.0 {
            return Err("a looped route needs at least two distinct points (or times) to move between".into());
        }
        Ok(Playback { plan, looped, banked_s: 0.0, since: Some(now) })
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn looped(&self) -> bool {
        self.looped
    }

    fn elapsed(&self, now: f64) -> f64 {
        self.banked_s + self.since.map_or(0.0, |s| (now - s).max(0.0))
    }

    /// Pauses at `now`; pausing a paused or finished playback changes nothing.
    pub fn pause(&mut self, now: f64) {
        if self.position(now).state == State::Playing {
            self.banked_s = self.elapsed(now);
            self.since = None;
        }
    }

    /// Resumes at `now` where it paused; resuming one that plays or finished changes nothing.
    pub fn resume(&mut self, now: f64) {
        if self.since.is_none() {
            self.since = Some(now);
        }
    }

    /// Where the playback is at `now`.
    pub fn position(&self, now: f64) -> Position {
        let elapsed = self.elapsed(now);
        let duration = self.plan.duration_s();
        let (t, lap, finished) = if self.looped {
            ((elapsed % duration), (elapsed / duration).floor() as u64, false)
        } else {
            (elapsed.min(duration), 0, elapsed >= duration)
        };
        let state = match (finished, self.since.is_some()) {
            (true, _) => State::Finished,
            (false, true) => State::Playing,
            (false, false) => State::Paused,
        };
        let progress = if duration > 0.0 { (t / duration).clamp(0.0, 1.0) } else { 1.0 };
        Position { fix: self.plan.at(t), elapsed_s: if self.looped { elapsed } else { elapsed.min(duration) }, lap, progress, state }
    }

    /// When, on the caller's clock, a playing route reaches its end; `None` when looped or paused.
    pub fn ends_at(&self) -> Option<f64> {
        let since = self.since.filter(|_| !self.looped)?;
        Some(since + (self.plan.duration_s() - self.banked_s).max(0.0))
    }
}

/// The console's `geo fix` for a fix (stock syntax: `geo fix <longitude> <latitude> [<altitude>
/// [<satellites> [<velocity>]]]`, velocity in knots). The console takes no course: a GPS reader
/// that wants a bearing works it out from successive fixes, as it does on a real device.
pub fn geo_fix_command(fix: &Fix, satellites: u32) -> String {
    let knots = fix.speed_mps / MPS_PER_KNOT;
    format!(
        "geo fix {} {} {} {} {}",
        trim(fix.longitude, 7),
        trim(fix.latitude, 7),
        trim(fix.altitude.unwrap_or(0.0), 2),
        satellites.clamp(1, 12),
        trim(knots, 2)
    )
}

/// `v` with at most `places` decimals and no trailing zeros (`-122.25`, `0`).
fn trim(v: f64, places: usize) -> String {
    let s = format!("{v:.places$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GPX: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1">
  <wpt lat="1" lon="1"><name>ignored when there is a track</name></wpt>
  <trk><name>Loop</name>
    <trkseg>
      <trkpt lat="37.0" lon="-122.0"><ele>10</ele><time>2026-12-02T10:00:00Z</time></trkpt>
      <trkpt lat="37.001" lon="-122.0"><ele>20</ele><time>2026-12-02T10:00:10Z</time></trkpt>
    </trkseg>
    <trkseg>
      <trkpt lat="37.001" lon="-121.999"><time>2026-12-02T10:00:30.5Z</time></trkpt>
    </trkseg>
  </trk>
</gpx>"#;

    #[test]
    fn gpx_reads_track_points_with_elevation_and_time() {
        let pts = parse_gpx(GPX).expect("gpx");
        assert_eq!(pts.len(), 3);
        assert_eq!((pts[0].latitude, pts[0].longitude, pts[0].altitude), (37.0, -122.0, Some(10.0)));
        assert_eq!(pts[1].time_s.expect("time") - pts[0].time_s.expect("time"), 10.0);
        assert_eq!(pts[2].time_s.expect("time") - pts[0].time_s.expect("time"), 30.5);
        assert_eq!(pts[2].altitude, None);
    }

    #[test]
    fn gpx_falls_back_to_route_points_then_waypoints() {
        let rte = r#"<gpx><rte><rtept lat="1" lon="2"/><rtept lat="3" lon="4"/></rte><wpt lat="9" lon="9"/></gpx>"#;
        assert_eq!(parse_gpx(rte).expect("rte").iter().map(|p| p.latitude).collect::<Vec<_>>(), [1.0, 3.0]);
        let wpt = r#"<gpx><wpt lat="5" lon="6"/></gpx>"#;
        assert_eq!(parse_gpx(wpt).expect("wpt"), [Point::new(5.0, 6.0)]);
    }

    #[test]
    fn gpx_refuses_what_isnt_a_route() {
        for (doc, says) in [
            ("<gpx>", "isn't well-formed XML"),
            ("<kml/>", "not <gpx>"),
            ("<gpx/>", "has no points"),
            (r#"<gpx><wpt lat="91" lon="0"/></gpx>"#, "latitude 91 isn't between -90 and 90"),
            (r#"<gpx><wpt lat="0"/></gpx>"#, "has no `lon`"),
            (r#"<gpx><wpt lat="0" lon="east"/></gpx>"#, "lon `east` isn't a number"),
            (r#"<gpx><wpt lat="0" lon="0"><time>yesterday</time></wpt></gpx>"#, "isn't an ISO 8601"),
        ] {
            let err = parse_gpx(doc).expect_err(doc);
            assert!(err.contains(says), "{doc}: {err}");
        }
    }

    #[test]
    fn kml_reads_a_line_string_and_a_gx_track() {
        let line = r#"<kml xmlns="http://www.opengis.net/kml/2.2"><Placemark><LineString><coordinates>
            -122.0,37.0,5 -122.0,37.001
            </coordinates></LineString></Placemark></kml>"#;
        let pts = parse_kml(line).expect("line");
        assert_eq!(pts, [Point { altitude: Some(5.0), ..Point::new(37.0, -122.0) }, Point::new(37.001, -122.0)]);
        let track = r#"<kml xmlns="http://www.opengis.net/kml/2.2" xmlns:gx="http://www.google.com/kml/ext/2.2">
            <Placemark><gx:Track>
              <when>2026-12-02T10:00:00Z</when><when>2026-12-02T10:00:04+00:00</when>
              <gx:coord>-122.0 37.0 1</gx:coord><gx:coord>-122.0 37.001 2</gx:coord>
            </gx:Track></Placemark>
            <Placemark><Point><coordinates>0,0</coordinates></Point></Placemark></kml>"#;
        let pts = parse_kml(track).expect("track");
        assert_eq!(pts.len(), 2, "a track wins over loose coordinates");
        assert_eq!(pts[1].time_s.expect("time") - pts[0].time_s.expect("time"), 4.0);
        assert_eq!(pts[1].altitude, Some(2.0));
        for (doc, says) in [
            ("<gpx/>", "not <kml>"),
            ("<kml><coordinates>1</coordinates></kml>", "isn't longitude,latitude"),
            ("<kml/>", "has no points"),
            (
                r#"<kml xmlns:gx="x"><gx:Track><when>2026-12-02T10:00:00Z</when><gx:coord>0 0 0</gx:coord><gx:coord>0 1 0</gx:coord></gx:Track></kml>"#,
                "1 <when>s for 2",
            ),
        ] {
            let err = parse_kml(doc).expect_err(doc);
            assert!(err.contains(says), "{doc}: {err}");
        }
    }

    #[test]
    fn points_take_objects_or_pairs() {
        let pts =
            parse_points(&json!([[1, 2], [3, 4, 5], {"lat": 6, "lon": 7, "time_s": 9}, {"latitude": 8, "longitude": 9}])).expect("points");
        assert_eq!(pts[1].altitude, Some(5.0));
        assert_eq!(pts[2], Point { time_s: Some(9.0), ..Point::new(6.0, 7.0) });
        for (v, says) in [
            (json!("1,2"), "must be an array"),
            (json!([]), "has no points"),
            (json!([[1]]), "isn't {latitude, longitude}"),
            (json!([{"latitude": 1}]), "point 0 has no longitude"),
            (json!([{"latitude": "1", "longitude": 2}]), "latitude \"1\" isn't a number"),
            (json!([[0, 181]]), "longitude 181"),
        ] {
            let err = parse_points(&v).expect_err(&v.to_string());
            assert!(err.contains(says), "{v}: {err}");
        }
    }

    #[test]
    fn iso8601_reads_zones_and_fractions() {
        assert_eq!(iso8601_s("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(iso8601_s("2000-03-01T00:00:00Z"), Some(951_868_800.0));
        assert_eq!(iso8601_s("2026-12-02T10:00:00.25Z"), Some(1_796_205_600.25));
        assert_eq!(iso8601_s("2026-12-02T12:00:00+02:00"), iso8601_s("2026-12-02T10:00:00Z"));
        assert_eq!(iso8601_s("2026-12-02T05:00:00-0500"), iso8601_s("2026-12-02T10:00:00Z"));
        assert_eq!(iso8601_s("2026-12-02T10:00:00"), iso8601_s("2026-12-02T10:00:00Z"));
        for bad in ["", "2026-12-02", "2026-13-01T00:00:00Z", "2026-12-02T25:00:00Z", "noon"] {
            assert_eq!(iso8601_s(bad), None, "{bad}");
        }
    }

    #[test]
    fn distance_and_bearing_are_great_circle() {
        let a = Point::new(0.0, 0.0);
        // A degree of latitude is about 111.2 km on the mean sphere.
        assert!((distance_m(&a, &Point::new(1.0, 0.0)) - 111_195.0).abs() < 1.0);
        assert_eq!(bearing_deg(&a, &Point::new(1.0, 0.0)), 0.0);
        assert!((bearing_deg(&a, &Point::new(0.0, 1.0)) - 90.0).abs() < 1e-9);
        assert!((bearing_deg(&a, &Point::new(-1.0, 0.0)) - 180.0).abs() < 1e-9);
        assert!((bearing_deg(&a, &Point::new(0.0, -1.0)) - 270.0).abs() < 1e-9);
    }

    fn north(n: usize, step_deg: f64) -> Vec<Point> {
        (0..n).map(|i| Point::new(i as f64 * step_deg, 0.0)).collect()
    }

    #[test]
    fn a_speed_paces_the_path_by_distance() {
        let plan = Plan::new(north(3, 0.001), Pace::Speed(10.0)).expect("plan");
        let leg = distance_m(&Point::new(0.0, 0.0), &Point::new(0.001, 0.0));
        assert!((plan.duration_s() - 2.0 * leg / 10.0).abs() < 1e-9);
        let mid = plan.at(leg / 10.0 / 2.0);
        assert!((mid.latitude - 0.0005).abs() < 1e-12, "{mid:?}");
        assert_eq!((mid.leg, mid.speed_mps, mid.bearing_deg), (0, 10.0, 0.0));
        assert!((mid.distance_m - leg / 2.0).abs() < 1e-6);
        let end = plan.at(1e9);
        assert_eq!((end.latitude, end.speed_mps, end.leg, end.bearing_deg), (0.002, 0.0, 2, 0.0));
        assert_eq!(plan.at(-5.0).latitude, 0.0);
        for v in [0.0, -1.0, f64::NAN, 1001.0] {
            assert!(Plan::new(north(2, 1.0), Pace::Speed(v)).is_err(), "{v}");
        }
    }

    #[test]
    fn timestamps_pace_by_the_routes_own_times_and_rate() {
        let pts = parse_gpx(GPX).expect("gpx");
        let plan = Plan::new(pts.clone(), Pace::Timestamps { rate: 1.0 }).expect("plan");
        assert_eq!(plan.duration_s(), 30.5);
        let f = plan.at(5.0);
        assert!((f.latitude - 37.0005).abs() < 1e-9);
        assert_eq!(f.altitude, Some(15.0));
        assert!((f.speed_mps - distance_m(&pts[0], &pts[1]) / 10.0).abs() < 1e-9);
        // The second leg has no elevation at its end: the start's carries.
        assert_eq!(plan.at(20.0).altitude, Some(20.0));
        let fast = Plan::new(pts.clone(), Pace::Timestamps { rate: 2.0 }).expect("fast");
        assert_eq!(fast.duration_s(), 15.25);
        let err = Plan::new(north(2, 1.0), Pace::Timestamps { rate: 1.0 }).expect_err("no times");
        assert!(err.contains("point 0 has no time: give `speed`"), "{err}");
        let mut back = pts;
        back[2].time_s = Some(0.0);
        let err = Plan::new(back, Pace::Timestamps { rate: 1.0 }).expect_err("backwards");
        assert!(err.contains("point 2's time is before point 1's"), "{err}");
    }

    #[test]
    fn a_stop_in_the_timestamps_holds_the_place() {
        let mut pts = north(3, 0.001);
        for (p, t) in pts.iter_mut().zip([0.0, 10.0, 20.0]) {
            p.time_s = Some(t);
        }
        pts[1].latitude = 0.0;
        let plan = Plan::new(pts, Pace::Timestamps { rate: 1.0 }).expect("plan");
        let f = plan.at(5.0);
        assert_eq!((f.latitude, f.speed_mps), (0.0, 0.0));
    }

    #[test]
    fn a_leg_across_the_antimeridian_goes_the_short_way() {
        let plan = Plan::new(vec![Point::new(0.0, 179.0), Point::new(0.0, -179.0)], Pace::Speed(100.0)).expect("plan");
        let mid = plan.at(plan.duration_s() / 2.0);
        assert!((mid.longitude.abs() - 180.0).abs() < 1e-9, "{mid:?}");
        let quarter = plan.at(plan.duration_s() * 0.75);
        assert!((quarter.longitude + 179.5).abs() < 1e-9, "{quarter:?}");
        assert!(plan.distance_m() < 300_000.0, "two degrees, not 358");
    }

    #[test]
    fn playback_pauses_resumes_and_finishes() {
        let plan = Plan::new(north(2, 0.001), Pace::Speed(1.0)).expect("plan");
        let d = plan.duration_s();
        let mut pb = Playback::start(plan, false, 100.0).expect("start");
        assert_eq!(pb.ends_at(), Some(100.0 + d));
        pb.pause(110.0);
        assert_eq!(pb.position(500.0).state, State::Paused);
        assert_eq!(pb.position(500.0).elapsed_s, 10.0);
        assert_eq!(pb.ends_at(), None);
        pb.pause(600.0);
        pb.resume(1000.0);
        pb.resume(1001.0);
        let p = pb.position(1005.0);
        assert_eq!((p.state, p.elapsed_s), (State::Playing, 15.0));
        assert!((p.progress - 15.0 / d).abs() < 1e-12);
        assert_eq!(pb.ends_at(), Some(1000.0 + d - 10.0));
        let end = pb.position(1e6);
        assert_eq!((end.state, end.progress, end.elapsed_s), (State::Finished, 1.0, d));
        pb.pause(1e6);
        assert_eq!(pb.position(1e6 + 1.0).state, State::Finished);
    }

    #[test]
    fn a_looped_playback_counts_laps_and_never_finishes() {
        let plan = Plan::new(north(2, 0.001), Pace::Speed(1.0)).expect("plan");
        let d = plan.duration_s();
        let pb = Playback::start(plan.clone(), true, 0.0).expect("loop");
        let p = pb.position(2.5 * d);
        assert_eq!((p.state, p.lap), (State::Playing, 2));
        assert!((p.progress - 0.5).abs() < 1e-9);
        assert_eq!(pb.ends_at(), None);
        let one = Plan::new(north(1, 0.0), Pace::Speed(1.0)).expect("one point");
        assert!(Playback::start(one.clone(), true, 0.0).is_err());
        let p = Playback::start(one, false, 0.0).expect("once").position(0.0);
        assert_eq!((p.state, p.progress), (State::Finished, 1.0));
    }

    #[test]
    fn geo_fix_is_the_stock_syntax_in_knots() {
        let fix = Fix {
            latitude: 37.5,
            longitude: -122.25,
            altitude: Some(12.345),
            speed_mps: 1852.0 / 3600.0 * 10.0,
            bearing_deg: 0.0,
            leg: 0,
            distance_m: 0.0,
        };
        assert_eq!(geo_fix_command(&fix, 8), "geo fix -122.25 37.5 12.35 8 10");
        let still = Fix { altitude: None, speed_mps: 0.0, latitude: -0.000_000_01, ..fix };
        assert_eq!(geo_fix_command(&still, 40), "geo fix -122.25 0 0 12 0");
    }
}
