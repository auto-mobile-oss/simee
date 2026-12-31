//! A file a parameter names, read with a size limit.

/// The most bytes a route file may hold.
const MAX_FILE: u64 = 16 << 20;

/// A route file, at most [`MAX_FILE`] bytes.
pub fn read_file(path: &str, key: &str) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("`{key}` {path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("`{key}` {path} isn't a regular file"));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("`{key}` {path} is {} bytes, over the {MAX_FILE} a file here may hold", meta.len()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("`{key}` {path}: {e}"))
}
