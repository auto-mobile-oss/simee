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
/// How many earlier places with the same four bytes are tried for each byte.
const TRIES: usize = 4096;
/// The longest match taken: a long run is several, which costs next to nothing and keeps the time linear.
const MAX_MATCH: usize = 1024;

/// How many bytes a length of `n` takes past its 4 bits in the token.
fn more(n: usize) -> usize {
    if n < 15 { 0 } else { (n - 15) / 255 + 1 }
}

/// The longest match for the bytes at `at`, that ends by `end`: its length and how far back it is.
fn longest(data: &[u8], at: usize, end: usize, places: &[usize]) -> Option<(usize, usize)> {
    let mut best = None;
    let end = end.min(at + MAX_MATCH);
    let first = places.partition_point(|&p| p + MAX_OFFSET < at);
    let before = places.partition_point(|&p| p < at);
    for &from in places[first..before].iter().rev().take(TRIES) {
        let n = data[at..end].iter().zip(&data[from..]).take_while(|(a, b)| a == b).count();
        if n >= MIN_MATCH && best.is_none_or(|(len, _)| n > len) {
            best = Some((n, at - from));
        }
        if n == end - at {
            break;
        }
    }
    best
}

/// `data` as an LZ4 block that decodes to exactly it.
pub(super) fn smallest(data: &[u8]) -> Vec<u8> {
    let len = data.len();
    let mut places: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for (i, four) in data.windows(MIN_MATCH).enumerate() {
        places.entry(four).or_default().push(i);
    }
    let matches_end = len.saturating_sub(LAST_LITERALS);
    // From the end: the fewest bytes for what follows `i`, how many literals that starts with, and the match at `i`, if one is taken.
    let mut cost = vec![0usize; len + 1];
    let mut literals = vec![0usize; len + 1];
    let mut taken: Vec<Option<(usize, usize)>> = vec![None; len + 1];
    // The last token, which has literals only.
    cost[len] = 1;
    for i in (0..len).rev() {
        let run = literals[i + 1] + 1;
        cost[i] = cost[i + 1] + 1 + more(run) - more(run - 1);
        literals[i] = run;
        if i + NO_MATCH_IN_LAST > len {
            continue;
        }
        let Some((longest, back)) = places.get(&data[i..i + MIN_MATCH]).and_then(|p| longest(data, i, matches_end, p)) else { continue };
        for n in MIN_MATCH..=longest {
            // The token, the offset, and the length past the token.
            let c = 3 + more(n - MIN_MATCH) + cost[i + n];
            if c < cost[i] {
                cost[i] = c;
                literals[i] = 0;
                taken[i] = Some((n, back));
            }
        }
    }
    let mut out = Vec::with_capacity(cost.first().copied().unwrap_or(1));
    let put = |out: &mut Vec<u8>, n: usize| {
        if n >= 15 {
            out.extend(std::iter::repeat_n(255, (n - 15) / 255));
            out.push(((n - 15) % 255) as u8);
        }
    };
    let mut i = 0;
    loop {
        let run = literals[i];
        let found = taken[i + run].filter(|_| i + run < len);
        let extra = found.map_or(0, |(n, _)| n - MIN_MATCH);
        out.push((run.min(15) << 4 | extra.min(15)) as u8);
        put(&mut out, run);
        out.extend_from_slice(&data[i..i + run]);
        i += run;
        let Some((n, back)) = found else { return out };
        out.extend_from_slice(&(back as u16).to_le_bytes());
        put(&mut out, extra);
        i += n;
    }
}

#[cfg(test)]
mod tests {
    use super::super::zdata::lz4_block;
    use super::*;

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
        for len in (0..80).chain([254, 255, 269, 270, 271, 4096, 20_000, 70_000]) {
            for data in [sample(len, 7 + len as u64), vec![0; len], (0..len).map(|i| (i * 7 + i / 256) as u8).collect()] {
                let block = smallest(&data);
                assert_eq!(lz4_block(&block, len).expect("decodes"), data, "{len}");
                assert_ne!(block.first(), (len > 0).then_some(&0), "a block starts where the zeros before it end");
            }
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
