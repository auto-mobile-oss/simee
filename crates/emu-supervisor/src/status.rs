//! What `/proc/<pid>/status` and `/proc/<pid>/gid_map` say of a caller.

/// The process the thread belongs to, as the reader's pid namespace numbers it.
pub fn process(status: &str) -> Option<i32> {
    field(status, "Tgid:")?.parse().ok()
}

/// The thread's id as its own pid namespace numbers it, which is what it knows itself by.
pub fn own_id(status: &str) -> Option<i32> {
    field(status, "NSpid:")?.split_whitespace().last()?.parse().ok()
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status.lines().find_map(|l| l.strip_prefix(name)).map(str::trim)
}

/// The highest id a map has from 0 up without a gap.
pub fn last_id(map: &str) -> Option<u64> {
    let mut ranges: Vec<(u64, u64)> = map
        .lines()
        .filter_map(|l| {
            let mut n = l.split_whitespace().map(|w| w.parse::<u64>().ok());
            let (first, _, count) = (n.next()??, n.next()??, n.next()??);
            Some((first, first.checked_add(count)?))
        })
        .collect();
    ranges.sort_unstable();
    let end = ranges.iter().fold(0, |end, (first, past)| if *first <= end { end.max(*past) } else { end });
    end.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_in_a_container_has_two_numbers() {
        let s = "Name:\tRenderThread\nTgid:\t70012\nPid:\t70031\nPPid:\t69000\nNSpid:\t70031\t965\n";
        assert_eq!((process(s), own_id(s)), (Some(70012), Some(965)));
        assert_eq!((process("Name: x\n"), own_id("NSpid:\n")), (None, None));
    }

    #[test]
    fn the_ids_a_container_has() {
        assert_eq!(last_id("         0     165536      65536\n"), Some(65535));
        assert_eq!(last_id("1 165537 65535\n0 1000 1\n"), Some(65535));
        assert_eq!(last_id("0 1000 1\n100 200 10\n"), Some(0));
        assert_eq!((last_id(""), last_id("5 5 5\n"), last_id("junk\n")), (None, None, None));
    }
}
