//! The web export's file half: where the `automobile:prototype/<id>/web` page is written and
//! what is returned, ported from AutoMobile's `src/server/prototypeWebExport.ts` at commit
//! `1ccbc7d9eec2321e69a1ccf9269ce9f3fb703b76` (kaeawc/auto-mobile, `main` on 2026-12-13).
//!
//! The page itself (AutoMobile's `features/prototype/web/*` renderer and its generated page
//! bundle) is not ported yet: the caller hands in the page a resource read returned as a
//! [`WebPage`], and the file holds exactly those bytes. The compose, swiftui and embed formats
//! follow separately.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use crate::bundle::sha256_hex;

/// What an existing path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    File,
    Directory,
    Other,
}

/// A failed write: the OS error code name (`EACCES`, `EEXIST`, ...) when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteError {
    pub code: Option<String>,
    pub message: String,
}

/// Where the export writes; injected so tests never touch the real filesystem.
pub trait WebExportFiles {
    /// Directory used when no `output_path` is given.
    fn default_dir(&self) -> PathBuf;
    fn kind(&self, path: &Path) -> Option<PathKind>;
    fn read(&self, path: &Path) -> Result<Vec<u8>, WriteError>;
    /// Creates parent directories; `exclusive` fails with code `EEXIST` when the file exists.
    fn write(&self, path: &Path, bytes: &[u8], exclusive: bool) -> Result<(), WriteError>;
}

/// The web resource a read returned: its HTML and metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebPage {
    pub html: String,
    pub frame: String,
    pub revision: u64,
    pub variants: Vec<String>,
    pub renderer_version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebExportInput {
    /// The prototype id; names the file unless `variant` does.
    pub id: String,
    pub variant: Option<String>,
    /// Absolute `.html` file path, or a directory (existing, or ending in a separator).
    pub output_path: Option<String>,
    pub overwrite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebExportResult {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: usize,
    pub frame: String,
    pub revision: u64,
    pub variants: Vec<String>,
    pub renderer_version: String,
}

/// An actionable refusal: the text says what to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportError(pub String);

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExportError {}

/// A spec id is free text: keep only filename-safe characters so it can never leave the directory.
#[must_use]
pub fn file_stem(spec_id: &str) -> String {
    let mut safe = String::new();
    let mut in_run = false;
    for c in spec_id.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            safe.push(c);
            in_run = false;
        } else if !in_run {
            safe.push('-');
            in_run = true;
        }
    }
    let trimmed: String = safe.trim_matches('-').chars().take(48).collect();
    if trimmed.is_empty() { "prototype".to_owned() } else { trimmed }
}

fn default_file_name(input: &WebExportInput, page: &WebPage, sha256: &str) -> String {
    let stem = file_stem(input.variant.as_deref().unwrap_or(&input.id));
    // The frame is free text to this module: it must not carry a path out of the directory.
    let frame = file_stem(&page.frame);
    format!("{stem}-{frame}-r{}-{}.html", page.revision, &sha256[..12])
}

fn target_path(input: &WebExportInput, files: &dyn WebExportFiles, file_name: &str) -> Result<PathBuf, ExportError> {
    let Some(output) = input.output_path.as_deref() else {
        return Ok(files.default_dir().join(file_name));
    };
    let path = Path::new(output);
    if !path.is_absolute() {
        return Err(ExportError(format!(
            "outputPath \"{output}\" is not absolute: give an absolute file or directory path, or omit outputPath to write under {}.",
            files.default_dir().display()
        )));
    }
    let kind = files.kind(path);
    if kind == Some(PathKind::Directory) || output.ends_with(['/', '\\']) {
        return Ok(path.join(file_name));
    }
    if kind == Some(PathKind::Other) {
        return Err(ExportError(format!(
            "outputPath \"{output}\" exists and is not a regular file or directory; choose another outputPath."
        )));
    }
    let is_html = path.extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("html"));
    if !is_html {
        return Err(ExportError(format!(
            "outputPath \"{output}\" is neither an .html file nor a directory: end a file path in .html, or end a directory path in \"{MAIN_SEPARATOR}\" (or name an existing directory) to write {file_name} there."
        )));
    }
    Ok(path.to_path_buf())
}

fn refused_overwrite(path: &Path) -> ExportError {
    ExportError(format!(
        "{} already exists with different content; pass overwrite: true to replace it, or choose another outputPath. Nothing was written.",
        path.display()
    ))
}

const UNWRITABLE_CODES: [&str; 6] = ["EACCES", "EPERM", "EROFS", "ENOENT", "ENOTDIR", "EISDIR"];

fn write_error(error: &WriteError, path: &Path) -> ExportError {
    if error.code.as_deref() == Some("EEXIST") {
        return refused_overwrite(path);
    }
    let reason = match error.code.as_deref() {
        Some(code) if UNWRITABLE_CODES.contains(&code) => format!(" ({code})"),
        _ => String::new(),
    };
    ExportError(format!(
        "Cannot write the prototype web page to {}{reason}: {}. Choose a writable outputPath, or omit it to write under the simee data directory.",
        path.display(),
        error.message
    ))
}

/// Writes the page unless an unrelated file is in the way; the same bytes already there are kept.
fn write_page(files: &dyn WebExportFiles, path: &Path, bytes: &[u8], overwrite: bool) -> Result<(), ExportError> {
    if files.kind(path) == Some(PathKind::File) && !overwrite {
        return match files.read(path) {
            Ok(existing) if existing == bytes => Ok(()),
            Ok(_) => Err(refused_overwrite(path)),
            Err(error) => Err(ExportError(format!(
                "Cannot read {} to compare it with the page: {}. Pass overwrite: true to replace it, or choose another outputPath. Nothing was written.",
                path.display(),
                error.message
            ))),
        };
    }
    files.write(path, bytes, !overwrite).map_err(|error| write_error(&error, path))
}

/// Writes `page` to the file `input` names and describes it.
///
/// # Errors
/// An [`ExportError`] when `output_path` is relative, not an `.html` file or directory, would
/// replace a different file without `overwrite`, or cannot be written.
pub fn export_web(input: &WebExportInput, page: &WebPage, files: &dyn WebExportFiles) -> Result<WebExportResult, ExportError> {
    let bytes = page.html.as_bytes();
    let sha256 = sha256_hex(bytes);
    let path = target_path(input, files, &default_file_name(input, page, &sha256))?;
    write_page(files, &path, bytes, input.overwrite)?;
    Ok(WebExportResult {
        path,
        sha256,
        bytes: bytes.len(),
        frame: page.frame.clone(),
        revision: page.revision,
        variants: page.variants.clone(),
        renderer_version: page.renderer_version.clone(),
    })
}

#[cfg(test)]
mod tests;
