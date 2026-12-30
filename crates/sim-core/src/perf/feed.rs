//! The cursor of `perf_watch` (#2469): a device's recorded samples as a long poll that holds no
//! state on the host. One pass writes its metrics one after another, and a sampler in another
//! process writes them in batches ([`store::FLUSH_MS`](super::store::FLUSH_MS)), so a sample can
//! reach the store after a newer one of another metric. The cursor is therefore a time all metrics
//! were read to and, for each metric read past it, that metric's own newest time.

use std::collections::BTreeMap;

use serde::Serialize;

use super::valid_metric;

const PREFIX: &str = "p1|";

/// A sample older than this has reached the store, whichever process wrote it: six batches.
const SETTLED_MS: i64 = 6 * super::store::FLUSH_MS;

/// Where a caller's reading of the feed stands. Times are Unix ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    base: i64,
    seen: BTreeMap<String, i64>,
}

/// The values recorded at one time, by metric.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sample {
    pub t: i64,
    pub values: BTreeMap<String, f64>,
}

/// One answer: what came after the caller's cursor, oldest first, and the cursor to pass next.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub samples: Vec<Sample>,
    pub cursor: Cursor,
    /// The answer is full: call again for the rest.
    pub more: bool,
}

impl Cursor {
    /// A feed read from `now` on.
    pub fn start(now: i64) -> Cursor {
        Cursor { base: now, seen: BTreeMap::new() }
    }

    pub fn parse(text: &str) -> Result<Cursor, String> {
        let read = || {
            let (base, seen) = text.strip_prefix(PREFIX)?.split_once('|')?;
            let seen = seen.split(',').filter(|s| !s.is_empty()).map(|item| {
                let (metric, t) = item.split_once(':')?;
                Some((valid_metric(metric).then(|| metric.to_owned())?, t.parse().ok()?))
            });
            Some(Cursor { base: base.parse().ok()?, seen: seen.collect::<Option<_>>()? })
        };
        read().ok_or_else(|| format!("`cursor` {text:?} isn't one `perf_watch` answered; call without a cursor to start"))
    }

    pub fn encode(&self) -> String {
        let seen: Vec<String> = self.seen.iter().map(|(m, t)| format!("{m}:{t}")).collect();
        format!("{PREFIX}{}|{}", self.base, seen.join(","))
    }

    /// The time `metric` was read to: its next sample is after it.
    pub fn after(&self, metric: &str) -> i64 {
        self.seen.get(metric).map_or(self.base, |t| *t.max(&self.base))
    }

    /// The answer for the `(time, value)` samples each metric has after [`Cursor::after`], at most
    /// `max` times of them.
    pub fn page(&self, series: &[(String, Vec<(i64, f64)>)], max: usize, now: i64) -> Page {
        let mut by_time: BTreeMap<i64, BTreeMap<String, f64>> = BTreeMap::new();
        for (metric, points) in series {
            for (t, v) in points.iter().filter(|(t, _)| *t > self.after(metric)) {
                by_time.entry(*t).or_default().insert(metric.clone(), *v);
            }
        }
        let more = by_time.len() > max;
        let samples: Vec<Sample> = by_time.into_iter().take(max).map(|(t, values)| Sample { t, values }).collect();
        let mut cursor = self.clone();
        for s in &samples {
            for metric in s.values.keys() {
                cursor.seen.insert(metric.clone(), s.t);
            }
        }
        if !more {
            // Nothing older can still come, so a metric with no samples doesn't hold the cursor back.
            cursor.base = cursor.base.max(now - SETTLED_MS);
        }
        let base = cursor.base;
        cursor.seen.retain(|_, t| *t > base);
        Page { samples, cursor, more }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000_000;

    fn series(rows: &[(&str, &[i64])]) -> Vec<(String, Vec<(i64, f64)>)> {
        rows.iter().map(|(m, ts)| ((*m).to_owned(), ts.iter().map(|s| (T0 + s * 1000, *s as f64)).collect())).collect()
    }

    fn times(p: &Page) -> Vec<(i64, Vec<&str>)> {
        p.samples.iter().map(|s| ((s.t - T0) / 1000, s.values.keys().map(String::as_str).collect())).collect()
    }

    #[test]
    fn a_page_joins_the_metrics_of_one_time_and_answers_nothing_twice() {
        let start = Cursor::start(T0);
        let all = series(&[("cpu.pct", &[0, 1, 2]), ("mem.footprint", &[1, 2])]);
        let got = start.page(&all, 10, T0 + 2000);
        assert_eq!(times(&got), [(1, vec!["cpu.pct", "mem.footprint"]), (2, vec!["cpu.pct", "mem.footprint"])]);
        assert!(!got.more);
        assert!(got.cursor.page(&all, 10, T0 + 2000).samples.is_empty());
    }

    #[test]
    fn a_metric_that_reaches_the_store_late_is_not_lost() {
        let start = Cursor::start(T0);
        let first = start.page(&series(&[("cpu.pct", &[1, 2, 3])]), 10, T0 + 3000);
        // Another process's batch lands: older times than the cpu samples already answered.
        let late = first.cursor.page(&series(&[("cpu.pct", &[1, 2, 3]), ("frames.fps", &[1, 2])]), 10, T0 + 4000);
        assert_eq!(times(&late), [(1, vec!["frames.fps"]), (2, vec!["frames.fps"])]);
    }

    #[test]
    fn a_full_page_says_more_and_the_next_goes_on() {
        let all = series(&[("cpu.pct", &[1, 2, 3]), ("frames.fps", &[2, 3])]);
        // Long after: an unread rest is not skipped for being old.
        let now = T0 + 3_600_000;
        let first = Cursor::start(T0).page(&all, 2, now);
        assert_eq!((times(&first), first.more), (vec![(1, vec!["cpu.pct"]), (2, vec!["cpu.pct", "frames.fps"])], true));
        let rest = first.cursor.page(&all, 2, now);
        assert_eq!((times(&rest), rest.more), (vec![(3, vec!["cpu.pct", "frames.fps"])], false));
    }

    #[test]
    fn a_metric_nobody_records_does_not_hold_the_cursor_back() {
        let now = T0 + 600_000;
        let got = Cursor::start(T0).page(&series(&[("cpu.pct", &[1, 599])]), 10, now);
        assert_eq!(got.cursor.after("energy.w"), now - SETTLED_MS);
        assert_eq!(got.cursor.after("cpu.pct"), T0 + 599_000);
        assert_eq!(got.cursor.encode(), format!("p1|{}|cpu.pct:{}", now - SETTLED_MS, T0 + 599_000));
    }

    #[test]
    fn a_cursor_round_trips_and_a_foreign_one_is_refused() {
        let c = Cursor::start(T0).page(&series(&[("app.com.example.cpu.pct", &[5]), ("frames.fps", &[4])]), 10, T0 + 5000).cursor;
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        assert_eq!(Cursor::parse("p1|7|"), Ok(Cursor::start(7)));
        for bad in ["", "f2|x|", "p1|x|", "p1|7", "p1|7|cpu.pct", "p1|7|CPU:1", "p1|7|cpu.pct:x"] {
            assert!(Cursor::parse(bad).expect_err(bad).contains("perf_watch"), "{bad}");
        }
    }
}
