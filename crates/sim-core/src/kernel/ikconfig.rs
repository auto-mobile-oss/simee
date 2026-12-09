//! The kernel's embedded config (`CONFIG_IKCONFIG`): a gzip stream between `IKCFG_ST` and
//! `IKCFG_ED`, which is what `/proc/config.gz` serves.

use std::collections::BTreeMap;
use std::io::Read;

use super::find_bytes;

/// The most config text read; a real one is about 200 KB.
const MAX_TEXT: u64 = 8 << 20;

/// A kernel config: `CONFIG_X=y`, `CONFIG_X=39`, `CONFIG_X="s"`, and `# CONFIG_X is not set`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    values: BTreeMap<String, String>,
}

impl Config {
    /// Parses config text. A `# CONFIG_X is not set` line is kept as the value `n`; a quoted value
    /// loses its quotes.
    pub fn parse(text: &str) -> Config {
        let mut values = BTreeMap::new();
        for line in text.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("# CONFIG_") {
                if let Some(name) = rest.strip_suffix(" is not set") {
                    values.insert(name.to_owned(), "n".to_owned());
                }
            } else if let Some((key, value)) = line.strip_prefix("CONFIG_").and_then(|l| l.split_once('=')) {
                values.insert(key.to_owned(), value.trim_matches('"').to_owned());
            }
        }
        Config { values }
    }

    /// The value of `CONFIG_<name>` (pass `name` without the prefix).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// `y` or `m`.
    pub fn is_set(&self, name: &str) -> bool {
        matches!(self.get(name), Some("y" | "m"))
    }

    pub fn number(&self, name: &str) -> Option<u64> {
        self.get(name)?.parse().ok()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// The gzip bytes of the embedded config, between the markers.
pub fn locate(image: &[u8]) -> Option<&[u8]> {
    let start = find_bytes(image, b"IKCFG_ST", 0)? + 8;
    let end = find_bytes(image, b"IKCFG_ED", start)?;
    Some(&image[start..end])
}

/// The embedded config of `image`: `None` when it has none (`CONFIG_IKCONFIG` off), an error when
/// the stream is damaged.
pub fn from_image(image: &[u8]) -> Result<Option<Config>, String> {
    let Some(gz) = locate(image) else { return Ok(None) };
    let mut text = String::new();
    flate2::read::GzDecoder::new(gz).take(MAX_TEXT).read_to_string(&mut text).map_err(|e| format!("embedded config: {e}"))?;
    Ok(Some(Config::parse(&text)))
}

#[cfg(test)]
pub(crate) mod testing {
    #![allow(clippy::unwrap_used)]
    use std::io::Write;

    /// `image` bytes holding `text` as an embedded config, with junk around it.
    pub fn embed(text: &str) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(text.as_bytes()).unwrap();
        let mut out = b"junk IKCFG_ST".to_vec();
        out.extend(gz.finish().unwrap());
        out.extend(b"IKCFG_ED more junk");
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::embed;
    use super::*;

    const TEXT: &str = "# Automatically generated\nCONFIG_ARM64_VA_BITS=39\nCONFIG_ARM64_4K_PAGES=y\n\
        # CONFIG_ARM64_64K_PAGES is not set\nCONFIG_DEFAULT_HOSTNAME=\"(none)\"\nCONFIG_DEBUG_INFO_BTF=y\n";

    #[test]
    fn reads_values_flags_and_numbers() {
        let c = from_image(&embed(TEXT)).unwrap().unwrap();
        assert_eq!(c.number("ARM64_VA_BITS"), Some(39));
        assert!(c.is_set("ARM64_4K_PAGES"));
        assert!(!c.is_set("ARM64_64K_PAGES"));
        assert_eq!(c.get("ARM64_64K_PAGES"), Some("n"));
        assert_eq!(c.get("DEFAULT_HOSTNAME"), Some("(none)"));
        assert_eq!(c.get("MISSING"), None);
        assert_eq!(c.len(), 5);
    }

    #[test]
    fn no_markers_is_none_and_a_damaged_stream_is_an_error() {
        assert_eq!(from_image(b"nothing here").unwrap(), None);
        let mut bad = embed(TEXT);
        let at = find_bytes(&bad, b"IKCFG_ST", 0).unwrap() + 8;
        bad[at] = 0; // not a gzip magic
        assert!(from_image(&bad).unwrap_err().starts_with("embedded config"));
        // Start marker without the end one.
        assert_eq!(from_image(b"IKCFG_ST abc").unwrap(), None);
    }
}
