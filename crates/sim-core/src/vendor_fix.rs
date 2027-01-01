//! Fixes emu lays over an SDK system image's prebuilt vendor files, in memory, as a boot's patch
//! over the system disk (`emu_avd::vendor_fix`): never on disk, never the SDK's files. Each fix
//! names one exact build of one file by its SHA-256 and the bytes it expects at each place it
//! changes, so any other build of the file (another image, a revision of the same one) is left as
//! it ships.
//!
//! The fixes so far are YV12 buffers on ANGLE, on API 35, google-xr 34 and API 34 Automotive (#1542). The API 35 `google_apis` image's
//! gralloc allocator (`android.hardware.graphics.allocator@3.0-service.ranchu`) records a DRM
//! fourcc in each buffer's handle only for `YCBCR_420_888` (`YU12`); a YV12 buffer gets 0. The
//! guest's Vulkan driver (`vulkan.ranchu`) reports that fourcc as the buffer's external format,
//! and ANGLE can't make an image of external format 0 (`Internal Vulkan error (-13)`), so
//! SurfaceFlinger aborts on the first YV12 frame a software video decoder queues
//! (`c2.android.avc.decoder` allocates YV12 unconditionally). API 36's allocator records `YV12`
//! for YV12, and the fix makes API 35's do the same: after the allocator stores `YU12`-or-0, a
//! jump to six instructions in the zero padding after `.text` stores `YV12` when the format is
//! YV12, then jumps back where the original jump went. The padding lies past the end of the
//! executable segment (`p_offset + p_filesz`), in the last 4K page the segment maps, so it is
//! executable because the page is, not because the segment's file size covers it.
//!
//! The API 34 phones and Wear OS need another on x86_64 ([`YV12_COLORS_API34_X86`]): their driver imports a YV12
//! buffer, but with U and V swapped.
//!
//! API 35's x86_64 `default` image and API 34's x86_64 phones, Wear OS and Automotive have one more
//! ([`FENCE_WAIT_API35_X86`], #4726): their Vulkan driver can wait forever on a fence that has signaled.
//!
//! Wear OS 34 to 36 has one for its sensor service ([`WRIST_TILT`], #5447).

use sha2::{Digest, Sha256};

/// One change to a file: at byte `at`, the bytes `before` (as the build ships) become `after`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    pub at: u64,
    pub before: &'static [u8],
    pub after: &'static [u8],
}

/// A fix to one build of one file in an image's vendor partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VendorFix {
    /// The API level of the images it is for (a cheap check before the vendor partition is read).
    pub api: u32,
    /// The file's path in the vendor partition (mounted at `/vendor`).
    pub path: &'static str,
    /// Lowercase hex SHA-256 of the file as the image ships it.
    pub sha256: &'static str,
    pub edits: &'static [Edit],
    /// What it fixes, for the boot plan.
    pub what: &'static str,
}

/// Little-endian bytes of A64 instruction words.
const fn words<const N: usize, const B: usize>(w: [u32; N]) -> [u8; B] {
    let mut out = [0u8; B];
    let mut i = 0;
    while i < N {
        let b = w[i].to_le_bytes();
        out[i * 4] = b[0];
        out[i * 4 + 1] = b[1];
        out[i * 4 + 2] = b[2];
        out[i * 4 + 3] = b[3];
        i += 1;
    }
    out
}

/// Where the allocator's jump into the per-buffer loop is (`b 0x48e0`, after it stores the fourcc
/// to `[sp, #0x1c]`), and where the padding after `.text` starts.
const JUMP_AT: u64 = 0x48b4;
const CAVE_AT: u64 = 0x6c20;
const JUMP_BEFORE: [u8; 4] = words([0x1400_000b]); // b 0x48e0
const JUMP_AFTER: [u8; 4] = words([0x1400_08db]); // b 0x6c20
const CAVE_BEFORE: [u8; 24] = [0; 24];
const CAVE_AFTER: [u8; 24] = words([
    0x528a_cb29, // mov  w9, #0x5659
    0x72a6_4629, // movk w9, #0x3231, lsl #16    w9 = 'YV12', HAL_PIXEL_FORMAT_YV12 and DRM_FORMAT_YVU420
    0x6b09_037f, // cmp  w27, w9                  w27: the requested format
    0x5400_0041, // b.ne #8
    0xb900_1fe9, // str  w9, [sp, #0x1c]          the fourcc the loop writes into each handle
    0x17ff_f72b, // b    0x48e0                   where the original jump went
]);

/// API 35 `google_apis` arm64 (build AE3A.240806.043, 12960925): YV12 buffers get the `YV12`
/// fourcc, as API 36's allocator gives them (#1542).
pub const ALLOCATOR_YV12_API35: VendorFix = VendorFix {
    api: 35,
    path: "/bin/hw/android.hardware.graphics.allocator@3.0-service.ranchu",
    sha256: "902a148ebfb08acb9d505e9bae2b112fa4b2e31366558a718aea1c438d34ba9d",
    edits: &[
        Edit { at: JUMP_AT, before: &JUMP_BEFORE, after: &JUMP_AFTER },
        Edit { at: CAVE_AT, before: &CAVE_BEFORE, after: &CAVE_AFTER },
    ],
    what: "gralloc: YV12 buffers carry their DRM fourcc, so ANGLE can import decoded video (#1542)",
};

/// google-xr 34's allocator (a larger build of the same source) has the same gap: after it picks
/// `YU12`-or-0 for the requested format (`w25`), it stores it to `[sp, #0x14]`, and the handle's
/// fourcc is read from there. The fix replaces that store with a jump to the padding after `.plt`
/// (the executable segment ends at 0x12c00, in the middle of its last 4K page), where the store
/// is made, then `YV12` stored over it when the format is YV12, then a jump back to the next
/// instruction. `w8` and the flags are dead there: both paths onward write `w8` or call before
/// reading either.
const XR34_STORE_AT: u64 = 0x1_0e64;
const XR34_CAVE_AT: u64 = 0x1_2c00;
const XR34_STORE_BEFORE: [u8; 4] = words([0xb900_17e8]); // str w8, [sp, #0x14]
const XR34_STORE_AFTER: [u8; 4] = words([0x1400_0767]); // b 0x12c00
const XR34_CAVE_BEFORE: [u8; 28] = [0; 28];
const XR34_CAVE_AFTER: [u8; 28] = words([
    0xb900_17e8, // str  w8, [sp, #0x14]          the original store: YU12 or 0
    0x528a_cb28, // mov  w8, #0x5659
    0x72a6_4628, // movk w8, #0x3231, lsl #16    w8 = 'YV12'
    0x6b08_033f, // cmp  w25, w8                  w25: the requested format
    0x5400_0041, // b.ne #8
    0xb900_17e8, // str  w8, [sp, #0x14]          the fourcc the handle gets
    0x17ff_f894, // b    0x10e68                  the instruction after the original store
]);

/// API 34 `google-xr` arm64 (`android-xr` revision 7): YV12 buffers get the `YV12` fourcc, so
/// SurfaceFlinger's RenderEngine (Skia on ANGLE over the guest's Vulkan) can import decoded video
/// with the renderer's YUV cache on (#1542).
pub const ALLOCATOR_YV12_XR34: VendorFix = VendorFix {
    api: 34,
    path: "/bin/hw/android.hardware.graphics.allocator@3.0-service.ranchu",
    sha256: "a1d45e57e29567f0260ad7e7e5d7650412aa886b7ab9fd6e6e0b60f05c96655a",
    edits: &[
        Edit { at: XR34_STORE_AT, before: &XR34_STORE_BEFORE, after: &XR34_STORE_AFTER },
        Edit { at: XR34_CAVE_AT, before: &XR34_CAVE_BEFORE, after: &XR34_CAVE_AFTER },
    ],
    what: "gralloc: YV12 buffers carry their DRM fourcc, so ANGLE can import decoded video (#1542)",
};

/// The x86_64 build of API 35's allocator. The format is in `[rsp+0x28]` and the handle's fourcc
/// goes to `[rsp+0x64]`: `cmp ecx, 0x23; mov ecx, 'YU12'; cmovne ecx, eax` (`eax` is 0), then the
/// store. The fix puts a jump where the `cmovne` and the store were, to the zero padding after
/// `.plt` (the executable segment ends at 0x6d40), which does both and makes it `YV12` for YV12.
/// `ecx` and the flags are dead after the store: the next instructions write both before reading.
const X86_JUMP_AT: u64 = 0x48de;
const X86_CAVE_AT: u64 = 0x6d40;
const X86_JUMP_BEFORE: [u8; 7] = [
    0x0f, 0x45, 0xc8, // cmovne ecx, eax
    0x89, 0x4c, 0x24, 0x64, // mov [rsp+0x64], ecx
];
const X86_JUMP_AFTER: [u8; 7] = [
    0xe9, 0x5d, 0x24, 0x00, 0x00, // jmp 0x6d40
    0x66, 0x90, // nop
];
const X86_CAVE_BEFORE: [u8; 27] = [0; 27];
const X86_CAVE_AFTER: [u8; 27] = [
    0x0f, 0x45, 0xc8, // cmovne ecx, eax                    YU12 or 0, as before
    0x81, 0x7c, 0x24, 0x28, b'Y', b'V', b'1', b'2', // cmp dword [rsp+0x28], 'YV12'    the requested format
    0x75, 0x05, // jne +5
    0xb9, b'Y', b'V', b'1', b'2', // mov ecx, 'YV12'
    0x89, 0x4c, 0x24, 0x64, // mov [rsp+0x64], ecx       the fourcc the handle gets
    0xe9, 0x8a, 0xdb, 0xff, 0xff, // jmp 0x48e5             the instruction after the original store
];

/// API 35 `default` and `google_apis` x86_64 (the same file in both; `default` is build
/// AE3A.240806.019, 12368160): YV12 buffers get the `YV12` fourcc, for
/// software mode's guests (#4723).
pub const ALLOCATOR_YV12_API35_X86: VendorFix = VendorFix {
    api: 35,
    path: "/bin/hw/android.hardware.graphics.allocator@3.0-service.ranchu",
    sha256: "e6e435816de2704c03d3fe8bb4a079157850eb56a52eafe8fe57676eb895ca7d",
    edits: &[
        Edit { at: X86_JUMP_AT, before: &X86_JUMP_BEFORE, after: &X86_JUMP_AFTER },
        Edit { at: X86_CAVE_AT, before: &X86_CAVE_BEFORE, after: &X86_CAVE_AFTER },
    ],
    what: "gralloc: YV12 buffers carry their DRM fourcc, so ANGLE can import decoded video (#4723)",
};

/// API 34 Automotive's x86_64 allocator. The format is in `r15d`, the handle's fourcc goes to `ebx`: `YU12` for
/// `YCBCR_420_888` (0x23), else 0. The data segment follows the code in the file here, with no padding between
/// them, so the fix makes do with the fourteen bytes of the original test and the fifteen `int3` between two
/// functions. `eax` and the flags are dead after it: the next instruction sets the flags, and `eax` is
/// written before it is read.
const X86_CAR_TEST_AT: u64 = 0x4b3a;
const X86_CAR_REST_AT: u64 = 0x4f31;
const X86_CAR_TEST_BEFORE: [u8; 14] = [
    0x31, 0xc0, // xor eax, eax
    0x41, 0x83, 0xff, 0x23, // cmp r15d, 0x23
    0xbb, b'Y', b'U', b'1', b'2', // mov ebx, 'YU12'
    0x0f, 0x45, 0xd8, // cmovne ebx, eax
];
const X86_CAR_TEST_AFTER: [u8; 14] = [
    0xbb, b'Y', b'V', b'1', b'2', // mov ebx, 'YV12'
    0x41, 0x39, 0xdf, // cmp r15d, ebx
    0x0f, 0x85, 0xe9, 0x03, 0x00, 0x00, // jne 0x4f31
];
const X86_CAR_REST_BEFORE: [u8; 15] = [0xcc; 15];
const X86_CAR_REST_AFTER: [u8; 15] = [
    0xfe, 0xcf, // dec bh                       'YV12' to 'YU12'
    0x41, 0x83, 0xff, 0x23, // cmp r15d, 0x23
    0x74, 0x02, // je +2
    0x31, 0xdb, // xor ebx, ebx
    0xe9, 0x08, 0xfc, 0xff, 0xff, // jmp 0x4b48                  the instruction after the original test
];

/// API 34 `android-automotive` x86_64 (extension level 9, revision 6, and the same file in its Play Store
/// image's revision 5): YV12 buffers get the `YV12` fourcc. The API 34 phone and Wear OS allocators
/// keep no fourcc at all: their Vulkan driver is fixed instead ([`YV12_COLORS_API34_X86`]).
pub const ALLOCATOR_YV12_CAR34_X86: VendorFix = VendorFix {
    api: 34,
    path: "/bin/hw/android.hardware.graphics.allocator@3.0-service.ranchu",
    sha256: "15c94b986b290f6026b075a2ad6b73e283d3c6ef8c39d775cf36a894ffeb7e6b",
    edits: &[
        Edit { at: X86_CAR_TEST_AT, before: &X86_CAR_TEST_BEFORE, after: &X86_CAR_TEST_AFTER },
        Edit { at: X86_CAR_REST_AT, before: &X86_CAR_REST_BEFORE, after: &X86_CAR_REST_AFTER },
    ],
    what: "gralloc: YV12 buffers carry their DRM fourcc, so ANGLE can import decoded video (#5317)",
};

/// Where the API 34 phones' Vulkan driver has asked gralloc for a YUV buffer's DRM fourcc (`eax`), in
/// `getAndroidHardwareBufferPropertiesANDROID`. It swaps U and V for `YV12`, `NV21` and `9997`; without a
/// fourcc it goes on with U and V in order. These images' allocator records none, so a decoded YV12 picture has its colors
/// swapped wherever the guest samples it. The fix decides by the buffer's own format when there is no
/// fourcc: YV12 swaps. The nineteen bytes were the tests for no fourcc and for `P010`; a `P010` fourcc now
/// gets where every fourcc the driver doesn't know gets, which logs it and swaps nothing either.
const X86_SWAP_BEFORE: [u8; 19] = [
    0x85, 0xc0, // test eax, eax
    0x0f, 0x84, 0xc7, 0xfe, 0xff, 0xff, // je done                     no fourcc
    0x3d, b'P', b'0', b'1', b'0', // cmp eax, 'P010'
    0x0f, 0x84, 0xbc, 0xfe, 0xff, 0xff, // je done
];
const X86_SWAP_AFTER: [u8; 19] = [
    0x85, 0xc0, // test eax, eax
    0x75, 0x0f, // jne +15                     a fourcc: the next test, for 'NV21'
    0x81, 0x7c, 0x24, 0x0c, b'Y', b'V', b'1', b'2', // cmp dword ptr [rsp+12], 'YV12'
    0x74, 0x27, // je swap
    0xe9, 0xbc, 0xfe, 0xff, 0xff, // jmp done
];

/// The same place in Wear OS's driver, which keeps the format in `r12d`.
const X86_WEAR_SWAP_BEFORE: [u8; 19] = [
    0x85, 0xc0, // test eax, eax
    0x0f, 0x84, 0x19, 0xff, 0xff, 0xff, // je done
    0x3d, b'P', b'0', b'1', b'0', // cmp eax, 'P010'
    0x0f, 0x84, 0x0e, 0xff, 0xff, 0xff, // je done
];
const X86_WEAR_SWAP_AFTER: [u8; 19] = [
    0x85, 0xc0, // test eax, eax
    0x75, 0x0f, // jne +15
    0x41, 0x81, 0xfc, b'Y', b'V', b'1', b'2', // cmp r12d, 'YV12'
    0x74, 0x28, // je swap
    0xe9, 0x0f, 0xff, 0xff, 0xff, // jmp done
    0x90, // nop
];

/// What the fixes to API 34's Vulkan drivers do. With one of them the YUV cache can stay on, which the
/// decoder needs to write its pictures.
pub const YV12_COLORS_API34: &str = "Vulkan: a decoded YV12 picture keeps its colors when the guest draws it (#5317)";

/// API 34 x86_64 `default` r4, `google_apis` r14 and `google_apis_playstore` r14, and the Play Store images of
/// extension levels 8, 10 (r2), 11 and 12. Play Store r6 and level 10's r1 have an older build with the same code, and no
/// fix: their apps can't draw at all on their ANGLE (docs/android.md).
pub const YV12_COLORS_API34_X86: VendorFix = VendorFix {
    api: 34,
    path: "/lib64/libvulkan_enc.so",
    sha256: "898c0bbc38077e4b19d112f6c66e2970f1e015fc440fae091974b8f06e40fefb",
    edits: &[Edit { at: 0x1fc19a, before: &X86_SWAP_BEFORE, after: &X86_SWAP_AFTER }],
    what: YV12_COLORS_API34,
};

/// API 34 x86_64 Wear OS r1.
pub const YV12_COLORS_WEAR34_X86: VendorFix = VendorFix {
    path: "/lib64/hw/vulkan.ranchu.so",
    sha256: "64180ad163746b33a25457b2c7f9c74afca51b59a8425d20fdb5213876fc8d28",
    edits: &[Edit { at: 0x86997, before: &X86_WEAR_SWAP_BEFORE, after: &X86_WEAR_SWAP_AFTER }],
    ..YV12_COLORS_API34_X86
};

/// Where the guest Vulkan driver's fence wait has read the wall clock into the `timeval` at `[rsp]`
/// and turns it and the timeout (`r14`, in microseconds) into the `timespec`, in the same place,
/// that it gives `pthread_cond_timedwait`.
const X86_DEADLINE_AT: u64 = 0x17_5ac2;
const X86_DEADLINE_BEFORE: [u8; 37] = [
    0x48, 0x8b, 0x44, 0x24, 0x08, // mov rax, [rsp+8]             tv_usec
    0x4a, 0x8d, 0x0c, 0x30, // lea rcx, [rax+r14]           + the timeout
    0x31, 0xd2, // xor edx, edx
    0x48, 0x39, 0xc8, // cmp rax, rcx
    0x0f, 0x9f, 0xc2, // setg dl                      one second more if that overflowed
    0x48, 0x03, 0x14, 0x24, // add rdx, [rsp]
    0x48, 0x69, 0xc1, 0xe8, 0x03, 0x00, 0x00, // imul rax, rcx, 1000          can be negative, or over a second
    0x48, 0x89, 0x14, 0x24, // mov [rsp], rdx               tv_sec
    0x48, 0x89, 0x44, 0x24, 0x08, // mov [rsp+8], rax             tv_nsec
];
const X86_DEADLINE_AFTER: [u8; 37] = [
    0x48, 0x8b, 0x44, 0x24, 0x08, // mov rax, [rsp+8]             tv_usec
    0x4c, 0x01, 0xf0, // add rax, r14                 + the timeout
    0x31, 0xd2, // xor edx, edx
    0xb9, 0x40, 0x42, 0x0f, 0x00, // mov ecx, 1000000
    0x48, 0xf7, 0xf1, // div rcx                      rax: whole seconds, rdx: microseconds left
    0x48, 0x01, 0x04, 0x24, // add [rsp], rax               tv_sec
    0x48, 0x69, 0xc2, 0xe8, 0x03, 0x00, 0x00, // imul rax, rdx, 1000          under a second
    0x48, 0x89, 0x44, 0x24, 0x08, // mov [rsp+8], rax             tv_nsec
    0x0f, 0x1f, 0x00, // nop
];

/// API 35 `default` x86_64 (build AE3A.240806.019, 12368160): `vkWaitForFences` on a fence that is
/// a sync fd waits on a condition variable until a worker thread says the fd has signaled. The
/// deadline above adds the whole timeout to the microseconds, so with no timeout (`UINT64_MAX`)
/// `tv_nsec` wraps to about now, and to a negative number once the wall clock's second has
/// changed since the wait began. `pthread_cond_timedwait` refuses that (`EINVAL`) without giving up
/// the mutex, the wait tries again at once, and the worker never gets the mutex to say so: the
/// thread spins forever (#4726). The fix carries whole seconds into `tv_sec`, as the driver itself
/// does in later builds (gfxstream's 2c1b3c4d1), API 35 `google_apis`'s among them. `rax`, `rcx`,
/// `rdx` and the flags are dead after both versions: three argument loads and the call follow.
pub const FENCE_WAIT_API35_X86: VendorFix = VendorFix {
    api: 35,
    path: "/lib64/hw/vulkan.ranchu.so",
    sha256: "10c0fd900ae942d34fe212a34d2bc8783ddf1f8b97e07a65aa592f0c9d703740",
    edits: &[Edit { at: X86_DEADLINE_AT, before: &X86_DEADLINE_BEFORE, after: &X86_DEADLINE_AFTER }],
    what: "Vulkan: a fence wait with no timeout ends when the fence signals (#4726)",
};

/// The same wait in API 34's x86_64 phone and Automotive images, whose driver calls it in another library. Every
/// image in the SDK's list has this build but the two older Play Store ones [`YV12_COLORS_API34_X86`] names.
pub const FENCE_WAIT_API34_X86: VendorFix = VendorFix {
    api: 34,
    path: "/lib64/libandroidemu.so",
    sha256: "6020e5b8057b9f9338016e0968e6cc3ed3e923d021f74bf35a23f32fd1d3aae5",
    edits: &[Edit { at: 0x1_19d2, before: &X86_DEADLINE_BEFORE, after: &X86_DEADLINE_AFTER }],
    ..FENCE_WAIT_API35_X86
};

/// The same wait in API 34 x86_64 Wear OS r1's driver.
pub const FENCE_WAIT_WEAR34_X86: VendorFix = VendorFix {
    api: 34,
    sha256: YV12_COLORS_WEAR34_X86.sha256,
    edits: &[Edit { at: 0x17_cba5, before: &X86_DEADLINE_BEFORE, after: &X86_DEADLINE_AFTER }],
    ..FENCE_WAIT_API35_X86
};

/// Empty looks for the host's reply after which the guest's graphics driver sleeps between looks, as shipped and with
/// [`SLEEPING_WAITS`]. The compare's immediate is one more.
const LOOKS_SHIPPED: [u8; 4] = 50_000_001u32.to_le_bytes();
const LOOKS_SOON: [u8; 4] = 20_001u32.to_le_bytes();

/// The microseconds of the first of those sleeps, as shipped and with [`SLEEPING_WAITS`]. The driver doubles the length after
/// it, and then not again for 50,000,000 looks, so every later sleep of a wait is twice this.
const SLEEP_SHIPPED: [u8; 4] = 1u32.to_le_bytes();
const SLEEP_LONGER: [u8; 4] = 50u32.to_le_bytes();

/// The limit's change at each of `looks`, then the length's at each of `sleeps`.
const fn waits<const L: usize, const S: usize, const N: usize>(looks: [u64; L], sleeps: [u64; S]) -> [Edit; N] {
    assert!(L + S == N);
    let mut out = [Edit { at: 0, before: &LOOKS_SHIPPED, after: &LOOKS_SOON }; N];
    let mut i = 0;
    while i < N {
        out[i] = if i < L {
            Edit { at: looks[i], before: &LOOKS_SHIPPED, after: &LOOKS_SOON }
        } else {
            Edit { at: sleeps[i - L], before: &SLEEP_SHIPPED, after: &SLEEP_LONGER }
        };
        i += 1;
    }
    out
}

/// The x86_64 graphics libraries of API 34 to 37 (many images share a build), whose
/// waits for the host (`AddressSpaceStream::speculativeRead` and the ring's own) look 50,000,000 times before their first
/// sleep, so they spin for the whole wait: 47% of the guest's CPU in a scroll on API 36 (#5470). With these they sleep after
/// 20,000 looks. Each place is the immediate of a `cmp r64, 50000001`.
///
/// The sleeps are longer too: 50 us and then 100, not 1 and then 2, which cost more in timers than they saved (#5582). Those
/// places are the immediates of `mov qword [r64+0x150], 1`, each right after the count of looks is set to 0.
///
/// Only builds that were measured are here. API 34's Play Store image has the library of `google_apis`.
///
/// Not in [`FIXES`]: nothing is broken without them, and they were only measured on KVM, so a boot asks for them by itself
/// (`emu_avd::vendor_fix::sleeping_waits`).
pub const SLEEPING_WAITS: &[VendorFix] = &[
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "85b07a0e50ca242965619808690af90e4a85e1459df879bf72d2de2441a4d797",
        edits: &waits::<_, _, 14>(
            [0x12_c1b2, 0x12_c32c, 0x12_c740, 0x12_ca72, 0x12_cb43, 0x12_cc72, 0x12_cdc6, 0x12_cf82, 0x12_d0d6],
            [0x12_c080, 0x12_c830, 0x12_c9de, 0x12_ce82, 0x12_d18a],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 36,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "559a4a51929f46733fbed0ce12b43fc0e79cbffefe20be410dbf15955682fbe9",
        edits: &waits::<_, _, 14>(
            [0xfbd2, 0xfd4c, 0x1_0160, 0x1_0492, 0x1_0563, 0x1_0692, 0x1_07e6, 0x1_09a2, 0x1_0af6],
            [0xfaa0, 0x1_0250, 0x1_03fe, 0x1_08a2, 0x1_0baa],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    // API 35 `default`
    VendorFix {
        api: 35,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "94d4b3334edf8791b2d06f61b7cb414d8ebd366bd44b670a2c2e9e4ecff4f01a",
        edits: &waits::<_, _, 14>(
            [0x1d_640c, 0x1d_6682, 0x1d_6cc4, 0x1d_70b3, 0x1d_7394, 0x1d_7713, 0x1d_79a4, 0x1d_7c38],
            [0x1d_60f4, 0x1d_6dc5, 0x1d_6ffe, 0x1d_7132, 0x1d_742d, 0x1d_7a35],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "10c0fd900ae942d34fe212a34d2bc8783ddf1f8b97e07a65aa592f0c9d703740",
        edits: &waits::<_, _, 14>(
            [0x16_d6fc, 0x16_d972, 0x16_dfb4, 0x16_e3a3, 0x16_e684, 0x16_ea03, 0x16_ec94, 0x16_ef28],
            [0x16_d3e4, 0x16_e0b5, 0x16_e2ee, 0x16_e422, 0x16_e71d, 0x16_ed25],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 35 `google_apis`
    VendorFix {
        api: 35,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "ee178a93fe529131c208c27c1df13fe4628b7342c249b11e71ca7dce015954a4",
        edits: &waits::<_, _, 14>(
            [0x1d_5f1c, 0x1d_6192, 0x1d_67d4, 0x1d_6bc3, 0x1d_6ea4, 0x1d_7223, 0x1d_74b4, 0x1d_7748],
            [0x1d_5c04, 0x1d_68d5, 0x1d_6b0e, 0x1d_6c42, 0x1d_6f3d, 0x1d_7545],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "9e0092b738f1b0ef43d6a3860a72dc89fb11f5c5671148a2528ab84cbdf7de71",
        edits: &waits::<_, _, 14>(
            [0x16_d2ec, 0x16_d562, 0x16_dba4, 0x16_df93, 0x16_e274, 0x16_e5f3, 0x16_e884, 0x16_eb18],
            [0x16_cfd4, 0x16_dca5, 0x16_dede, 0x16_e012, 0x16_e30d, 0x16_e915],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 34 `default`: the only library with the limit there
    VendorFix {
        api: 34,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "fe838c41232531f25f2c316eba6791654c8beb5fc9b95d274dd0c80b2a712257",
        edits: &waits::<_, _, 14>(
            [0x1_2471, 0x1_26e7, 0x1_2d58, 0x1_3168, 0x1_3468, 0x1_37d4, 0x1_3a78, 0x1_3d0d],
            [0x1_2154, 0x1_2e4c, 0x1_3039, 0x1_31f2, 0x1_34f5, 0x1_3afd],
        ),
        what: "the graphics transport sleeps while it waits for the host (#5470)",
    },
    // API 34 `google_apis` and `google_apis_playstore`
    VendorFix {
        api: 34,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "4c43944afb4fb9b2975c243f37969fb9ad1e9ec14da563564ca1486c3499ac00",
        edits: &waits::<_, _, 14>(
            [0x1_2471, 0x1_26e7, 0x1_2d58, 0x1_3168, 0x1_3468, 0x1_37d4, 0x1_3a78, 0x1_3d0d],
            [0x1_2154, 0x1_2e4c, 0x1_3039, 0x1_31f2, 0x1_34f5, 0x1_3afd],
        ),
        what: "the graphics transport sleeps while it waits for the host (#5470)",
    },
    // API 37.2: `default`, `google_apis` and `google_apis_ps16k`; Wear has this one too
    VendorFix {
        api: 37,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "aa5d106ef578e823445ba4e610ad1d3061daa442dc29450795bcf4d841a72d6f",
        edits: &waits::<_, _, 14>(
            [0x4_7bdc, 0x4_7d42, 0x4_820a, 0x4_85b3, 0x4_87eb, 0x4_89c3, 0x4_8bab, 0x4_8dfd],
            [0x4_79b4, 0x4_8300, 0x4_84ee, 0x4_8642, 0x4_88b5, 0x4_8c6d],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 37,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "773841b14a97b98adb5a041cf5c98bd5e0ad9af4c2c0973af42f155ecd3587f0",
        edits: &waits::<_, _, 14>(
            [0x28_1491, 0x28_15f7, 0x28_19af, 0x28_1d68, 0x28_1fa0, 0x28_2173, 0x28_2360, 0x28_25d2],
            [0x28_1264, 0x28_1aa5, 0x28_1c9e, 0x28_1df2, 0x28_206a, 0x28_2422],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 37.0 `default` and `google_apis`
    VendorFix {
        api: 37,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "ed27e02d37dd0d325ed8cfb0bd35ef45d3169d569b85e9cf0f909e6323ece4c5",
        edits: &waits::<_, _, 14>(
            [0x4_7b0c, 0x4_7c72, 0x4_813a, 0x4_84e3, 0x4_8718, 0x4_88f3, 0x4_8ad8, 0x4_8d2d],
            [0x4_78e4, 0x4_8230, 0x4_841e, 0x4_8572, 0x4_87e2, 0x4_8b9a],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 37,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "dedc4bd3b36fe35084e8ee72787e22d1fbab9caccb14729f7825ce6d7e3133dc",
        edits: &waits::<_, _, 14>(
            [0x28_0501, 0x28_0667, 0x28_0a1f, 0x28_0dd8, 0x28_100d, 0x28_11e3, 0x28_13cd, 0x28_1632],
            [0x28_02d4, 0x28_0b15, 0x28_0d0e, 0x28_0e62, 0x28_10d7, 0x28_148f],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 36.1 `google_apis`, `google_apis_ps16k` and Automotive
    VendorFix {
        api: 36,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "7c8f81a3d32e0186f4353c968b0e4839edafe33ca88e06028d49fd83d48b3aaa",
        edits: &waits::<_, _, 11>(
            [0x1_3e6c, 0x1_3ff2, 0x1_4503, 0x1_48a3, 0x1_4abd, 0x1_4d9d],
            [0x1_3c50, 0x1_4610, 0x1_47de, 0x1_4b9e, 0x1_4e76],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "1d9d5bd20314cb477703ede24ec0f3afe15907aba0bdb9db536a8ba5c200083a",
        edits: &waits::<_, _, 11>(
            [0x16_14cc, 0x16_1652, 0x16_1a43, 0x16_1de3, 0x16_1ffd, 0x16_22dd],
            [0x16_12b0, 0x16_1b50, 0x16_1d1e, 0x16_20de, 0x16_23b6],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 37.2 Wear, whose GLES library is that of the phones
    VendorFix {
        api: 37,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "129aa4d38918998e2803c43465a6724255be02208e160e73a1e1222ee3697e12",
        edits: &waits::<_, _, 14>(
            [0x28_1381, 0x28_14e7, 0x28_189f, 0x28_1c58, 0x28_1e90, 0x28_2063, 0x28_2250, 0x28_24c2],
            [0x28_1154, 0x28_1995, 0x28_1b8e, 0x28_1ce2, 0x28_1f5a, 0x28_2312],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 36 TV and Wear, whose GLES library is that of `default`
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "63c56e45de8572178bf6669ff32080b0853bf11236e55ad0f4da4d14549a8a1a",
        edits: &waits::<_, _, 14>(
            [0x12_b4a2, 0x12_b61c, 0x12_ba30, 0x12_bd62, 0x12_be33, 0x12_bf62, 0x12_c0b6, 0x12_c272, 0x12_c3c6],
            [0x12_b370, 0x12_bb20, 0x12_bcce, 0x12_c172, 0x12_c47a],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    // API 34 Wear
    VendorFix {
        api: 34,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "64180ad163746b33a25457b2c7f9c74afca51b59a8425d20fdb5213876fc8d28",
        edits: &waits::<_, _, 14>(
            [0x17_49d1, 0x17_4c47, 0x17_52a8, 0x17_56c8, 0x17_59c8, 0x17_5d33, 0x17_5fd8, 0x17_624d],
            [0x17_46b4, 0x17_53a1, 0x17_5589, 0x17_5752, 0x17_5a55, 0x17_605d],
        ),
        what: "Vulkan sleeps while it waits for the host (#5470)",
    },
    VendorFix {
        api: 34,
        path: "/lib64/libOpenglSystemCommon.so",
        sha256: "347d35845ea90c4f1ab4068cf57d99dd9823564479b38882d829cd18fb250ce9",
        edits: &waits::<_, _, 14>(
            [0x1d_76c1, 0x1d_7937, 0x1d_7f98, 0x1d_83b8, 0x1d_86b8, 0x1d_8a23, 0x1d_8cc8, 0x1d_8f3d],
            [0x1d_73a4, 0x1d_8091, 0x1d_8279, 0x1d_8442, 0x1d_8745, 0x1d_8d4d],
        ),
        what: "GLES sleeps while it waits for the host (#5470)",
    },
];

const EXTENSION_LISTS_WHAT: &str = "Vulkan: a thread is never told of a list of extensions that another thread is still filling (#6310)";

/// `je` by `rel`, as shipped.
const fn je(rel: i32) -> [u8; 6] {
    let r = rel.to_le_bytes();
    [0x0f, 0x84, r[0], r[1], r[2], r[3]]
}
/// The same jump, always taken: `jmp`, a byte shorter so `rel` is one more, and a `nop`.
const fn jmp(rel: i32) -> [u8; 6] {
    let r = (rel + 1).to_le_bytes();
    [0xe9, r[0], r[1], r[2], r[3], 0x90]
}

/// `b.eq` by `rel` bytes, as an arm64 driver ships it.
const fn b_eq(rel: u32) -> [u8; 4] {
    words([0x5400_0000 | (rel / 4) << 5])
}
/// The same jump, always taken: `b`.
const fn b(rel: u32) -> [u8; 4] {
    words([0x1400_0000 | (rel / 4)])
}

/// The x86_64 Vulkan drivers of API 35 and 36, which keep the host's lists of extensions, the instance's and the device's, once per process and without
/// a lock: a list is given its size, then filled after a round trip to the renderer, and filled only while it is empty. A thread that asks in between
/// reads blank entries and is told there is no swapchain, which takes down apps that start graphics on two threads at once (Google Maps, #6310). With
/// these edits every call fills the list itself before it reads it. Two threads that both find it empty at the same moment still size it at once, as
/// shipped, which is rare.
///
/// Not in [`FIXES`]: on an EROFS vendor the change is made where the file is, so a boot asks for these by itself
/// (`emu_avd::vendor_fix::extension_lists`).
pub const EXTENSION_LISTS: &[VendorFix] = &[
    // API 36 `default`, `google_apis` and `google_apis_playstore`
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "85b07a0e50ca242965619808690af90e4a85e1459df879bf72d2de2441a4d797",
        edits: &[
            Edit { at: 0x6_bcc0, before: &je(0x440), after: &jmp(0x440) },
            Edit { at: 0x6_c292, before: &je(0x316), after: &jmp(0x316) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 36 TV and Wear
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "63c56e45de8572178bf6669ff32080b0853bf11236e55ad0f4da4d14549a8a1a",
        edits: &[
            Edit { at: 0x6_b4e0, before: &je(0x440), after: &jmp(0x440) },
            Edit { at: 0x6_bab2, before: &je(0x316), after: &jmp(0x316) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 36 36.1 `google_apis`
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "1d9d5bd20314cb477703ede24ec0f3afe15907aba0bdb9db536a8ba5c200083a",
        edits: &[
            Edit { at: 0x9_3fc0, before: &je(0x420), after: &jmp(0x420) },
            Edit { at: 0x9_4561, before: &je(0x523), after: &jmp(0x523) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 `default`
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "10c0fd900ae942d34fe212a34d2bc8783ddf1f8b97e07a65aa592f0c9d703740",
        edits: &[
            Edit { at: 0xb_d5f0, before: &je(0x414), after: &jmp(0x414) },
            Edit { at: 0xb_dbad, before: &je(0x2dd), after: &jmp(0x2dd) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 `google_apis` and `google_apis_playstore`
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "9e0092b738f1b0ef43d6a3860a72dc89fb11f5c5671148a2528ab84cbdf7de71",
        edits: &[
            Edit { at: 0xb_d780, before: &je(0x414), after: &jmp(0x414) },
            Edit { at: 0xb_dd3d, before: &je(0x2dd), after: &jmp(0x2dd) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
];

/// [`EXTENSION_LISTS`] for the arm64 drivers, which have the same source and the same race: the check that skips the filling code when a list isn't
/// empty (`b.eq`) becomes a jump to it (`b`).
pub const EXTENSION_LISTS_ARM64: &[VendorFix] = &[
    // API 36 `default`, `google_apis`, `google_apis_playstore`, their 16 KB page and tablet images, and ATD
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "0ce6ce18138d0f22e067869fe1f02bd29f54ef80b6d6c5ccb6680dcb3b6cf61b",
        edits: &[
            Edit { at: 0x6_e71c, before: &b_eq(0x3a8), after: &b(0x3a8) },
            Edit { at: 0x6_ec48, before: &b_eq(0x2f4), after: &b(0x2f4) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 36 TV and Wear
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "0a6d875edf5b585fab5dd4c2d6cc63fd76d6859dbf05e98d531e1bfa03ee9805",
        edits: &[
            Edit { at: 0x6_e204, before: &b_eq(0x3a8), after: &b(0x3a8) },
            Edit { at: 0x6_e730, before: &b_eq(0x2f4), after: &b(0x2f4) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 36 AI glasses
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "6c1772ea595e69ac69d566ba83ebbc6d4490823ac8c0c02b3f69e55feb5ce07e",
        edits: &[
            Edit { at: 0x7_271c, before: &b_eq(0x3a8), after: &b(0x3a8) },
            Edit { at: 0x7_2c48, before: &b_eq(0x2f4), after: &b(0x2f4) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 36 36.1 (`google_apis`, `google_apis_playstore`, Wear and Automotive)
    VendorFix {
        api: 36,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "0a5fb8ef58e1a371cd6f57a5229a6f44ff5476bf72d8be21acaeadb8a54aa444",
        edits: &[
            Edit { at: 0x9_f08c, before: &b_eq(0x398), after: &b(0x398) },
            Edit { at: 0x9_f5a8, before: &b_eq(0x520), after: &b(0x520) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 `default`, ATD and `google_apis_playstore` extension 14
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "f152208e8ac1d3bdbfed4b379f2926860b3ff81b7d0fb05e89b885e92f9b7765",
        edits: &[
            Edit { at: 0xb_f72c, before: &b_eq(0x3ac), after: &b(0x3ac) },
            Edit { at: 0xb_fc64, before: &b_eq(0x2a0), after: &b(0x2a0) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 `google_apis`, `google_apis_playstore` and their 16 KB page images
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "a0d60a87dd2bb827195dfaaa42b878c37c99d385bba326c5e06bf616cd43134d",
        edits: &[
            Edit { at: 0xb_f86c, before: &b_eq(0x3ac), after: &b(0x3ac) },
            Edit { at: 0xb_fda4, before: &b_eq(0x2a0), after: &b(0x2a0) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 tablets and `google_apis` extension 15
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "a212911bf281a52d8165093a6a36c6ebe87bbb5ff8a07ab1fc89ce9e7330a5a0",
        edits: &[
            Edit { at: 0xb_f86c, before: &b_eq(0x3ac), after: &b(0x3ac) },
            Edit { at: 0xb_fda4, before: &b_eq(0x2a0), after: &b(0x2a0) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
    // API 35 Wear and Automotive
    VendorFix {
        api: 35,
        path: "/lib64/hw/vulkan.ranchu.so",
        sha256: "0bd80cb6d74b67dcfa4b9d19e5193c904858d25d9b80d23145d9d64ce6bda00c",
        edits: &[
            Edit { at: 0x6_e080, before: &b_eq(0x3c8), after: &b(0x3c8) },
            Edit { at: 0x6_e5c4, before: &b_eq(0x2fc), after: &b(0x2fc) },
        ],
        what: EXTENSION_LISTS_WHAT,
    },
];

/// What the fixes in [`WRIST_TILT`] do.
const WRIST_TILT_WHAT: &str = "sensors: the wrist tilt sensor starts instead of ending the sensor service (#5447)";
const SENSORS_HAL: &str = "/lib64/hw/android.hardware.sensors@2.1-impl.ranchu.so";

/// `mov dword ptr [rbx+16], 1.0f`, then `jmp` by `rel`.
const fn x86_tilt(rel: i32) -> [u8; 12] {
    let r = rel.to_le_bytes();
    [0xc7, 0x43, 0x10, 0x00, 0x00, 0x80, 0x3f, 0xe9, r[0], r[1], r[2], r[3]]
}
const A64_IS_TILT: u32 = 0x7100_68bf; // cmp  w5, #26                 w5: the sensor's type
const A64_ONE: u32 = 0x1e2e_1000; // fmov s0, #1.0

/// The sensors HAL of Wear OS 34, 35 and 36, which ends its own process when an app or Android itself turns the wrist tilt
/// sensor on (#5447): `MultihalSensors::activationOnChangeSensorEvent` makes the first event of each sensor that reports
/// changes, and calls `__android_log_assert` for a type it has no case for, which `WRIST_TILT_GESTURE` (26) is. Android
/// turns it on as the screen goes off or on, so the service restarts each time. Google's own builds have the case from
/// Wear OS 36.1 on (value 1.0, sent as any other event), and these edits add the same: on x86_64 as the entry of type 26
/// in the `switch`'s table, on arm64 as one more compare. The new code is in the padding after the last of the executable
/// segment (in Wear OS 34 x86_64, after the function). Wear OS 33's HAL has no such check.
///
/// Not in [`FIXES`]: arm64's API 36 build is also the phones', which don't have the sensor and need no change, so only a
/// boot that has it asks for them (`emu_avd::vendor_fix::for_image`).
pub const WRIST_TILT: &[VendorFix] = &[
    // Wear OS 34 x86_64
    VendorFix {
        api: 34,
        path: SENSORS_HAL,
        sha256: "e8ccd68e4445621fabb98bcfdf762d60748b9b9394b00088e75146c05d942a22",
        edits: &[
            Edit { at: 0x4460, before: &0x5e1a_i32.to_le_bytes(), after: &0x5e66_i32.to_le_bytes() },
            // In the file 0x1000 before its address, 0xa272.
            Edit { at: 0x9272, before: &[0xcc; 12], after: &x86_tilt(-0x6c) },
        ],
        what: WRIST_TILT_WHAT,
    },
    // Wear OS 34 arm64: the nop is one of the instructions before the `switch`'s jump.
    VendorFix {
        api: 34,
        path: SENSORS_HAL,
        sha256: "c7c94d799c8ea7ab3ab6f235259236efa01d05e2de58ee7e1817c2217189083b",
        edits: &[
            Edit { at: 0x970c, before: &words::<1, 4>([0xd503_201f]), after: &words::<1, 4>([0x1400_17c9]) },
            Edit {
                at: 0xf630,
                before: &[0; 20],
                after: &words::<5, 20>([
                    A64_IS_TILT,
                    0x54fd_06e1, // b.ne 0x9710                   on to the switch
                    A64_ONE,
                    0x2a01_03e9, // mov  w9, w1                   the sensor's handle, as the switch has it
                    0x17ff_e84d, // b    0x9774                   store the value
                ]),
            },
        ],
        what: WRIST_TILT_WHAT,
    },
    // Wear OS 35 x86_64
    VendorFix {
        api: 35,
        path: SENSORS_HAL,
        sha256: "dbe1293d0e38bd8675ae013bad8493c5064f584d9a42ef1155e124ffa4f59179",
        edits: &[
            Edit { at: 0x42c8, before: &0x620d_i32.to_le_bytes(), after: &0xc06c_i32.to_le_bytes() },
            Edit { at: 0x1_02e0, before: &[0; 12], after: &x86_tilt(-0x5e84) },
        ],
        what: WRIST_TILT_WHAT,
    },
    // Wear OS 35 arm64: the last compare's `b.ne` to the assert.
    VendorFix {
        api: 35,
        path: SENSORS_HAL,
        sha256: "1cdd43d9a565f339f417c2bc324dbd3491440746484ce0aa11d9baa3c744f04a",
        edits: &[
            Edit { at: 0xa028, before: &words::<1, 4>([0x5400_0361]), after: &words::<1, 4>([0x5402_9f41]) },
            Edit {
                at: 0xf410,
                before: &[0; 16],
                after: &words::<4, 16>([
                    A64_IS_TILT,
                    0x54fd_6401, // b.ne 0xa094                   the assert
                    A64_ONE,
                    0x17ff_eb17, // b    0xa078                   store the value
                ]),
            },
        ],
        what: WRIST_TILT_WHAT,
    },
    // Wear OS 36 x86_64
    VendorFix {
        api: 36,
        path: SENSORS_HAL,
        sha256: "6ddd8878826a546cc1d7e74716f226c8cbd3c7cd72b2b347a3bec681f3674d50",
        edits: &[
            Edit { at: 0x42c8, before: &0x624d_i32.to_le_bytes(), after: &0xc11c_i32.to_le_bytes() },
            Edit { at: 0x1_0390, before: &[0; 12], after: &x86_tilt(-0x5ef4) },
        ],
        what: WRIST_TILT_WHAT,
    },
    // Wear OS 36 arm64
    VendorFix {
        api: 36,
        path: SENSORS_HAL,
        sha256: "f3258a424f2dcaafa755d6be2095c28ebbb16c8d511a9c578773d2fb718a559b",
        edits: &[
            Edit { at: 0x9f94, before: &words::<1, 4>([0x5400_0361]), after: &words::<1, 4>([0x5402_9ce1]) },
            Edit {
                at: 0xf330,
                before: &[0; 16],
                after: &words::<4, 16>([
                    A64_IS_TILT,
                    0x54fd_6661, // b.ne 0xa000                   the assert
                    A64_ONE,
                    0x17ff_eb2a, // b    0x9fe4                   store the value
                ]),
            },
        ],
        what: WRIST_TILT_WHAT,
    },
];

/// The fixes every image is looked at for.
pub const FIXES: &[VendorFix] = &[
    ALLOCATOR_YV12_API35,
    ALLOCATOR_YV12_XR34,
    ALLOCATOR_YV12_API35_X86,
    ALLOCATOR_YV12_CAR34_X86,
    YV12_COLORS_API34_X86,
    YV12_COLORS_WEAR34_X86,
    FENCE_WAIT_API34_X86,
    FENCE_WAIT_WEAR34_X86,
    FENCE_WAIT_API35_X86,
];

/// The fixes for images of API level `api`: whether a boot reads the vendor partition at all.
pub fn for_api(api: Option<u32>) -> impl Iterator<Item = &'static VendorFix> {
    FIXES.iter().filter(move |f| Some(f.api) == api)
}

/// The writes that apply `fix` to `contents` (the file as the image has it): (byte offset in the
/// file, bytes). None when the file isn't the build the fix is for, or already differs where it
/// would change it; then it is left alone.
pub fn edits(fix: &VendorFix, contents: &[u8]) -> Option<Vec<(u64, Vec<u8>)>> {
    let sha: String = Sha256::digest(contents).iter().map(|b| format!("{b:02x}")).collect();
    if sha != fix.sha256 {
        return None;
    }
    let mut out = Vec::new();
    for e in fix.edits {
        let at = usize::try_from(e.at).ok()?;
        if e.before.len() != e.after.len() || contents.get(at..at.checked_add(e.before.len())?)? != e.before {
            return None;
        }
        out.push((e.at, e.after.to_vec()));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The target of an A64 `b` (or `b.cond`, `cond`) at `pc`.
    fn branch_target(pc: u64, word: u32) -> Option<u64> {
        let (imm, bits) = match word >> 26 {
            0b000101 => (word & 0x03ff_ffff, 26),
            _ if word >> 24 == 0x54 => ((word >> 5) & 0x7_ffff, 19),
            _ => return None,
        };
        let signed = (i64::from(imm) << (64 - bits)) >> (64 - bits);
        Some(pc.wrapping_add_signed(signed * 4))
    }

    fn word(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().expect("4 bytes"))
    }

    #[test]
    fn the_allocator_fix_jumps_to_the_padding_and_back_where_the_loop_starts() {
        let jump = word(&JUMP_BEFORE, 0);
        let loop_start = branch_target(JUMP_AT, jump).expect("the original is a b");
        assert_eq!(loop_start, 0x48e0);
        assert_eq!(branch_target(JUMP_AT, word(&JUMP_AFTER, 0)), Some(CAVE_AT));
        // The cave's b.ne skips just the store; its last b goes where the original went.
        let ne = CAVE_AT + 12;
        assert_eq!(branch_target(ne, word(&CAVE_AFTER, 3)), Some(ne + 8));
        assert_eq!(word(&CAVE_AFTER, 3) & 0xf, 1, "ne");
        assert_eq!(branch_target(CAVE_AT + 20, word(&CAVE_AFTER, 5)), Some(loop_start));
        // mov/movk build 'YV12', which is both the HAL format and DRM_FORMAT_YVU420.
        let (lo, hi) = ((word(&CAVE_AFTER, 0) >> 5) & 0xffff, (word(&CAVE_AFTER, 1) >> 5) & 0xffff);
        assert_eq!(hi << 16 | lo, u32::from_le_bytes(*b"YV12"));
        // The store goes to the slot the original code stored the YU12-or-0 fourcc in.
        assert_eq!((word(&CAVE_AFTER, 4) >> 10) & 0xfff, 0x1c / 4);
        assert_eq!(CAVE_AFTER.len(), CAVE_BEFORE.len());
    }

    #[test]
    fn the_wrist_tilt_fixes_go_through_their_new_code_and_back() {
        let int = |b: &[u8]| i64::from(i32::from_le_bytes(b.try_into().expect("4 bytes")));
        // (the switch's table or the replaced instruction, the new code's address, where another type goes on, where the tilt does)
        let builds: [(u64, u64, Option<u64>, u64); 6] = [
            (0x440c, 0xa272, None, 0xa212),
            (0x970c, 0xf630, Some(0x9710), 0x9774),
            (0x4274, 0x1_02e0, None, 0xa468),
            (0xa028, 0xf410, Some(0xa094), 0xa078),
            (0x4274, 0x1_0390, None, 0xa4a8),
            (0x9f94, 0xf330, Some(0xa000), 0x9fe4),
        ];
        assert_eq!(WRIST_TILT.len(), builds.len());
        for (fix, (from, cave, other, store)) in WRIST_TILT.iter().zip(builds) {
            let [enter, code] = fix.edits else { panic!("two edits: {fix:?}") };
            assert_eq!(enter.before.len(), enter.after.len());
            assert_eq!(code.before.len(), code.after.len());
            assert_eq!(cave / 4096, (cave + code.after.len() as u64 - 1) / 4096, "one page");
            if let Some(other) = other {
                assert_eq!((enter.at, code.at), (from, cave));
                assert_eq!(branch_target(from, word(enter.after, 0)), Some(cave));
                assert_eq!(word(code.after, 0), 0x7100_001f | 26 << 10 | 5 << 5, "cmp w5, #26");
                assert_eq!(word(code.after, 1) & 0xf, 1, "ne");
                assert_eq!(branch_target(cave + 4, word(code.after, 1)), Some(other));
                // Where the shipped branch went, or for the nop the instruction after it.
                assert_eq!(branch_target(from, word(enter.before, 0)).unwrap_or(from + 4), other);
                let last = code.after.len() / 4 - 1;
                assert_eq!(word(code.after, 2), 0x1e20_1000 | 0x70 << 13, "fmov s0, #1.0");
                if last == 4 {
                    assert_eq!(word(code.after, 3), 0x2a00_03e0 | 1 << 16 | 9, "mov w9, w1");
                }
                assert_eq!(branch_target(cave + last as u64 * 4, word(code.after, last)), Some(store));
            } else {
                // The table starts at type 5, and its entries are from its own start.
                assert_eq!(enter.at, from + (26 - 5) * 4);
                assert_eq!(from.wrapping_add_signed(int(enter.after)), cave);
                assert_eq!(code.after[..3], [0xc7, 0x43, 0x10]);
                assert_eq!(code.after[3..7], 1.0f32.to_le_bytes());
                assert_eq!((code.after[7], (cave + 12).wrapping_add_signed(int(&code.after[8..]))), (0xe9, store));
            }
        }
    }

    #[test]
    fn the_cave_sits_inside_one_page_past_the_text_and_stays_in_it() {
        const PAGE: u64 = 4096;
        let end = CAVE_AT + CAVE_AFTER.len() as u64;
        // The segment's end (`p_offset + p_filesz`) is where `.text` ends, short of the cave; what
        // makes the cave executable is the 4K page the segment maps up to its next boundary.
        assert_eq!(CAVE_AT / PAGE, (end - 1) / PAGE, "the cave doesn't cross into the next page");
        assert!(end <= CAVE_AT.div_ceil(PAGE) * PAGE, "it ends by the page's boundary: {end:#x}");
        assert_eq!(CAVE_AT % 4, 0, "instruction aligned");
    }

    #[test]
    fn the_xr34_fix_stores_as_before_then_yv12_for_yv12_and_returns_after_the_store() {
        // The jump replaces the store and lands on the cave; the cave's first word is that store.
        assert_eq!(branch_target(XR34_STORE_AT, word(&XR34_STORE_AFTER, 0)), Some(XR34_CAVE_AT));
        assert_eq!(word(&XR34_CAVE_AFTER, 0), word(&XR34_STORE_BEFORE, 0));
        // str w8, [sp, #0x14]: the slot the handle's fourcc is loaded from.
        let store = word(&XR34_STORE_BEFORE, 0);
        assert_eq!((store >> 10) & 0xfff, 0x14 / 4);
        assert_eq!((store >> 5) & 0x1f, 31, "sp");
        assert_eq!(store & 0x1f, 8, "w8");
        let (lo, hi) = ((word(&XR34_CAVE_AFTER, 1) >> 5) & 0xffff, (word(&XR34_CAVE_AFTER, 2) >> 5) & 0xffff);
        assert_eq!(hi << 16 | lo, u32::from_le_bytes(*b"YV12"));
        // cmp w25, w8: subs wzr with w25 and w8.
        let cmp = word(&XR34_CAVE_AFTER, 3);
        assert_eq!(((cmp >> 16) & 0x1f, (cmp >> 5) & 0x1f, cmp & 0x1f), (8, 25, 31));
        let ne = XR34_CAVE_AT + 16;
        assert_eq!(branch_target(ne, word(&XR34_CAVE_AFTER, 4)), Some(ne + 8));
        assert_eq!(word(&XR34_CAVE_AFTER, 4) & 0xf, 1, "ne");
        assert_eq!(word(&XR34_CAVE_AFTER, 5), store);
        assert_eq!(branch_target(XR34_CAVE_AT + 24, word(&XR34_CAVE_AFTER, 6)), Some(XR34_STORE_AT + 4));
        // The cave stays in the 4K page the executable segment (0x10000 + 0x2c00) ends in.
        let end = XR34_CAVE_AT + XR34_CAVE_AFTER.len() as u64;
        assert_eq!(XR34_CAVE_AT / 4096, (end - 1) / 4096);
        const { assert!(XR34_CAVE_AT >= 0x1_2c00, "past the segment's file size") };
        assert_eq!(XR34_CAVE_AFTER.len(), XR34_CAVE_BEFORE.len());
    }

    #[test]
    fn the_x86_fix_jumps_to_the_padding_and_back_after_the_store() {
        // The target of an `e9 rel32` at `i` in `code`, which is at `base`.
        let jmp = |base: u64, code: &[u8], i: usize| {
            assert_eq!(code[i], 0xe9);
            let rel = i32::from_le_bytes(code[i + 1..i + 5].try_into().expect("4 bytes"));
            (base + i as u64 + 5).wrapping_add_signed(i64::from(rel))
        };
        assert_eq!(jmp(X86_JUMP_AT, &X86_JUMP_AFTER, 0), X86_CAVE_AT);
        assert_eq!(jmp(X86_CAVE_AT, &X86_CAVE_AFTER, 22), X86_JUMP_AT + X86_JUMP_BEFORE.len() as u64);
        // The cave makes the two instructions the jump replaced, the store last.
        assert_eq!(X86_CAVE_AFTER[..3], X86_JUMP_BEFORE[..3]);
        assert_eq!(X86_CAVE_AFTER[18..22], X86_JUMP_BEFORE[3..]);
        // The jne skips just the mov.
        assert_eq!((X86_CAVE_AFTER[11], X86_CAVE_AFTER[12]), (0x75, 5));
        assert_eq!((X86_CAVE_AFTER[13], &X86_CAVE_AFTER[14..18]), (0xb9, b"YV12".as_slice()));
        // It stays in the 4K page the executable segment ends in.
        assert_eq!(X86_CAVE_AT / 4096, (X86_CAVE_AT + X86_CAVE_AFTER.len() as u64 - 1) / 4096);
    }

    #[test]
    fn the_car34_fix_goes_through_the_gap_between_two_functions_and_back() {
        let (test, rest) = (&X86_CAR_TEST_AFTER, &X86_CAR_REST_AFTER);
        let rel = |code: &[u8]| i64::from(i32::from_le_bytes(code.try_into().expect("4 bytes")));
        let end = X86_CAR_TEST_AT + test.len() as u64;
        assert_eq!((test[8], test[9]), (0x0f, 0x85), "jne");
        assert_eq!(end.wrapping_add_signed(rel(&test[10..])), X86_CAR_REST_AT);
        assert_eq!(rest[10], 0xe9, "jmp");
        assert_eq!((X86_CAR_REST_AT + rest.len() as u64).wrapping_add_signed(rel(&rest[11..])), end);
        // `dec bh` takes one from the second byte, which makes YV12 the fourcc the shipped code has for 0x23.
        assert_eq!(&test[1..5], b"YV12");
        assert_eq!([test[1], test[2] - 1, test[3], test[4]], X86_CAR_TEST_BEFORE[7..11]);
        // Both compare with 0x23 alike, and the je skips just the xor.
        assert_eq!(rest[2..6], X86_CAR_TEST_BEFORE[2..6]);
        assert_eq!((rest[6], rest[7]), (0x74, 2));
    }

    #[test]
    fn the_api_34_color_fix_swaps_for_yv12_without_a_fourcc_and_leaves_by_the_same_doors() {
        let rel32 = |code: &[u8]| i64::from(i32::from_le_bytes(code.try_into().expect("4 bytes")));
        // The offsets, from the first byte: the shipped code's "done", its test for 'NV21' right after these bytes, and its swap,
        // which the driver's own `je` from that test names (0x1b bytes on from the test's end in both drivers).
        for (b, a, nv21_je_end, cmp, wear) in
            [(&X86_SWAP_BEFORE, &X86_SWAP_AFTER, 26, 4..12, false), (&X86_WEAR_SWAP_BEFORE, &X86_WEAR_SWAP_AFTER, 26, 4..11, true)]
        {
            let done = 8 + rel32(&b[4..8]);
            assert_eq!(19 + rel32(&b[15..19]), done, "both of the shipped tests leave for the same place");
            assert_eq!((a[..2].to_vec(), a[2], 4 + a[3]), (b[..2].to_vec(), 0x75, 19), "a fourcc: on to the 'NV21' test");
            assert_eq!(&a[cmp.end - 4..cmp.end], b"YV12");
            let je = cmp.end;
            assert_eq!((a[je], je + 2 + usize::from(a[je + 1])), (0x74, nv21_je_end + 0x1b), "swap");
            assert_eq!((a[je + 2], (je + 7) as i64 + rel32(&a[je + 3..je + 7])), (0xe9, done));
            assert_eq!(a[je + 7..], if wear { vec![0x90] } else { vec![] });
        }
        assert_eq!(X86_SWAP_AFTER[4..8], [0x81, 0x7c, 0x24, 0x0c], "the format AHardwareBuffer_describe wrote");
        assert_eq!(X86_WEAR_SWAP_AFTER[4..7], [0x41, 0x81, 0xfc], "r12d");
    }

    /// The deadline the two versions of the driver's code compute, `now` and `timeout` in
    /// microseconds: (tv_sec, tv_nsec).
    fn deadlines(now: i64, timeout: u64) -> [(i64, i64); 2] {
        let (sec, usec) = (now / 1_000_000, now % 1_000_000);
        let sum = usec.wrapping_add_unsigned(timeout);
        let before = (sec + i64::from(usec > sum), sum.wrapping_mul(1000));
        let total = usec as u64 + timeout;
        [before, (sec + (total / 1_000_000) as i64, (total % 1_000_000) as i64 * 1000)]
    }

    #[test]
    fn the_fence_waits_deadline_is_valid_and_ahead_where_the_shipped_one_goes_negative() {
        // No timeout, from 0.929 s into a second: the driver takes the time waited off the timeout.
        let (start, forever) = (1_000_929_000i64, u64::MAX / 1000);
        let at = |waited: u32| deadlines(start + i64::from(waited), forever - u64::from(waited));
        let [early, fixed] = at(50_000);
        assert!(early.0 == 1000 && (0..1_000_000_000).contains(&early.1), "already past, but valid: {early:?}");
        assert!(fixed.0 > 1_000_000_000 && (0..1_000_000_000).contains(&fixed.1), "{fixed:?}");
        let [late, fixed] = at(93_000);
        assert!(late.1 < 0, "the second changed: refused, the mutex kept: {late:?}");
        assert!(fixed.0 > 1_000_000_000 && (0..1_000_000_000).contains(&fixed.1), "{fixed:?}");
        // A short timeout inside the second is the same in both; one across it is only right fixed.
        assert_eq!(deadlines(5_100_000, 200_000), [(5, 300_000_000); 2]);
        assert_eq!(deadlines(5_900_000, 200_000), [(5, 1_100_000_000), (6, 100_000_000)]);
    }

    #[test]
    fn the_fence_wait_fix_stays_in_the_code_it_replaces() {
        let (b, a) = (&X86_DEADLINE_BEFORE, &X86_DEADLINE_AFTER);
        assert_eq!(b.len(), a.len());
        // Both load tv_usec first and store tv_nsec from rax, the fix before its nop.
        assert_eq!(a[..5], b[..5]);
        assert_eq!(a[29..34], b[32..]);
        assert_eq!(a[34..], [0x0f, 0x1f, 0x00], "nop");
        // `mov ecx, imm32` holds the microseconds in a second, both `imul`s the nanoseconds in one.
        assert_eq!((a[10], u32::from_le_bytes(a[11..15].try_into().expect("4 bytes"))), (0xb9, 1_000_000));
        assert_eq!(u32::from_le_bytes(a[25..29].try_into().expect("4 bytes")), 1000);
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().expect("4 bytes")), 1000);
    }

    #[test]
    fn the_sleeping_waits_change_only_the_limit_and_the_sleep_and_are_no_ones_fix() {
        assert_eq!((LOOKS_SHIPPED, LOOKS_SOON), ([0x81, 0xf0, 0xfa, 0x02], [0x21, 0x4e, 0, 0]));
        assert_eq!((SLEEP_SHIPPED, SLEEP_LONGER), ([1, 0, 0, 0], [50, 0, 0, 0]));
        for fix in SLEEPING_WAITS {
            let limits = fix.edits.iter().take_while(|e| e.before == LOOKS_SHIPPED).count();
            let (looks, sleeps) = fix.edits.split_at(limits);
            assert!(matches!((looks.len(), sleeps.len()), (9, 5) | (8, 6) | (6, 5)), "{} of {}", fix.path, fix.api);
            assert!(looks.iter().all(|e| e.before == LOOKS_SHIPPED && e.after == LOOKS_SOON));
            assert!(sleeps.iter().all(|e| e.before == SLEEP_SHIPPED && e.after == SLEEP_LONGER));
            let mut at: Vec<u64> = fix.edits.iter().map(|e| e.at).collect();
            at.sort_unstable();
            assert!(at.windows(2).all(|w| w[0] + 4 <= w[1]), "none over another");
            assert!(!FIXES.contains(fix), "a boot asks for these by themselves");
        }
    }

    #[test]
    fn the_arm64_extension_list_fixes_make_the_two_branches_to_the_filling_code_unconditional() {
        assert_eq!(EXTENSION_LISTS_ARM64.len(), 8);
        for fix in EXTENSION_LISTS_ARM64 {
            assert_eq!(fix.edits.len(), 2, "the instance's list and the device's");
            for e in fix.edits {
                let word = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("4 bytes"));
                let (before, after) = (word(e.before), word(e.after));
                // `b.eq` (condition 0) before, `b` after, to the same place.
                assert_eq!((before & 0xff00_001f, after & 0xfc00_0000, e.at % 4), (0x5400_0000, 0x1400_0000, 0));
                assert_eq!((before >> 5) & 0x7_ffff, after & 0x03ff_ffff);
            }
            assert!(!FIXES.contains(fix), "a boot asks for these by themselves");
            assert!(!EXTENSION_LISTS.iter().any(|x86| x86.sha256 == fix.sha256));
        }
        // The words themselves, of the API 36 driver.
        assert_eq!(
            EXTENSION_LISTS_ARM64[0].edits[0],
            Edit { at: 0x6_e71c, before: &[0x40, 0x1d, 0x00, 0x54], after: &[0xea, 0x00, 0x00, 0x14] }
        );
    }

    #[test]
    fn the_extension_list_fixes_make_the_two_jumps_to_the_filling_code_unconditional() {
        assert_eq!(EXTENSION_LISTS.len(), 5);
        for fix in EXTENSION_LISTS {
            assert_eq!(fix.edits.len(), 2, "the instance's list and the device's");
            for e in fix.edits {
                assert_eq!((e.before[..2].to_vec(), e.after[0], e.after[5]), (vec![0x0f, 0x84], 0xe9, 0x90));
                // The same target: a `je` ends 6 bytes on, the `jmp` 5.
                let rel = |b: &[u8]| i32::from_le_bytes(b.try_into().expect("4 bytes"));
                assert_eq!(6 + rel(&e.before[2..]), 5 + rel(&e.after[1..5]));
            }
            assert!(!FIXES.contains(fix), "a boot asks for these by themselves");
        }
    }

    #[test]
    fn a_fix_applies_only_to_its_build_and_its_api_level() {
        let contents: Vec<u8> = (0..64u8).collect();
        const BEFORE: [u8; 2] = [8, 9];
        const AFTER: [u8; 2] = [0xaa, 0xbb];
        let sha: String = Sha256::digest(&contents).iter().map(|b| format!("{b:02x}")).collect();
        let sha: &'static str = Box::leak(sha.into_boxed_str());
        let fix = VendorFix { api: 35, path: "/bin/x", sha256: sha, edits: &[Edit { at: 8, before: &BEFORE, after: &AFTER }], what: "x" };
        assert_eq!(edits(&fix, &contents), Some(vec![(8, AFTER.to_vec())]));
        // Another build (one byte differs), and a file shorter than an edit.
        let mut other = contents.clone();
        other[0] = 0xff;
        assert_eq!(edits(&fix, &other), None);
        assert_eq!(edits(&ALLOCATOR_YV12_API35, &contents), None, "not the allocator");
        // Bytes that don't match where it would write (same hash is impossible; a fix whose
        // `before` is wrong is refused rather than written).
        const WRONG: [u8; 2] = [0, 0];
        let wrong = VendorFix { edits: &[Edit { at: 8, before: &WRONG, after: &AFTER }], ..fix };
        assert_eq!(edits(&wrong, &contents), None);
        let past = VendorFix { edits: &[Edit { at: 63, before: &BEFORE, after: &AFTER }], ..fix };
        assert_eq!(edits(&past, &contents), None);
        // Only API 34 and 35 images are read for the fixes.
        assert_eq!(for_api(Some(35)).collect::<Vec<_>>(), vec![&ALLOCATOR_YV12_API35, &ALLOCATOR_YV12_API35_X86, &FENCE_WAIT_API35_X86]);
        assert_eq!(
            for_api(Some(34)).collect::<Vec<_>>(),
            vec![
                &ALLOCATOR_YV12_XR34,
                &ALLOCATOR_YV12_CAR34_X86,
                &YV12_COLORS_API34_X86,
                &YV12_COLORS_WEAR34_X86,
                &FENCE_WAIT_API34_X86,
                &FENCE_WAIT_WEAR34_X86
            ]
        );
        assert_eq!(for_api(Some(36)).count(), 0);
        assert_eq!(for_api(Some(33)).count(), 0);
        assert_eq!(for_api(None).count(), 0);
    }
}
