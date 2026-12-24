use super::*;

const PIT_HZ: u64 = 1_193_182;
const TIMES: [u64; 9] = [0, 1, 9, 10, 838, 1_000_000_007, 1 << 40, u64::MAX - 1, u64::MAX];

#[test]
fn ticks_never_go_back_and_a_deadline_is_the_first_moment() {
    for hz in [1, PIT_HZ, 3_579_545, NS, u64::MAX] {
        for w in TIMES.windows(2) {
            assert!(ns_to_ticks(w[0], hz) <= ns_to_ticks(w[1], hz), "{w:?} at {hz}");
        }
        for ticks in [1, 2, 255, 0x1_0000, 1 << 32] {
            let at = ticks_to_ns(ticks, hz);
            assert!(at == u64::MAX || ns_to_ticks(at, hz) >= ticks, "{ticks} at {hz}");
            assert!(at == 0 || ns_to_ticks(at - 1, hz) < ticks, "{ticks} at {hz}");
        }
    }
    assert_eq!((ticks_to_ns(1, 0), ns_to_ticks(1, 0)), (u64::MAX, 0));
}

#[test]
fn the_pm_timer_wraps_at_24_bits() {
    let hz = 3_579_545;
    assert_eq!(pm_timer(ticks_to_ns(PM_TIMER_COUNTS - 1, hz), hz), 0xff_ffff);
    assert_eq!(pm_timer(ticks_to_ns(PM_TIMER_COUNTS, hz), hz), 0);
}

/// Counts tick by tick from `from` and says after how many the comparator is reached.
fn steps_to(cmp: u64, from: u64, narrow: bool) -> u64 {
    (1..).find(|&n| hpet_width(from.wrapping_add(n), narrow) == hpet_width(cmp, narrow)).expect("a small distance")
}

#[test]
fn a_comparator_fires_when_the_counter_steps_onto_it() {
    for narrow in [false, true] {
        for from in [0, 5, 0xffff_fffd, u64::MAX - 2] {
            for d in 1..8 {
                let cmp = hpet_width(from.wrapping_add(d), narrow);
                assert_eq!(steps_to(cmp, from, narrow), d);
                for n in 0..10 {
                    let count = from.wrapping_add(n);
                    assert_eq!(hpet_passed(cmp, from, count, narrow), d <= n, "{from:#x} {d} {n}");
                    let at = hpet_deadline(100, 13, cmp, count, 0, narrow);
                    if n < d {
                        assert_eq!(at, 100 + (d - n) * 10 - 3);
                    }
                    assert!(at > 100);
                }
                assert!(!hpet_passed(from, from, from.wrapping_add(d), narrow), "a whole trip away");
            }
        }
    }
}

#[test]
fn a_periodic_comparator_skips_what_it_missed() {
    for narrow in [false, true] {
        for cmp in [0, 40, 0xffff_fff0, u64::MAX - 3] {
            for period in 1..9 {
                for late in 0..40 {
                    let count = hpet_width(cmp, narrow).wrapping_add(late);
                    let next = hpet_next(cmp, period, count, narrow);
                    let ahead = hpet_width(next.wrapping_sub(count), narrow);
                    assert!((1..=period).contains(&ahead), "{cmp:#x} {period} {late}");
                    assert_eq!((late + ahead) % period, 0, "a whole number of periods on");
                }
            }
        }
    }
    assert_eq!(hpet_next(7, 0, 9, false), 7);
    assert_eq!(hpet_next(7, 1 << 32, 9, true), 7, "no period in 32 bits");
}

#[test]
fn a_short_period_is_served_at_a_bounded_rate() {
    assert_eq!(hpet_deadline(50, 0, 1, 0, 1, false), 50 + MIN_PERIOD_NS);
    assert_eq!(hpet_deadline(50, 0, 1, 0, 0, false), 60, "a one-shot timer's is exact");
    assert_eq!(hpet_deadline(50, 0, 1, 0, MIN_PERIOD_NS / 10, false), 60);
    assert_eq!(pit_deadline(Pit::Rate, 1, 0, 0, 50, 50, PIT_HZ), Some(50 + MIN_PERIOD_NS));
    assert_eq!(pit_deadline(Pit::Once, 1, 0, 0, 50, 50, PIT_HZ), Some(50 + 839));
    assert_eq!(pit_deadline(Pit::Once, 1, 1, 0, 50, 50, PIT_HZ), None);
}

/// The 8254 as its data sheet draws it, one tick at a time.
#[test]
fn the_pit_counts_as_its_data_sheet_draws_it() {
    for r in [1u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0xffff, PIT_FULL] {
        let (mut rate, mut square, mut high, mut rises) = (r, r - r % 2, true, 0u64);
        for t in 0..(3 * r).min(70_000) {
            assert_eq!(pit_count(Pit::Once, r, t), r.wrapping_sub(t) as u16, "once {r} {t}");
            assert_eq!(pit_count(Pit::Rate, r, t), rate as u16, "rate {r} {t}");
            assert_eq!(pit_out(Pit::Rate, r, t), r == 1 || rate != 1, "rate {r} {t}");
            assert_eq!(pit_out(Pit::Once, r, t), t >= r);
            assert_eq!(pit_periods(Pit::Rate, r, t), rises);
            assert_eq!(pit_periods(Pit::Square, r, t), rises);
            if r > 1 {
                assert_eq!(pit_count(Pit::Square, r, t), square as u16, "square {r} {t}");
                assert_eq!(pit_out(Pit::Square, r, t), high, "square {r} {t}");
            }
            rate -= 1;
            if rate == 0 {
                rate = r;
                rises += 1;
            }
            // An odd count's high half has one tick more, at 0; its low half reloads from 2.
            if square == 0 || (square == 2 && (r % 2 == 0 || !high)) {
                high = !high;
                square = r - r % 2;
            } else {
                square -= 2;
            }
        }
    }
}
