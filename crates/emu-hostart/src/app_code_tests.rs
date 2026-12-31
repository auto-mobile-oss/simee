use std::io::{Cursor, Write as _};

use sim_core::host_art::{Framework, LINUX_X86_64};
use sim_core::scratch::Scratch;
use sim_core::script::write_script;

use super::*;
use crate::app::Native;
use crate::runtime::Runtime;
use crate::runtime::tests::fake_runtime;

fn apk(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).expect("entry");
        zip.write_all(bytes).expect("bytes");
    }
    zip.finish().expect("zip").into_inner()
}

fn file(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, apk(entries)).expect("written");
    path
}

#[test]
fn apks_with_the_same_dex_have_the_same_code() {
    let dir = Scratch::new("emu-hostart-app-code-dexes");
    let one = file(&dir, "one.apk", &[("classes.dex", b"a"), ("classes2.dex", b"b"), ("assets/spec.json", b"1")]);
    let two = file(&dir, "two.apk", &[("classes2.dex", b"b"), ("res/x", b""), ("classes.dex", b"a"), ("assets/spec.json", b"2")]);
    let of = |p: &Path| dexes(p).expect("an APK");
    assert!(of(&one).is_some_and(|d| d.lines().count() == 2));
    assert_eq!(of(&one), of(&two));
    let other: [&[(&str, &[u8])]; 3] = [
        &[("classes.dex", b"a")],
        &[("classes.dex", b"b"), ("classes2.dex", b"a")],
        &[("classes.dex", b"a"), ("classes2.dex", b"b"), ("classes3.dex", b"c")],
    ];
    for entries in other {
        assert_ne!(of(&file(&dir, "other.apk", entries)), of(&one));
    }
    assert_eq!(of(&file(&dir, "none.apk", &[("AndroidManifest.xml", b"x")])), None);
    assert_eq!(of(&dir), None, "a directory of APKs");
    assert!(dexes(&dir.join("gone.apk")).is_err());
}

/// A host whose program is `script`, starting from the image at `image`.
fn with(dir: &Path, image: Option<&Path>, then: &dyn Fn(&Host<'_>)) {
    let runtime = Runtime::at(dir, &LINUX_X86_64).expect("runtime");
    let framework = Framework {
        boot_jars: Vec::new(),
        native_lib: "/ll/lib.so".into(),
        icu_data: "/ll/icu.dat".into(),
        keyboard: "/ll/Generic.kcm".into(),
        build_prop: "/fw/build.prop".into(),
        fonts: "/ll/fonts".into(),
        profile: *LINUX_X86_64.profile,
    };
    let native = Native { dir: dir.join("native"), library: dir.join("native/libhostapp.so"), shaper: PathBuf::new() };
    then(&Host {
        runtime: &runtime,
        framework: &framework,
        resources: &dir.join("framework-res.apk"),
        native: &native,
        opengl: None,
        codecs: None,
        image,
        sandbox: None,
        canceled: &|| false,
    });
}

#[test]
fn code_is_for_one_boot_image_and_one_app() {
    let dir = Scratch::new("emu-hostart-app-code-find");
    fake_runtime(&dir);
    let store = store(dir.join("code"), "x86_64").expect("a store");
    let (first, second) = (dir.join("boot/k-1/boot.art"), dir.join("boot/k-2/boot.art"));
    with(&dir, Some(&first), &|host| {
        let key = key(host, "classes.dex 1 1").expect("a key");
        let put =
            |to: &Path| FILES.iter().try_for_each(|f| std::fs::write(to.join(image::under("x86_64", f)), b"code").map_err(Error::io(to)));
        assert!(matches!(store.make(&key, "", &|| false, &put), Ok(Made::Image(_))));
        let found = find(host, &store, "classes.dex 1 1").expect("found");
        assert!(FILES.iter().all(|f| found.join(image::under("x86_64", f)).is_file()));
        assert_eq!(find(host, &store, "classes.dex 2 1"), None);
    });
    with(&dir, Some(&second), &|host| assert_eq!(find(host, &store, "classes.dex 1 1"), None));
    with(&dir, None, &|host| {
        assert_eq!(find(host, &store, "classes.dex 1 1"), None);
        let sample = || panic!("nothing to compile it over");
        assert!(matches!(make(host, Path::new("/x"), &store, "d", &sample, &dir), Ok(Made::Skipped(_))));
    });
}

/// With a program and a compiler that only write down what they were given.
#[test]
fn a_run_of_the_sample_is_recorded_and_compiled() {
    let dir = Scratch::new("emu-hostart-app-code-make");
    fake_runtime(&dir);
    write_script(
        &dir.join("bin/dalvikvm64"),
        r#"for a in "$@"; do case "$a" in -Xps-profile-path:*) echo used > "${a#-Xps-profile-path:}";; esac; done
while [ "$1" != -cp ]; do shift; done
echo "$2" > classpath
while [ "$1" != --results ]; do shift; done
echo '{"event":"started","package":"a.b","activity":"a.b.Main","ms":3,"stood_in":[]}' >> "$2"
echo '{"event":"done"}' >> "$2"
"#,
    );
    write_script(
        &dir.join(host_art::COMPILER),
        r#"for a in "$@"; do case "$a" in --oat-file=*) o=${a#--oat-file=};; --profile-file=*) p=${a#--profile-file=};; esac; done
cat "$p" > "$o"; echo "$@" > "${o%.odex}.vdex"
"#,
    );
    let work = std::fs::canonicalize(&*dir).expect("dir").join("work");
    std::fs::create_dir_all(work.join("app")).expect("dirs");
    std::fs::create_dir_all(dir.join("out/x86_64")).expect("dirs");
    let sample = apk(&[("AndroidManifest.xml", b"x"), ("classes.dex", b"dex\n039\0")]);
    std::fs::write(dir.join("same.apk"), &sample).expect("written");
    // A run reads who signed the system's.
    std::fs::write(dir.join("framework-res.apk"), &sample).expect("written");
    let same = dexes(&dir.join("same.apk")).expect("an APK").expect("code");
    with(&dir, Some(&dir.join("boot/k-1/boot.art")), &|host| {
        let e = put(&sample, "classes.dex 0 0", &work, &|| false).expect_err("another app's").to_string();
        assert!(e.contains("other code"), "{e}");
        let apk = put(&sample, &same, &work, &|| false).expect("put");
        assert!(apk.ends_with("app/base.apk"));
        let profile = record(host, Path::new("/x/stubs.so"), &apk, &work).expect("recorded");
        let classpath = std::fs::read_to_string(work.join("classpath")).expect("written");
        assert!(classpath.trim().ends_with(&format!(":{}", apk.display())), "{classpath}");
        compile(host, &apk, &profile, &dir.join("out"), &work).expect("compiled");
        assert_eq!(std::fs::read_to_string(dir.join("out/x86_64/base.odex")).expect("there"), "used\n");
        let said = std::fs::read_to_string(dir.join("out/x86_64/base.vdex")).expect("there");
        assert!(said.contains("--dex-location=base.apk") && said.contains("--compiler-filter=speed-profile"), "{said}");
    });
}
