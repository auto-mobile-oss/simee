//! An LZ4 block as small as the format allows, so that a cluster of a compressed EROFS file with a few bytes changed still
//! fits where it was (#5968). `mkfs.erofs` fills a cluster with as much of the file as its own encoder gets into it, and that
//! encoder looks for matches fast rather than for the best ones, which leaves room for a change.

use std::collections::HashMap;

/// The shortest match, and how far back one may start.
const MIN_MATCH: usize = 4;
const MAX_OFFSET: usize = 0xFFFF;
/// The block's last bytes are literals, and no match starts in its last ones.
const LAST_LITERALS: usize = 5;
const NO_MATCH_IN_LAST: usize = 12;
/// A match this long is taken as it is found, without looking for a longer one.
const LONG: usize = 1024;

/// How many bytes a length of `n` takes past its 4 bits in the token.
fn more(n: usize) -> usize {
    if n < 15 { 0 } else { (n - 15) / 255 + 1 }
}

/// For each place in `data` the longest match that starts there and ends by `end`: its length, 0 for none, and how far back it is.
fn matches(data: &[u8], end: usize) -> Vec<(usize, usize)> {
    let mut places: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for (i, four) in data.windows(MIN_MATCH).enumerate() {
        places.entry(four).or_default().push(i);
    }
    let mut out = vec![(0, 0); data.len() + 1];
    for at in (0..(data.len() + 1).saturating_sub(NO_MATCH_IN_LAST)).rev() {
        // The next place's match, one longer, or none.
        let (len, back) = out[at + 1];
        let mut best = if len > 0 && at >= back && data[at] == data[at - back] { (len + 1, back) } else { (0, 0) };
        let places = &places[&data[at..at + MIN_MATCH]];
        for &from in places[..places.partition_point(|&p| p < at)].iter().rev() {
            if best.0 >= LONG || at + best.0 >= end || at - from > MAX_OFFSET {
                break;
            }
            // One that isn't longer is most often seen by the byte that would make it so.
            if data[from + best.0] == data[at + best.0] {
                let n = data[at..end].iter().zip(&data[from..]).take_while(|(a, b)| a == b).count();
                if n >= MIN_MATCH && n > best.0 {
                    best = (n, at - from);
                }
            }
        }
        out[at] = best;
    }
    out
}

/// `data` as an LZ4 block that decodes to exactly it.
pub(super) fn smallest(data: &[u8]) -> Vec<u8> {
    let len = data.len();
    let matches = matches(data, len.saturating_sub(LAST_LITERALS));
    // From the end, for a sequence that starts at `i`: the fewest bytes from there on, its token included, and where its match starts
    // (`len` for the last one, which has literals only).
    let mut cost = vec![1usize; len + 1];
    let mut until = vec![len; len + 1];
    // For a match at `i`: its length, and `i` plus the fewest bytes past the token and the literals; then the least of those from `i` on.
    let mut taken = vec![(0usize, usize::MAX); len + 1];
    let mut least = vec![len; len + 1];
    taken[len].1 = len;
    for i in (0..len).rev() {
        let longest = matches[i].0;
        for n in (MIN_MATCH..=longest).filter(|n| *n <= LONG || n + 2 * 255 > longest) {
            let c = i + 2 + more(n - MIN_MATCH) + cost[i + n];
            if c < taken[i].1 {
                taken[i] = (n, c);
            }
        }
        least[i] = least[i + 1].min(taken[i].1);
        cost[i] = usize::MAX;
        for at in i..=len {
            let run = more(at - i);
            // No later match can make up for its longer run of literals.
            if 1 + run + least[at] - i >= cost[i] {
                break;
            }
            if taken[at].1 != usize::MAX && 1 + run + taken[at].1 - i < cost[i] {
                (cost[i], until[i]) = (1 + run + taken[at].1 - i, at);
            }
        }
    }
    let mut out = Vec::with_capacity(cost[0]);
    let put = |out: &mut Vec<u8>, n: usize| {
        if n >= 15 {
            out.extend(std::iter::repeat_n(255, (n - 15) / 255));
            out.push(((n - 15) % 255) as u8);
        }
    };
    let mut i = 0;
    loop {
        let at = until[i];
        let n = taken[at].0;
        out.push((((at - i).min(15) << 4) | n.saturating_sub(MIN_MATCH).min(15)) as u8);
        put(&mut out, at - i);
        out.extend_from_slice(&data[i..at]);
        if at == len {
            return out;
        }
        out.extend_from_slice(&(matches[at].1 as u16).to_le_bytes());
        put(&mut out, n - MIN_MATCH);
        i = at + n;
    }
}

#[cfg(test)]
mod tests {
    use super::super::zdata::lz4_block;
    use super::*;

    /// The fewest bytes any block for `data` takes, by trying them all.
    fn fewest(data: &[u8], from: usize) -> usize {
        let len = data.len();
        let mut best = 1 + more(len - from) + len - from;
        for at in from..(len + 1).saturating_sub(NO_MATCH_IN_LAST) {
            for back in 1..=at {
                let n = (at..len - LAST_LITERALS).take_while(|&k| data[k] == data[k - back]).count();
                for n in MIN_MATCH..=n {
                    best = best.min(1 + more(at - from) + at - from + 2 + more(n - MIN_MATCH) + fewest(data, at + n));
                }
            }
        }
        best
    }

    #[test]
    fn no_block_is_smaller() {
        let mut x = 5u32;
        for _ in 0..60 {
            // Three letters: many matches that overlap.
            let data: Vec<u8> = std::iter::repeat_with(|| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                b'a' + (x >> 24) as u8 % 3
            })
            .take(24)
            .collect();
            assert_eq!(smallest(&data).len(), fewest(&data, 0), "{data:?}");
        }
    }

    /// Text-like data: words from a small set, some noise, runs.
    fn sample(len: usize, mut x: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 300);
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match x % 8 {
                0 => out.extend(x.to_le_bytes()),
                1 => out.extend(std::iter::repeat_n(x as u8, (x >> 8) as usize % 300)),
                n => out.extend_from_slice(&b"mov call test jump ret push pop lea nop xor add sub"[n as usize * 5..][..n as usize + 4]),
            }
        }
        out.truncate(len);
        out
    }

    #[test]
    fn a_block_decodes_to_what_it_was_made_from() {
        for len in (0..80).chain([254, 255, 269, 270, 271, 4096]) {
            for data in [sample(len, 7 + len as u64), vec![0; len], (0..len).map(|i| (i * 7 + i / 256) as u8).collect()] {
                let block = smallest(&data);
                assert_eq!(lz4_block(&block, len).expect("decodes"), data, "{len}");
                assert_ne!(block.first(), (len > 0).then_some(&0), "a block starts where the zeros before it end");
            }
        }
    }

    #[test]
    fn a_match_is_never_too_far_back() {
        // The start again, past the reach of an offset and just within it.
        for (gap, again) in [(MAX_OFFSET + 1, false), (MAX_OFFSET, true)] {
            let mut data: Vec<u8> = (0..gap as u32).map(|i| (i / 256) as u8 ^ (i % 256) as u8).collect();
            data[..8].copy_from_slice(b"\xFEstart\xFE\xFD");
            data.extend_from_within(..8);
            data.extend([0; 12]);
            let block = smallest(&data);
            assert_eq!(lz4_block(&block, data.len()).expect("decodes"), data);
            assert_eq!(block.windows(8).filter(|w| *w == b"\xFEstart\xFE\xFD").count(), if again { 1 } else { 2 });
        }
    }

    #[test]
    fn a_block_ends_as_the_format_asks() {
        // A run could be one match to the last byte: the last five bytes are literals.
        let block = smallest(&[b'a'; 64]);
        assert_eq!(block, [0x1F, b'a', 1, 0, 64 - 1 - 5 - 4 - 15, 0x50, b'a', b'a', b'a', b'a', b'a']);
        // Twelve bytes from the end is the last place for a match.
        assert_eq!(smallest(&[b'a'; 12]).len(), 13);
        assert!(smallest(&[b'a'; 13]).len() < 13);
    }
}
