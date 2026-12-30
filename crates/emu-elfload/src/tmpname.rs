//! The names `tmpnam` gives: a file in the app's temporary folder (`TMPDIR`, which Android sets to its cache folder, or
//! `/data/local/tmp`), `tmp.` and ten letters or digits. The host's `tmpnam` says `/tmp`. The choice of a name that no
//! file has is the host module's; the shape of the name, its limit and its letters are the same on both hosts.

/// `L_TMPNAM`: the size of the buffer that a caller of `tmpnam` gives, and of the one `tmpnam` keeps for a null argument.
pub const LENGTH: usize = 1024;
/// The folder of a phone with no `TMPDIR`.
pub const FOLDER: &[u8] = b"/data/local/tmp";
const SUFFIX: &[u8] = b"/tmp.XXXXXXXXXX";
const LETTERS: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The name for a folder, ending in ten `X` and a NUL: `None` when it doesn't fit `LENGTH` bytes.
pub fn template(folder: Option<&[u8]>) -> Option<Vec<u8>> {
    let folder = folder.filter(|f| !f.is_empty()).unwrap_or(FOLDER);
    let mut name = [folder.strip_suffix(b"/").unwrap_or(folder), SUFFIX, b"\0"].concat();
    if name.len() > LENGTH {
        return None;
    }
    name.shrink_to_fit();
    Some(name)
}

/// The ten letters of a template, made from a number: the same number gives the same name.
pub fn fill(template: &mut [u8], mut seed: u64) {
    let Some(end) = template.len().checked_sub(1) else { return };
    for place in template[..end].iter_mut().rev().take(10) {
        // splitmix64
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        *place = LETTERS[((z ^ (z >> 31)) % 62) as usize];
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_the_folder_tmp_and_ten_letters() {
        let mut name = template(Some(b"/data/user/0/app/cache")).unwrap();
        assert_eq!(name, b"/data/user/0/app/cache/tmp.XXXXXXXXXX\0");
        fill(&mut name, 7);
        let text = std::str::from_utf8(&name[..name.len() - 1]).unwrap();
        let letters = text.strip_prefix("/data/user/0/app/cache/tmp.").unwrap();
        assert!(letters.len() == 10 && letters.bytes().all(|b| b.is_ascii_alphanumeric()), "{text}");
        assert_eq!(name.last(), Some(&0));
        let mut other = template(Some(b"/data/user/0/app/cache")).unwrap();
        fill(&mut other, 8);
        assert_ne!(name, other);
    }

    #[test]
    fn no_folder_is_the_phones_and_a_slash_is_not_doubled() {
        assert_eq!(template(None).unwrap(), b"/data/local/tmp/tmp.XXXXXXXXXX\0");
        assert_eq!(template(Some(b"")).unwrap(), b"/data/local/tmp/tmp.XXXXXXXXXX\0");
        assert_eq!(template(Some(b"/cache/")).unwrap(), b"/cache/tmp.XXXXXXXXXX\0");
    }

    #[test]
    fn a_name_longer_than_the_buffer_is_none() {
        let fits = vec![b'a'; LENGTH - SUFFIX.len() - 1];
        assert_eq!(template(Some(&fits)).unwrap().len(), LENGTH);
        assert!(template(Some(&[fits.as_slice(), b"a"].concat())).is_none());
    }
}
