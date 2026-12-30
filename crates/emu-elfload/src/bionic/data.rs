//! Variables of Android's libraries that a library reads by itself. One that isn't there keeps it from being loaded, so
//! those whose functions are still missing are here too: calling the function is what ends the run.

use std::ffi::{CStr, c_char};

/// A `const char *`, or a pointer to an identifier.
#[repr(transparent)]
pub struct Pointer<T>(*const T);
// SAFETY: to what is never changed.
unsafe impl<T> Sync for Pointer<T> {}

const fn text(s: &'static CStr) -> Pointer<c_char> {
    Pointer(s.as_ptr())
}

/// `in6addr_any` and `in6addr_loopback`.
pub static ANY: [u8; 16] = [0; 16];
pub static LOOPBACK: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// `__fe_dfl_env`: round to nearest and trap nothing.
pub static FLOATING: [u32; 2] = [0; 2];

/// The names of a media format's entries (`AMEDIAFORMAT_KEY_`).
#[rustfmt::skip]
pub fn media(name: &[u8]) -> Option<u64> {
    macro_rules! keys {
        ($($key:literal => $text:literal,)*) => {
            match name { $($key => { static KEY: Pointer<c_char> = text($text); &raw const KEY as u64 })* _ => return None }
        };
    }
    Some(keys! {
        b"BITRATE_MODE" => c"bitrate-mode", b"BIT_RATE" => c"bitrate", b"CHANNEL_COUNT" => c"channel-count",
        b"COLOR_FORMAT" => c"color-format", b"COLOR_RANGE" => c"color-range", b"COLOR_STANDARD" => c"color-standard",
        b"COLOR_TRANSFER" => c"color-transfer", b"FRAME_RATE" => c"frame-rate", b"HEIGHT" => c"height",
        b"IS_ADTS" => c"is-adts", b"I_FRAME_INTERVAL" => c"i-frame-interval", b"LATENCY" => c"latency",
        b"LEVEL" => c"level", b"MAX_INPUT_SIZE" => c"max-input-size", b"MIME" => c"mime", b"PRIORITY" => c"priority",
        b"PROFILE" => c"profile", b"SAMPLE_RATE" => c"sample-rate", b"SLICE_HEIGHT" => c"slice-height",
        b"STRIDE" => c"stride", b"TEMPORAL_LAYERING" => c"ts-schema", b"TEMPORAL_LAYER_ID" => c"temporal-layer-id",
        b"WIDTH" => c"width", b"DURATION" => c"durationUs", b"LANGUAGE" => c"language",
    })
}

/// OpenSL ES's identifiers (`SL_IID_`): each its own, which is all that can be told of them without OpenSL ES.
#[rustfmt::skip]
pub fn sound(name: &[u8]) -> Option<u64> {
    macro_rules! ids {
        ($($id:literal => $n:literal,)*) => {
            match name { $($id => {
                static ID: [u32; 4] = [$n, 0, 0, 0];
                static AT: Pointer<[u32; 4]> = Pointer(&raw const ID);
                &raw const AT as u64
            })* _ => return None }
        };
    }
    Some(ids! {
        b"ANDROIDCONFIGURATION" => 1, b"ANDROIDSIMPLEBUFFERQUEUE" => 2, b"BUFFERQUEUE" => 3, b"EFFECTSEND" => 4,
        b"ENGINE" => 5, b"PLAY" => 6, b"RECORD" => 7, b"VOLUME" => 8, b"ANDROIDEFFECT" => 9, b"OBJECT" => 10,
        b"PLAYBACKRATE" => 11, b"SEEK" => 12, b"METADATAEXTRACTION" => 13, b"PREFETCHSTATUS" => 14,
        b"ENVIRONMENTALREVERB" => 15, b"MUTESOLO" => 16, b"BASSBOOST" => 17, b"EQUALIZER" => 18,
    })
}
