//! Throwaway spike for #1063: does VideoToolbox decode VP9 (and H.264) here, and how long does a
//! seek take? Not product code; the numbers go in the design's Findings.
//!
//! ```text
//! cargo run -p simee-coresim --release --example vt_seek -- probe
//! cargo run -p simee-coresim --release --example vt_seek -- bench <file.ivf|file.h264> [seeks] [seed]
//! ```
//!
//! VP9 is read from IVF (`ffmpeg -i x.webm -c copy -f ivf x.ivf`: the WebM's frames unchanged) and
//! H.264 from Annex B with access unit delimiters (`x264-params aud=1`, `-bsf h264_mp4toannexb`),
//! so the example needs no demuxer. Frames are held in memory; a seek is "decode from the keyframe
//! at or before the target through the target", timed from the first submit to the target's
//! callback, on one persistent session (the player's decoder thread).

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = spike::main() {
        eprintln!("vt_seek: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("vt_seek: macOS only");
}

#[cfg(target_os = "macos")]
mod spike {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
    use std::time::Instant;

    type OSStatus = i32;
    type CFTypeRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    type DecompressionOutput = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, *mut c_void, CMTime, CMTime);

    #[repr(C)]
    struct CallbackRecord {
        callback: DecompressionOutput,
        refcon: *mut c_void,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const u8, encoding: u32) -> CFTypeRef;
        fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: isize) -> CFTypeRef;
        fn CFDictionaryCreate(
            alloc: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFTypeRef;
        fn CFBooleanGetValue(b: CFTypeRef) -> u8;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
    }

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMVideoFormatDescriptionCreate(
            alloc: CFTypeRef,
            codec: u32,
            width: i32,
            height: i32,
            extensions: CFTypeRef,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
            alloc: CFTypeRef,
            count: usize,
            sets: *const *const u8,
            sizes: *const usize,
            nal_header_len: i32,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMBlockBufferCreateWithMemoryBlock(
            alloc: CFTypeRef,
            block: *mut c_void,
            block_len: usize,
            block_alloc: CFTypeRef,
            custom: *const c_void,
            offset: usize,
            len: usize,
            flags: u32,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMBlockBufferReplaceDataBytes(src: *const c_void, dest: *mut c_void, offset: usize, len: usize) -> OSStatus;
        fn CMSampleBufferCreateReady(
            alloc: CFTypeRef,
            data: *mut c_void,
            format: *mut c_void,
            samples: isize,
            timings: isize,
            timing: *const c_void,
            sizes: isize,
            size: *const usize,
            out: *mut *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
        fn VTRegisterSupplementalVideoDecoderIfAvailable(codec: u32);
        fn VTDecompressionSessionCreate(
            alloc: CFTypeRef,
            format: *mut c_void,
            decoder_spec: CFTypeRef,
            dest_attrs: CFTypeRef,
            callback: *const CallbackRecord,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn VTDecompressionSessionDecodeFrame(
            session: *mut c_void,
            sample: *mut c_void,
            flags: u32,
            refcon: *mut c_void,
            info: *mut u32,
        ) -> OSStatus;
        fn VTDecompressionSessionWaitForAsynchronousFrames(session: *mut c_void) -> OSStatus;
        fn VTDecompressionSessionInvalidate(session: *mut c_void);
        fn VTSessionCopyProperty(session: *mut c_void, key: CFTypeRef, alloc: CFTypeRef, out: *mut CFTypeRef) -> OSStatus;
    }

    const VP9: u32 = u32::from_be_bytes(*b"vp09");
    const H264: u32 = u32::from_be_bytes(*b"avc1");
    const UTF8: u32 = 0x0800_0100;
    /// `kVTDecodeFrame_EnableAsynchronousDecompression`.
    const ASYNC: u32 = 1;

    type Res<T> = Result<T, String>;

    fn check(op: &str, s: OSStatus) -> Res<()> {
        if s == 0 { Ok(()) } else { Err(format!("{op}: OSStatus {s}")) }
    }

    fn cfstr(s: &str) -> CFTypeRef {
        let c = format!("{s}\0");
        // SAFETY: `c` is NUL-terminated UTF-8 that outlives the call; CF copies it.
        unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) }
    }

    fn dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> CFTypeRef {
        let keys: Vec<_> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<_> = pairs.iter().map(|p| p.1).collect();
        // SAFETY: both arrays hold `len` valid CF objects; the CFType callbacks retain them.
        unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            )
        }
    }

    pub fn main() -> Res<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("probe") => {
                probe();
                Ok(())
            }
            Some("bench") => {
                let path = args.get(1).ok_or("bench <file> [seeks] [seed]")?;
                let seeks = args.get(2).map_or(Ok(200), |s| s.parse()).map_err(|e| format!("{e}"))?;
                let seed = args.get(3).map_or(Ok(1063), |s| s.parse()).map_err(|e| format!("{e}"))?;
                bench(path, seeks, seed)
            }
            _ => Err("usage: probe | bench <file.ivf|file.h264> [seeks] [seed]".into()),
        }
    }

    fn probe() {
        // SAFETY: plain C calls on codec FourCCs.
        unsafe {
            println!("VTIsHardwareDecodeSupported(avc1) = {}", VTIsHardwareDecodeSupported(H264) != 0);
            println!("VTIsHardwareDecodeSupported(vp09) before register = {}", VTIsHardwareDecodeSupported(VP9) != 0);
            VTRegisterSupplementalVideoDecoderIfAvailable(VP9);
            println!("VTIsHardwareDecodeSupported(vp09) after register = {}", VTIsHardwareDecodeSupported(VP9) != 0);
        }
    }

    struct Media {
        codec: u32,
        width: u32,
        height: u32,
        /// Sample payloads (IVF frames for VP9; AVCC length-prefixed NALs for H.264).
        frames: Vec<Vec<u8>>,
        key: Vec<bool>,
        sps_pps: Vec<Vec<u8>>,
    }

    fn read_ivf(b: &[u8]) -> Res<Media> {
        if b.len() < 32 || &b[0..4] != b"DKIF" || &b[8..12] != b"VP90" {
            return Err("not a VP9 IVF".into());
        }
        let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u32;
        let (width, height) = (le16(12), le16(14));
        let mut off = le16(6) as usize;
        let (mut frames, mut key) = (Vec::new(), Vec::new());
        while off + 12 <= b.len() {
            let n = u32::from_le_bytes(b[off..off + 4].try_into().map_err(|_| "ivf")?) as usize;
            let f = b.get(off + 12..off + 12 + n).ok_or("truncated IVF")?.to_vec();
            // Uncompressed header (profile 0/1/2): frame_marker(2) profile(2) show_existing(1) frame_type(1).
            let h = f[0];
            key.push((h >> 3) & 1 == 0 && (h >> 2) & 1 == 0);
            frames.push(f);
            off += 12 + n;
        }
        Ok(Media { codec: VP9, width, height, frames, key, sps_pps: Vec::new() })
    }

    fn read_annexb(b: &[u8]) -> Res<Media> {
        // Split on start codes.
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= b.len() {
            if b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut nals = Vec::new();
        for (k, &s) in starts.iter().enumerate() {
            let mut e = starts.get(k + 1).map_or(b.len(), |&n| n - 3);
            while e > s && b[e - 1] == 0 {
                e -= 1;
            }
            nals.push(&b[s..e]);
        }
        let (mut frames, mut key, mut sps_pps) = (Vec::new(), Vec::new(), Vec::new());
        let (mut cur, mut cur_key, mut cur_slice) = (Vec::new(), false, false);
        for nal in nals {
            match nal[0] & 0x1f {
                9 => {
                    if cur_slice {
                        frames.push(std::mem::take(&mut cur));
                        key.push(cur_key);
                    }
                    cur.clear();
                    (cur_key, cur_slice) = (false, false);
                }
                7 | 8 => {
                    if sps_pps.len() < 2 {
                        sps_pps.push(nal.to_vec());
                    }
                }
                t => {
                    cur_key |= t == 5;
                    cur_slice |= t == 1 || t == 5;
                    cur.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    cur.extend_from_slice(nal);
                }
            }
        }
        if cur_slice {
            frames.push(cur);
            key.push(cur_key);
        }
        if sps_pps.len() != 2 {
            return Err("no SPS/PPS".into());
        }
        Ok(Media { codec: H264, width: 0, height: 0, frames, key, sps_pps })
    }

    fn format(m: &Media) -> Res<*mut c_void> {
        let mut out = std::ptr::null_mut();
        if m.codec == H264 {
            let ptrs: Vec<*const u8> = m.sps_pps.iter().map(|s| s.as_ptr()).collect();
            let lens: Vec<usize> = m.sps_pps.iter().map(Vec::len).collect();
            // SAFETY: two parameter sets with their lengths, alive for the call.
            check("CreateFromH264ParameterSets", unsafe {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(std::ptr::null(), 2, ptrs.as_ptr(), lens.as_ptr(), 4, &mut out)
            })?;
        } else {
            // vpcC (VPCodecConfigurationRecord, version 1): profile 0, level 3.1, 8-bit 4:2:0
            // (vertical siting), limited range, BT.709 primaries/transfer/matrix, no init data.
            let vpcc: [u8; 12] = [1, 0, 0, 0, 0, 31, 0x80, 1, 1, 1, 0, 0];
            // SAFETY: `vpcc` is 12 readable bytes; CF copies them.
            let data = unsafe { CFDataCreate(std::ptr::null(), vpcc.as_ptr(), vpcc.len() as isize) };
            let atoms = dict(&[(cfstr("vpcC"), data)]);
            let ext = dict(&[(cfstr("SampleDescriptionExtensionAtoms"), atoms)]);
            // SAFETY: `ext` is a valid CFDictionary; `out` receives a +1 format description.
            check("CMVideoFormatDescriptionCreate", unsafe {
                CMVideoFormatDescriptionCreate(std::ptr::null(), VP9, m.width as i32, m.height as i32, ext, &mut out)
            })?;
        }
        Ok(out)
    }

    fn sample(fmt: *mut c_void, data: &[u8]) -> Res<*mut c_void> {
        let (mut block, mut sample) = (std::ptr::null_mut(), std::ptr::null_mut());
        let len = data.len();
        // SAFETY: CoreMedia allocates `len` bytes (assure-memory flag 1) that we fill from `data`;
        // the sample buffer retains the block, so ours is released.
        unsafe {
            check(
                "BlockBufferCreate",
                CMBlockBufferCreateWithMemoryBlock(
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    len,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    len,
                    1,
                    &mut block,
                ),
            )?;
            check("BlockBufferReplace", CMBlockBufferReplaceDataBytes(data.as_ptr().cast(), block, 0, len))?;
            let r = CMSampleBufferCreateReady(std::ptr::null(), block, fmt, 1, 0, std::ptr::null(), 1, &len, &mut sample);
            CFRelease(block);
            check("SampleBufferCreate", r)?;
        }
        Ok(sample)
    }

    static DECODED: AtomicU64 = AtomicU64::new(0);
    static LAST_ERR: AtomicI32 = AtomicI32::new(0);

    extern "C" fn on_frame(_r: *mut c_void, _f: *mut c_void, status: OSStatus, _info: u32, image: *mut c_void, _pts: CMTime, _d: CMTime) {
        if status != 0 || image.is_null() {
            LAST_ERR.store(if status != 0 { status } else { -1 }, Ordering::SeqCst);
        } else {
            DECODED.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Session(*mut c_void);

    impl Session {
        fn new(fmt: *mut c_void) -> Res<Session> {
            let rec = CallbackRecord { callback: on_frame, refcon: std::ptr::null_mut() };
            let mut s = std::ptr::null_mut();
            // SAFETY: `fmt` is a valid format description; the record is copied by VT.
            check("VTDecompressionSessionCreate", unsafe {
                VTDecompressionSessionCreate(std::ptr::null(), fmt, std::ptr::null(), std::ptr::null(), &rec, &mut s)
            })?;
            Ok(Session(s))
        }

        fn hardware(&self) -> Option<bool> {
            let mut v: CFTypeRef = std::ptr::null();
            // SAFETY: valid session and key; `v` comes back +1 (a CFBoolean) or null.
            unsafe {
                let s = VTSessionCopyProperty(self.0, cfstr("UsingHardwareAcceleratedVideoDecoder"), std::ptr::null(), &mut v);
                if s != 0 || v.is_null() {
                    return None;
                }
                let b = CFBooleanGetValue(v) != 0;
                CFRelease(v);
                Some(b)
            }
        }

        fn decode(&self, samples: &[*mut c_void]) -> Res<()> {
            for &s in samples {
                // SAFETY: valid session and sample buffer.
                check("DecodeFrame", unsafe {
                    VTDecompressionSessionDecodeFrame(self.0, s, ASYNC, std::ptr::null_mut(), std::ptr::null_mut())
                })?;
            }
            // SAFETY: valid session.
            check("WaitForAsynchronousFrames", unsafe { VTDecompressionSessionWaitForAsynchronousFrames(self.0) })
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: the session is ours and is not used after this.
            unsafe {
                VTDecompressionSessionInvalidate(self.0);
                CFRelease(self.0);
            }
        }
    }

    fn pct(v: &mut [f64], p: f64) -> f64 {
        v.sort_by(f64::total_cmp);
        v[((v.len() as f64 - 1.0) * p).round() as usize]
    }

    fn bench(path: &str, seeks: usize, seed: u64) -> Res<()> {
        let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let media = if path.ends_with(".ivf") { read_ivf(&bytes)? } else { read_annexb(&bytes)? };
        if media.codec == VP9 {
            // SAFETY: plain C call on a codec FourCC.
            unsafe { VTRegisterSupplementalVideoDecoderIfAvailable(VP9) };
        }
        let fmt = format(&media)?;
        let samples = media.frames.iter().map(|f| sample(fmt, f)).collect::<Res<Vec<_>>>()?;
        let n = samples.len();
        let keys = media.key.iter().filter(|k| **k).count();
        let session = Session::new(fmt)?;

        // Throughput: every frame in order, twice (the first warms the session).
        let mut fps = 0.0;
        for _ in 0..2 {
            DECODED.store(0, Ordering::SeqCst);
            let t = Instant::now();
            session.decode(&samples)?;
            fps = n as f64 / t.elapsed().as_secs_f64();
        }
        let decoded_all = DECODED.load(Ordering::SeqCst);

        // Seeks: a random target, decode from its keyframe through it.
        let mut rng = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let (mut ms, mut depth) = (Vec::with_capacity(seeks), 0usize);
        for _ in 0..seeks {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let target = (rng % n as u64) as usize;
            let k = (0..=target).rev().find(|&i| media.key[i]).unwrap_or(0);
            depth += target - k + 1;
            DECODED.store(0, Ordering::SeqCst);
            let t = Instant::now();
            session.decode(&samples[k..=target])?;
            ms.push(t.elapsed().as_secs_f64() * 1e3);
            if DECODED.load(Ordering::SeqCst) != (target - k + 1) as u64 {
                return Err(format!("seek to {target}: decoded {} of {}", DECODED.load(Ordering::SeqCst), target - k + 1));
            }
        }
        let err = LAST_ERR.load(Ordering::SeqCst);
        let codec = if media.codec == VP9 { "vp9" } else { "h264" };
        let mean = ms.iter().sum::<f64>() / ms.len() as f64;
        println!(
            "{{\"file\":\"{}\",\"codec\":\"{codec}\",\"frames\":{n},\"keyframes\":{keys},\"hardware\":{:?},\"decoded_all\":{decoded_all},\"decode_fps\":{fps:.0},\"seeks\":{seeks},\"seek_ms_p50\":{:.2},\"seek_ms_p95\":{:.2},\"seek_ms_max\":{:.2},\"seek_ms_mean\":{mean:.2},\"frames_per_seek\":{:.1},\"callback_error\":{err}}}",
            path.rsplit('/').next().unwrap_or(path),
            session.hardware().map_or("unknown".to_string(), |b| b.to_string()),
            pct(&mut ms.clone(), 0.5),
            pct(&mut ms.clone(), 0.95),
            pct(&mut ms, 1.0),
            depth as f64 / seeks as f64,
        );
        drop(session);
        // SAFETY: the samples and format are ours and unused after this.
        unsafe {
            for s in samples {
                CFRelease(s);
            }
            CFRelease(fmt);
        }
        Ok(())
    }
}
