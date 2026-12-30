#![allow(clippy::unwrap_used)]

use super::*;

#[test]
fn the_table_has_each_blocks_start_and_the_last_ones_end() {
    let words: Vec<u32> = table(&[10, 20]).as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
    assert_eq!(words, [12, 22, 42]);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn another_host_leaves_the_file_as_it_is() {
    let path = std::env::temp_dir().join(format!("simee-compress-none-{}", std::process::id()));
    let file = File::create(&path).unwrap();
    assert!(!supported(&std::env::temp_dir()));
    assert!(!write(&file, &[7; 100_000]).unwrap());
    assert_eq!(file.metadata().unwrap().len(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::os::macos::fs::MetadataExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::PathBuf;

    use super::super::*;

    struct Dir(PathBuf);

    impl Dir {
        /// `None` where the temporary folder's volume has no compression.
        fn new(tag: &str) -> Option<Dir> {
            let dir = std::env::temp_dir().join(format!("simee-compress-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let dir = Dir(dir);
            let yes = supported(&dir.0);
            assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0, "the trial leaves nothing");
            let kind = rustix::fs::fstatfs(File::open(&dir.0).unwrap()).unwrap().f_fstypename;
            let kind: String = kind.iter().take_while(|c| **c != 0).map(|c| char::from(c.cast_unsigned())).collect();
            assert_eq!(yes, ["apfs", "hfs"].contains(&&*kind), "a volume of kind {kind}");
            assert_eq!(volume_has(&dir.0.join("not/there")), yes);
            yes.then_some(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn text(len: usize) -> Vec<u8> {
        (0..).flat_map(|n: u32| format!("line {n} of a file\n").into_bytes()).take(len).collect()
    }

    /// Bytes no encoder makes smaller.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        };
        (0..len).map(|_| next()).collect()
    }

    fn compressed(path: &Path) -> (bool, u64) {
        let m = std::fs::metadata(path).unwrap();
        (m.st_flags() & 0x20 != 0, m.blocks() * 512)
    }

    #[test]
    fn a_file_of_any_length_reads_back_and_takes_less() {
        let Some(dir) = Dir::new("whole") else { return };
        for len in [4097, 9000, PACK_BLOCK - 1, PACK_BLOCK, PACK_BLOCK + 1, 5 * PACK_BLOCK + 17] {
            let (path, data) = (dir.0.join(len.to_string()), text(len));
            assert!(write(&File::create(&path).unwrap(), &data).unwrap(), "{len}");
            let (flag, disk) = compressed(&path);
            assert!(flag && disk < (len as u64).next_multiple_of(4096), "{len}: {disk} on disk");
            assert_eq!(std::fs::metadata(&path).unwrap().len(), len as u64);
            assert!(std::fs::read(&path).unwrap() == data, "{len}");
        }
    }

    #[test]
    fn what_compression_makes_no_smaller_stays_an_empty_plain_file() {
        let Some(dir) = Dir::new("noise") else { return };
        for (name, data) in
            [("none", vec![]), ("one", vec![1]), ("a block", text(4096)), ("short", noise(5000)), ("long", noise(3 * PACK_BLOCK))]
        {
            let path = dir.0.join(name);
            assert!(!write(&File::create(&path).unwrap(), &data).unwrap(), "{name}");
            assert!(!compressed(&path).0 && std::fs::metadata(&path).unwrap().len() == 0, "{name}");
        }
    }

    #[test]
    fn a_large_file_comes_in_parts_with_blocks_stored_as_they_are_among_them() {
        let Some(dir) = Dir::new("parts") else { return };
        let path = dir.0.join("large");
        let data = [text(3 * PACK_BLOCK), noise(2 * PACK_BLOCK), text(PACK_BLOCK), noise(100)].concat();
        let file = File::create(&path).unwrap();
        let mut fork = Fork::create(&path, data.len() as u64).unwrap();
        data.chunks(2 * PACK_BLOCK).for_each(|part| fork.push(&pack(part)).unwrap());
        fork.finish(&file).unwrap();
        assert!(compressed(&path).0);
        assert!(std::fs::read(&path).unwrap() == data);
        // One that lacks a part isn't passed off as whole.
        let path = dir.0.join("short");
        let file = File::create(&path).unwrap();
        let mut fork = Fork::create(&path, data.len() as u64).unwrap();
        fork.push(&pack(&data[..PACK_BLOCK])).unwrap();
        fork.finish(&file).unwrap_err();
        assert!(!compressed(&path).0);
    }
}
