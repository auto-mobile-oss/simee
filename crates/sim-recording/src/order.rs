//! Sorting by time. The standard library's stable sort is compiled anew for each type and each key, some 3.5 KB of
//! code a time, which the page that loads the web player pays for; this one is compiled once.

/// Sorts `items` by `key`; those of one key stay in the order they are in.
pub(crate) fn sort_by_key<T>(items: &mut [T], key: impl Fn(&T) -> (u64, u64)) {
    // A track's rows nearly always are in the order of their time.
    if items.is_sorted_by_key(&key) {
        return;
    }
    for (a, b) in swaps(items.iter().map(key).collect()) {
        items.swap(a, b);
    }
}

/// Which places to swap, one pair after the other, to have `keys` in order.
fn swaps(keys: Vec<(u64, u64)>) -> Vec<(usize, usize)> {
    // Of one key the earlier place comes first, so nothing is equal and the faster sort does.
    let mut from: Vec<_> = keys.into_iter().enumerate().map(|(i, key)| (key, i)).collect();
    from.sort_unstable();
    let mut out = Vec::new();
    for start in 0..from.len() {
        let mut at = start;
        // `from[at].1` is where the item for `at` is; a place that is done has itself.
        loop {
            let next = std::mem::replace(&mut from[at].1, at);
            if next == start {
                break;
            }
            out.push((at, next));
            at = next;
        }
    }
    out
}

/// A signed time as a key.
pub(crate) fn signed(t: i64) -> u64 {
    t.cast_unsigned() ^ (1 << 63)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_sorts_as_the_stable_sort_does() {
        let mut seed = 7u64;
        for len in (0..40).chain([500]) {
            for keys in [1, 3, 1_000] {
                let mut items: Vec<(i64, usize)> = (0..len)
                    .map(|i| {
                        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                        ((seed >> 33) as i64 % keys - keys / 2, i)
                    })
                    .collect();
                let mut want = items.clone();
                want.sort_by_key(|i| i.0);
                sort_by_key(&mut items, |i| (signed(i.0), 0));
                assert_eq!(items, want);
            }
        }
        assert!(signed(i64::MIN) < signed(-1) && signed(-1) < signed(0) && signed(0) < signed(i64::MAX));
    }
}
