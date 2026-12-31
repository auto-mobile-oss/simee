//! Tests of `simee-api-android`'s modules that go through the method table, which that crate can't see.

#[cfg(unix)]
mod car;
#[cfg(unix)]
mod car_prepare;
#[cfg(unix)]
mod clipboard;
#[cfg(unix)]
mod controls;
#[cfg(unix)]
mod ctrlproxy;
mod locale;
