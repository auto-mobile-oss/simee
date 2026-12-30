//! Interface identifiers (`SL_IID_*`) of OpenSL ES, the data symbols a library imports: each is a `const SLInterfaceID`, a
//! pointer to a 16-byte structure. Each name has a structure of its own, so the pointer says which interface it names; the
//! first word of the structure is its number here. The NDK's headers give all of them: a library that imports one that
//! isn't here doesn't load.
use std::ffi::c_void;
/// The names after `SL_IID_`, in the order of their numbers.
pub const NAMES: [&[u8]; 53] = [
    b"NULL",
    b"OBJECT",
    b"ENGINE",
    b"PLAY",
    b"ANDROIDSIMPLEBUFFERQUEUE",
    b"VOLUME",
    b"EFFECTSEND",
    b"ANDROIDCONFIGURATION",
    b"3DCOMMIT",
    b"3DDOPPLER",
    b"3DGROUPING",
    b"3DLOCATION",
    b"3DMACROSCOPIC",
    b"3DSOURCE",
    b"ANDROIDACOUSTICECHOCANCELLATION",
    b"ANDROIDAUTOMATICGAINCONTROL",
    b"ANDROIDBUFFERQUEUESOURCE",
    b"ANDROIDEFFECT",
    b"ANDROIDEFFECTCAPABILITIES",
    b"ANDROIDEFFECTSEND",
    b"ANDROIDNOISESUPPRESSION",
    b"AUDIODECODERCAPABILITIES",
    b"AUDIOENCODER",
    b"AUDIOENCODERCAPABILITIES",
    b"AUDIOIODEVICECAPABILITIES",
    b"BASSBOOST",
    b"BUFFERQUEUE",
    b"DEVICEVOLUME",
    b"DYNAMICINTERFACEMANAGEMENT",
    b"DYNAMICSOURCE",
    b"ENGINECAPABILITIES",
    b"ENVIRONMENTALREVERB",
    b"EQUALIZER",
    b"LED",
    b"METADATAEXTRACTION",
    b"METADATATRAVERSAL",
    b"MIDIMESSAGE",
    b"MIDIMUTESOLO",
    b"MIDITEMPO",
    b"MIDITIME",
    b"MUTESOLO",
    b"OUTPUTMIX",
    b"PITCH",
    b"PLAYBACKRATE",
    b"PREFETCHSTATUS",
    b"PRESETREVERB",
    b"RATEPITCH",
    b"RECORD",
    b"SEEK",
    b"THREADSYNC",
    b"VIBRA",
    b"VIRTUALIZER",
    b"VISUALIZATION",
];

/// The numbers of the interfaces this module has.
#[allow(dead_code)]
pub mod id {
    pub const NULL: usize = 0;
    pub const OBJECT: usize = 1;
    pub const ENGINE: usize = 2;
    pub const PLAY: usize = 3;
    pub const ANDROIDSIMPLEBUFFERQUEUE: usize = 4;
    pub const VOLUME: usize = 5;
    pub const EFFECTSEND: usize = 6;
    pub const ANDROIDCONFIGURATION: usize = 7;
}

/// The number of `SL_IID_BUFFERQUEUE`, which on Android is another name of `SL_IID_ANDROIDSIMPLEBUFFERQUEUE`.
pub const BUFFERQUEUE: usize = 26;

/// The structures the symbols point to.
static STRUCTURES: [[u32; 4]; 53] = {
    let mut all = [[0; 4]; 53];
    let mut i = 0;
    while i < 53 {
        all[i][0] = i as u32;
        i += 1;
    }
    all
};

/// A symbol's value: the pointer.
#[repr(transparent)]
pub struct Symbol(*const [u32; 4]);
// SAFETY: to what is never changed.
unsafe impl Sync for Symbol {}

static SYMBOLS: [Symbol; 53] = {
    let mut all = [const { Symbol(std::ptr::null()) }; 53];
    let mut i = 0;
    while i < 53 {
        // SAFETY: inside `STRUCTURES`, which has one for each.
        all[i] = Symbol(unsafe { (&raw const STRUCTURES).cast::<[u32; 4]>().add(i) });
        i += 1;
    }
    all
};

/// The address of the symbol `SL_IID_<name>`.
pub fn symbol(name: &[u8]) -> Option<u64> {
    NAMES.iter().position(|n| *n == name).map(|i| &raw const SYMBOLS[i] as u64)
}

/// The interface that an identifier names: `None` for a pointer that isn't one of these.
pub fn number(iid: *const c_void) -> Option<usize> {
    let base = (&raw const STRUCTURES) as usize;
    let at = (iid as usize).checked_sub(base)?;
    (at < 53 * 16 && at % 16 == 0).then_some(at / 16)
}

/// The identifier of an interface.
pub fn pointer(number: usize) -> *const c_void {
    SYMBOLS[number].0.cast()
}
