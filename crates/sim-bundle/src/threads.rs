//! Work on a bundle's disks spread over threads: pieces of a file in any order, their results in
//! file order, and one BLAKE3 hash of the whole made from hashes of its pieces.
//!
//! BLAKE3 is a tree: the hash of a file is a merge of the hashes of its aligned power-of-two pieces,
//! each made knowing only the piece and where it starts. So the pieces can be hashed at once, and
//! the result is the one `blake3::hash` gives (the tests compare them at every shape of tree).
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use blake3::hazmat::{HasherExt, Mode, merge_subtrees_non_root, merge_subtrees_root};

use crate::{Error, Result, read_at};

/// The pieces [`hash_files`] reads.
const PIECE: u64 = 1 << 20;

/// `asked` threads, or with 0 one per CPU, at most 8.
pub(crate) fn count(asked: usize) -> usize {
    match asked {
        0 => std::thread::available_parallelism().map_or(4, |n| n.get()).min(8),
        n => n,
    }
}

/// `each(state, i)` for every `i` below `n`, on up to `threads` threads with a `state` each (none
/// is started for a single `i`), and the results by `i`. One thread's `i` only go up. The first
/// error ends the work and is returned.
pub(crate) fn map<S, T: Send>(
    n: usize,
    threads: usize,
    state: impl Fn() -> S + Sync,
    each: impl Fn(&mut S, usize) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    if threads.min(n) <= 1 {
        let mut s = state();
        return (0..n).map(|i| each(&mut s, i)).collect();
    }
    let (next, stop, failed) = (AtomicUsize::new(0), AtomicBool::new(false), Mutex::new(None));
    let work = || {
        let (mut s, mut done) = (state(), Vec::new());
        while !stop.load(Ordering::Relaxed) {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                break;
            }
            match each(&mut s, i) {
                Ok(t) => done.push((i, t)),
                Err(e) => {
                    stop.store(true, Ordering::Relaxed);
                    failed.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(e);
                }
            }
        }
        done
    };
    let mut all: Vec<(usize, T)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads.min(n)).map(|_| s.spawn(work)).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
    });
    if let Some(e) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    all.sort_unstable_by_key(|&(i, _)| i);
    Ok(all.into_iter().map(|(_, t)| t).collect())
}

/// One piece's part of a whole file's hash.
pub(crate) type Part = [u8; 32];

/// The part of `data`, which starts at `offset` in a file of `size` bytes cut into pieces of one
/// power-of-two length, 1 KiB or more (the last may be shorter).
pub(crate) fn part(data: &[u8], offset: u64, size: u64) -> Part {
    if data.len() as u64 == size {
        // The only piece is the root of its tree, which is hashed as such.
        return *blake3::hash(data).as_bytes();
    }
    blake3::Hasher::new().set_input_offset(offset).update(data).finalize_non_root()
}

/// The BLAKE3 of the file whose pieces' [`part`]s, in order, are `parts`, as the manifest writes it.
pub(crate) fn whole(parts: &[Part]) -> String {
    fn halves(parts: &[Part]) -> (&[Part], &[Part]) {
        // The left half is the largest power of two that leaves the right one something.
        parts.split_at(parts.len().next_power_of_two() / 2)
    }
    fn node(parts: &[Part]) -> Part {
        if let [one] = parts {
            return *one;
        }
        let (l, r) = halves(parts);
        merge_subtrees_non_root(&node(l), &node(r), Mode::Hash)
    }
    let hash = match parts {
        [] => blake3::hash(&[]),
        [one] => blake3::Hash::from_bytes(*one),
        _ => {
            let (l, r) = halves(parts);
            merge_subtrees_root(&node(l), &node(r), Mode::Hash)
        }
    };
    hash.to_hex().to_string()
}

/// What one thread keeps from piece to piece: the file it last read, until it goes on to another.
pub(crate) struct Kept<F>(Option<(usize, F)>);

impl<F> Default for Kept<F> {
    fn default() -> Kept<F> {
        Kept(None)
    }
}

impl<F> Kept<F> {
    /// File `i`: the one kept, or the one `open` gives (the one kept is closed first).
    pub(crate) fn get(&mut self, i: usize, open: impl FnOnce() -> Result<F>) -> Result<&F> {
        let kept = match self.0.take().filter(|(at, _)| *at == i) {
            Some(kept) => kept,
            None => (i, open()?),
        };
        Ok(&self.0.insert(kept).1)
    }
}

/// [`map`] over the `piece`-long pieces of files of `sizes` bytes, `each(state, file, offset)`: the
/// results by file, then by piece. Small files share the threads as the pieces of a large one do.
pub(crate) fn pieces<S, T: Send>(
    sizes: &[u64],
    piece: u64,
    threads: usize,
    state: impl Fn() -> S + Sync,
    each: impl Fn(&mut S, usize, u64) -> Result<T> + Sync,
) -> Result<Vec<Vec<T>>> {
    let all: Vec<(usize, u64)> =
        sizes.iter().enumerate().flat_map(|(file, size)| (0..size.div_ceil(piece)).map(move |i| (file, i * piece))).collect();
    let mut done = map(all.len(), threads, state, |s, i| each(s, all[i].0, all[i].1))?.into_iter();
    Ok(sizes.iter().map(|size| done.by_ref().take(size.div_ceil(piece) as usize).collect()).collect())
}

/// The BLAKE3 of each file of `sizes` bytes, read on up to `threads` threads. `open` gives a file
/// and its path (for errors), and each thread has at most one open.
pub(crate) fn hash_files(sizes: &[u64], threads: usize, open: impl Fn(usize) -> Result<(PathBuf, fs::File)> + Sync) -> Result<Vec<String>> {
    let most = sizes.iter().copied().max().unwrap_or(0).min(PIECE) as usize;
    let parts = pieces(
        sizes,
        PIECE,
        threads,
        || (Kept::default(), vec![0u8; most]),
        |(kept, buf), file, offset| {
            let (path, f) = kept.get(file, || open(file))?;
            let want = (sizes[file] - offset).min(PIECE) as usize;
            if read_at(f, path, &mut buf[..want], offset)? != want {
                return Err(Error::Changed(path.display().to_string()));
            }
            Ok(part(&buf[..want], offset, sizes[file]))
        },
    )?;
    Ok(parts.iter().map(|p| whole(p)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_hashed_in_pieces_has_blake3s_hash() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8 ^ (i >> 9) as u8).collect();
        for piece in [1024, 4096] {
            // Every count of pieces up to 17, whole and with a short last one.
            for n in 0..=16 {
                for more in [0, 1, 1023, piece - 1] {
                    let data = &data[..n * piece + more];
                    let parts: Vec<Part> =
                        data.chunks(piece).enumerate().map(|(i, d)| part(d, (i * piece) as u64, data.len() as u64)).collect();
                    assert_eq!(whole(&parts), blake3::hash(data).to_hex().as_str(), "{} bytes in {piece}", data.len());
                }
            }
        }
    }

    #[test]
    fn results_come_in_order_and_an_error_ends_the_work() {
        for threads in [1, 2, 8] {
            let got = map(
                100,
                threads,
                || None,
                |last, i| {
                    assert!(last.is_none_or(|l| i > l), "one thread's indexes go up");
                    *last = Some(i);
                    Ok(i * 2)
                },
            );
            assert_eq!(got.expect("ok"), (0..100).map(|i| i * 2).collect::<Vec<_>>());
            let ran = AtomicUsize::new(0);
            let e = map(
                10_000_000,
                threads,
                || (),
                |(), i| {
                    ran.fetch_add(1, Ordering::Relaxed);
                    if i == 3 { Err(Error::Changed("x".into())) } else { Ok(()) }
                },
            );
            assert!(matches!(e, Err(Error::Changed(_))));
            assert!(ran.into_inner() < 10_000_000, "the rest is left undone");
        }
        assert!(map(0, 8, || (), |(), _| Ok(())).expect("none").is_empty());
    }
}
