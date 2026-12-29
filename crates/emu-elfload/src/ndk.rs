//! What the NDK's own libraries give to an app's, by name, the same on every host: a looper, the phone's configuration,
//! input, a window, the activity, the app's assets and its bitmaps. Each is a function of this crate, written for Android's
//! arguments and results. A name that isn't here is not answered: the host's C library has none of them.

use crate::{activity as aa, assets as a, configuration as ac, input as ai, looper as l, window as aw};

/// The function of an NDK library for a name, or `None`.
#[rustfmt::skip]
pub fn find(name: &[u8]) -> Option<u64> {
    macro_rules! names {
        ($($name:literal => $what:expr,)*) => {
            match name { $($name => $what as *const () as u64,)* _ => return None }
        };
    }
    Some(names! {
        b"AndroidBitmap_getInfo" => crate::bitmap::get_info, b"AndroidBitmap_lockPixels" => crate::bitmap::lock,
        b"AndroidBitmap_unlockPixels" => crate::bitmap::unlock,
        b"ALooper_acquire" => l::acquire, b"ALooper_addFd" => l::add, b"ALooper_forThread" => l::for_thread,
        b"ALooper_pollAll" => l::poll_all, b"ALooper_pollOnce" => l::poll_once, b"ALooper_prepare" => l::prepare,
        b"ALooper_release" => l::release, b"ALooper_removeFd" => l::remove, b"ALooper_wake" => l::wake,
        // What a library that draws its own screen uses: its window, its input, its activity and the phone's configuration.
        b"AConfiguration_copy" => ac::copy, b"AConfiguration_delete" => ac::delete,
        b"AConfiguration_fromAssetManager" => ac::from_assets, b"AConfiguration_getCountry" => ac::country,
        b"AConfiguration_getDensity" => ac::number::<4>, b"AConfiguration_getKeyboard" => ac::number::<5>,
        b"AConfiguration_getKeysHidden" => ac::number::<7>, b"AConfiguration_getLanguage" => ac::language,
        b"AConfiguration_getLayoutDirection" => ac::number::<18>, b"AConfiguration_getMcc" => ac::number::<0>,
        b"AConfiguration_getMnc" => ac::number::<1>, b"AConfiguration_getNavHidden" => ac::number::<8>,
        b"AConfiguration_getNavigation" => ac::number::<6>, b"AConfiguration_getOrientation" => ac::number::<2>,
        b"AConfiguration_getScreenHeightDp" => ac::number::<16>, b"AConfiguration_getScreenLong" => ac::number::<11>,
        b"AConfiguration_getScreenRound" => ac::number::<12>, b"AConfiguration_getScreenSize" => ac::number::<10>,
        b"AConfiguration_getScreenWidthDp" => ac::number::<15>, b"AConfiguration_getSdkVersion" => ac::number::<9>,
        b"AConfiguration_getSmallestScreenWidthDp" => ac::number::<17>, b"AConfiguration_getTouchscreen" => ac::number::<3>,
        b"AConfiguration_getUiModeNight" => ac::number::<14>, b"AConfiguration_getUiModeType" => ac::number::<13>,
        b"AConfiguration_new" => ac::new, b"AInputEvent_getDeviceId" => ai::device, b"AInputEvent_getSource" => ai::source,
        b"AInputEvent_getType" => ai::kind, b"AInputQueue_attachLooper" => ai::attach,
        b"AInputQueue_detachLooper" => ai::detach, b"AInputQueue_finishEvent" => ai::finish,
        b"AInputQueue_getEvent" => ai::next, b"AInputQueue_hasEvents" => ai::has_events,
        b"AInputQueue_preDispatchEvent" => ai::before, b"AKeyEvent_getAction" => ai::action,
        b"AKeyEvent_getDownTime" => ai::down, b"AKeyEvent_getEventTime" => ai::time, b"AKeyEvent_getFlags" => ai::flags,
        b"AKeyEvent_getKeyCode" => ai::first, b"AKeyEvent_getMetaState" => ai::meta, b"AKeyEvent_getRepeatCount" => ai::repeats,
        b"AKeyEvent_getScanCode" => ai::second, b"AMotionEvent_getAction" => ai::action,
        b"AMotionEvent_getAxisValue" => ai::axis, b"AMotionEvent_getButtonState" => ai::first,
        b"AMotionEvent_getDownTime" => ai::down, b"AMotionEvent_getEdgeFlags" => ai::second,
        b"AMotionEvent_getEventTime" => ai::time, b"AMotionEvent_getFlags" => ai::flags,
        b"AMotionEvent_getHistoricalAxisValue" => ai::past_axis, b"AMotionEvent_getHistoricalEventTime" => ai::history_time,
        b"AMotionEvent_getHistoricalOrientation" => ai::past::<8>, b"AMotionEvent_getHistoricalPressure" => ai::past::<2>,
        b"AMotionEvent_getHistoricalRawX" => ai::past::<11>, b"AMotionEvent_getHistoricalRawY" => ai::past::<12>,
        b"AMotionEvent_getHistoricalSize" => ai::past::<3>, b"AMotionEvent_getHistoricalToolMajor" => ai::past::<6>,
        b"AMotionEvent_getHistoricalToolMinor" => ai::past::<7>, b"AMotionEvent_getHistoricalTouchMajor" => ai::past::<4>,
        b"AMotionEvent_getHistoricalTouchMinor" => ai::past::<5>, b"AMotionEvent_getHistoricalX" => ai::past::<0>,
        b"AMotionEvent_getHistoricalY" => ai::past::<1>, b"AMotionEvent_getHistorySize" => ai::history,
        b"AMotionEvent_getMetaState" => ai::meta, b"AMotionEvent_getOrientation" => ai::now::<8>,
        b"AMotionEvent_getPointerCount" => ai::pointers, b"AMotionEvent_getPointerId" => ai::pointer_id,
        b"AMotionEvent_getPressure" => ai::now::<2>, b"AMotionEvent_getRawX" => ai::now::<11>,
        b"AMotionEvent_getRawY" => ai::now::<12>, b"AMotionEvent_getSize" => ai::now::<3>,
        b"AMotionEvent_getToolMajor" => ai::now::<6>, b"AMotionEvent_getToolMinor" => ai::now::<7>,
        b"AMotionEvent_getToolType" => ai::tool, b"AMotionEvent_getTouchMajor" => ai::now::<4>,
        b"AMotionEvent_getTouchMinor" => ai::now::<5>, b"AMotionEvent_getX" => ai::now::<0>,
        b"AMotionEvent_getXOffset" => ai::offset_x, b"AMotionEvent_getXPrecision" => ai::precision_x,
        b"AMotionEvent_getY" => ai::now::<1>, b"AMotionEvent_getYOffset" => ai::offset_y,
        b"AMotionEvent_getYPrecision" => ai::precision_y, b"ANativeActivity_finish" => aa::finish,
        b"ANativeActivity_hideSoftInput" => aa::hide_keyboard, b"ANativeActivity_setWindowFlags" => aa::set_window_flags,
        b"ANativeActivity_setWindowFormat" => aa::set_window_format, b"ANativeActivity_showSoftInput" => aa::show_keyboard,
        b"ANativeWindow_acquire" => aw::acquire, b"ANativeWindow_fromSurface" => aw::from_surface,
        b"ANativeWindow_getBuffersDataSpace" => aw::colors, b"ANativeWindow_getFormat" => aw::format,
        b"ANativeWindow_getHeight" => aw::height, b"ANativeWindow_getWidth" => aw::width, b"ANativeWindow_lock" => aw::lock,
        b"ANativeWindow_release" => aw::release, b"ANativeWindow_setBuffersDataSpace" => aw::set_colors,
        b"ANativeWindow_setBuffersGeometry" => aw::set_geometry, b"ANativeWindow_setBuffersTransform" => aw::set_transform,
        b"ANativeWindow_setFrameRate" => aw::set_rate, b"ANativeWindow_setFrameRateWithChangeStrategy" => aw::set_rate_when,
        b"ANativeWindow_toSurface" => aw::to_surface, b"ANativeWindow_tryAllocateBuffers" => aw::nothing_to_do,
        b"ANativeWindow_unlockAndPost" => aw::post,
        // The app's assets.
        b"AAssetManager_fromJava" => a::from_java, b"AAssetManager_open" => a::open, b"AAsset_close" => a::close,
        b"AAsset_getBuffer" => a::buffer, b"AAsset_getLength" => a::length, b"AAsset_getLength64" => a::length,
        b"AAsset_getRemainingLength" => a::remaining, b"AAsset_getRemainingLength64" => a::remaining,
        b"AAsset_isAllocated" => a::is_allocated, b"AAsset_openFileDescriptor" => a::descriptor,
        b"AAsset_openFileDescriptor64" => a::descriptor, b"AAsset_read" => a::read, b"AAsset_seek" => a::seek,
        b"AAsset_seek64" => a::seek,
    })
}
