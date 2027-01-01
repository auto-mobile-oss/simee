//! App packages and running them on the host: APK signing, manifests and resources, dex, and the `host_test` and `host_app` plans.
//! Pure, above `sim-core`: no FFI.

pub mod android_hw;
pub mod android_image;
pub mod android_pins;
pub mod android_project;
pub mod apk_check;
pub mod apk_sign;
pub mod apk_signer;
pub mod apk_splits;
pub mod apk_stamp;
pub mod apk_zip;
pub mod app_icon;
pub mod app_info;
pub mod arsc_edit;
pub mod axml;
pub mod axml_edit;
pub mod bazel_test;
pub mod build_app;
pub mod codesign;
pub mod dex_classes;
pub mod dex_critical;
pub mod gradle_test;
pub mod host_app;
pub mod host_app_ios;
pub mod host_art;
pub mod host_class;
pub mod host_test;
pub mod install_identity;
pub mod instrument;
pub mod junit_xml;
pub mod vdex;
