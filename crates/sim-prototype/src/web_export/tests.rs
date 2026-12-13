//! Golden tests ported from AutoMobile's `test/server/prototypeWebExport.test.ts` (the file
//! half; its resource-read cases need the page renderer) at the commit named in the module doc.

#[cfg(unix)]
mod with_files {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};

    use super::super::*;

    struct FakeFiles {
        written: RefCell<HashMap<PathBuf, Vec<u8>>>,
        directories: HashSet<PathBuf>,
        unwritable: HashSet<PathBuf>,
        unreadable: bool,
        writes: Cell<usize>,
    }

    impl FakeFiles {
        fn new() -> Self {
            Self {
                written: RefCell::default(),
                directories: HashSet::from([PathBuf::from("/out")]),
                unwritable: HashSet::new(),
                unreadable: false,
                writes: Cell::new(0),
            }
        }
    }

    impl WebExportFiles for FakeFiles {
        fn default_dir(&self) -> PathBuf {
            PathBuf::from("/data/prototype-web")
        }
        fn kind(&self, path: &Path) -> Option<PathKind> {
            if self.directories.contains(path) {
                Some(PathKind::Directory)
            } else {
                self.written.borrow().contains_key(path).then_some(PathKind::File)
            }
        }
        fn read(&self, path: &Path) -> Result<Vec<u8>, WriteError> {
            if self.unreadable {
                return Err(WriteError { code: Some("EACCES".into()), message: "permission denied".into() });
            }
            Ok(self.written.borrow()[path].clone())
        }
        fn write(&self, path: &Path, bytes: &[u8], exclusive: bool) -> Result<(), WriteError> {
            if self.unwritable.contains(path) {
                return Err(WriteError {
                    code: Some("EACCES".into()),
                    message: format!("EACCES: permission denied, open '{}'", path.display()),
                });
            }
            if exclusive && self.written.borrow().contains_key(path) {
                return Err(WriteError { code: Some("EEXIST".into()), message: "EEXIST".into() });
            }
            self.writes.set(self.writes.get() + 1);
            self.written.borrow_mut().insert(path.to_path_buf(), bytes.to_vec());
            Ok(())
        }
    }

    fn page() -> WebPage {
        WebPage {
            html: "<html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">second</html>".into(),
            frame: "pixel-9".into(),
            revision: 2,
            variants: vec!["checkout".into()],
            renderer_version: "9.9.9".into(),
        }
    }

    fn input(output: Option<&str>) -> WebExportInput {
        WebExportInput { id: "checkout".into(), output_path: output.map(str::to_owned), ..WebExportInput::default() }
    }

    fn err(result: Result<WebExportResult, ExportError>) -> String {
        result.expect_err("refused").0
    }

    #[test]
    fn writes_exactly_the_page_bytes_and_describes_them() {
        let files = FakeFiles::new();
        let result = export_web(&input(Some("/out/r2.html")), &page(), &files).expect("ok");
        let written = files.written.borrow()[&result.path].clone();
        assert_eq!(written, page().html.as_bytes());
        assert_eq!(result.sha256, sha256_hex(&written));
        assert_eq!(result.bytes, written.len());
        assert_eq!((result.frame.as_str(), result.revision, result.renderer_version.as_str()), ("pixel-9", 2, "9.9.9"));
        assert_eq!(result.variants, ["checkout"]);
    }

    #[test]
    fn defaults_to_a_content_addressed_name_in_the_data_directory_or_inside_a_directory() {
        let files = FakeFiles::new();
        let by_default = export_web(&input(None), &page(), &files).expect("ok");
        let name = format!("checkout-pixel-9-r2-{}.html", &by_default.sha256[..12]);
        assert_eq!(by_default.path, Path::new("/data/prototype-web").join(&name));
        let in_directory = export_web(&input(Some("/out")), &page(), &files).expect("ok");
        assert_eq!(in_directory.path, Path::new("/out").join(name));
    }

    #[test]
    fn a_variant_names_the_file() {
        let files = FakeFiles::new();
        let mut named = input(None);
        named.variant = Some("dark mode!".into());
        let result = export_web(&named, &page(), &files).expect("ok");
        assert!(result.path.file_name().expect("ok").to_string_lossy().starts_with("dark-mode-pixel-9-r2-"));
    }

    #[test]
    fn refuses_to_replace_a_different_file_unless_overwrite_is_set_and_keeps_identical_bytes() {
        let files = FakeFiles::new();
        files.written.borrow_mut().insert("/out/page.html".into(), vec![1, 2, 3]);
        let message = err(export_web(&input(Some("/out/page.html")), &page(), &files));
        assert!(message.contains("already exists with different content; pass overwrite: true"));
        assert_eq!(files.written.borrow()[Path::new("/out/page.html")], [1, 2, 3]);

        let mut over = input(Some("/out/page.html"));
        over.overwrite = true;
        export_web(&over, &page(), &files).expect("ok");
        assert_eq!(files.writes.get(), 1);
        export_web(&input(Some("/out/page.html")), &page(), &files).expect("ok");
        assert_eq!(files.writes.get(), 1);
    }

    #[test]
    fn refuses_a_relative_path_and_reports_an_unwritable_one() {
        let mut files = FakeFiles::new();
        assert!(err(export_web(&input(Some("page.html")), &page(), &files)).contains("is not absolute"));
        files.unwritable.insert("/locked/page.html".into());
        assert!(
            err(export_web(&input(Some("/locked/page.html")), &page(), &files))
                .contains("Cannot write the prototype web page to /locked/page.html (EACCES)")
        );
    }

    #[test]
    fn a_file_target_must_end_in_html_and_a_directory_path_may_end_in_a_separator() {
        let files = FakeFiles::new();
        for output in ["/out/page.txt", "/out/page", "/out/page.html.bak"] {
            let message = err(export_web(&input(Some(output)), &page(), &files));
            assert!(message.contains(&format!("outputPath \"{output}\" is neither an .html file nor a directory")), "{message}");
        }
        files.written.borrow_mut().insert("/out/notes.txt".into(), vec![1]);
        let mut over = input(Some("/out/notes.txt"));
        over.overwrite = true;
        assert!(err(export_web(&over, &page(), &files)).contains("end a file path in .html"));
        assert_eq!(files.writes.get(), 0);

        let upper = export_web(&input(Some("/out/PAGE.HTML")), &page(), &files).expect("ok");
        assert_eq!(upper.path, Path::new("/out/PAGE.HTML"));
        let fresh = export_web(&input(Some("/out/new/")), &page(), &files).expect("ok");
        assert_eq!(fresh.path.parent().expect("ok"), Path::new("/out/new"));
    }

    #[test]
    fn a_frame_cannot_carry_a_path_out_of_the_directory() {
        let files = FakeFiles::new();
        let mut hostile = page();
        hostile.frame = "a/../../../tmp/evil".into();
        let result = export_web(&input(Some("/out")), &hostile, &files).expect("ok");
        assert_eq!(result.path.parent().expect("parent"), Path::new("/out"));
        let name = result.path.file_name().expect("name").to_string_lossy().into_owned();
        assert!(name.starts_with("checkout-a-tmp-evil-r2-"), "{name}");
    }

    #[test]
    fn a_failed_read_of_the_existing_file_says_so() {
        let mut files = FakeFiles::new();
        files.written.borrow_mut().insert("/out/page.html".into(), vec![1]);
        files.unreadable = true;
        let message = err(export_web(&input(Some("/out/page.html")), &page(), &files));
        assert!(message.contains("Cannot read /out/page.html"), "{message}");
    }
}

use super::file_stem;

#[test]
fn file_stem_keeps_only_filename_safe_characters() {
    assert_eq!(file_stem("checkout"), "checkout");
    assert_eq!(file_stem("../etc/passwd"), "etc-passwd");
    assert_eq!(file_stem("a  b//c"), "a-b-c");
    assert_eq!(file_stem("///"), "prototype");
    assert_eq!(file_stem(""), "prototype");
    assert_eq!(file_stem(&"x".repeat(60)).len(), 48);
}
