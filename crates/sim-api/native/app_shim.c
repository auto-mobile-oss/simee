// simee's in-app shim (#2948): one library `launch` inserts into a user app (DYLD_INSERT_LIBRARIES)
// for hooks that must run inside the app's own process. Each hook is a module with its own
// environment switch and files; a module whose switch is unset installs nothing, and a process
// with none set loads the library and changes nothing. A new module (iOS haptics, #2954) adds its
// section, its switch to the constructor and its environment to `sim-api`'s `app_shim.rs`. Module
// so far:
//
//   mic   the app's microphone input comes from simee: a tone, a file or silence, instead of the
//         host's input device. No driver, no root. Every in-process audio input on the simulator
//         (AVAudioEngine's input node, voice processing IO, AURemoteIO, AudioQueue) ends in an
//         IOProc that the app's audio stack registers with the simulator's Core Audio HAL
//         (AudioDeviceCreateIOProcID; measured on iOS 27.2: AudioUnitRender never sees the input
//         bus). The shim wraps that IOProc and hands it a copy of the input's layout filled from
//         the source; the device's own input buffers are never written.
//
// The host talks to it through files, because a simulator app's files are the host's:
//
//   $SIMEE_APP_SHIM_MIC_DIR/app-<bundle id>.mic   this app's source, when it has one
//   $SIMEE_APP_SHIM_MIC_DIR/device.mic            the device's source otherwise
//
// A source file is text, one `key value` per line (`sim_audio::mic` writes it): `simee-mic 1`, then
// `source off|silence|tone|file`, `hz`, `gain`, and for a file `pcm <path>` (mono float32
// little-endian samples) at `rate`; `loop 0`, `delay_ms` and `duration_ms` say how it plays, in
// the frames the app records. A queue polls the files four times a second, so a change
// reaches a running app within about 250 ms; `off` (or no file) gives the real input back.
//
// The I/O cycle allocates nothing, takes no lock and makes no syscall: the poller publishes each
// source into one of a few fixed slots through an atomic pointer, a file's samples are mapped on
// the poller's queue and unmapped seconds after they stop being current, and each wrapped IOProc
// has its own fixed buffers. The HAL's client calls are not in the iOS SDK's headers: they are
// declared weak, so a runtime without one leaves that hook off instead of failing to load. The
// portable core (parsing, synthesis, sample formats) builds on any host: `native/app_shim_test.c`
// includes this file with SIMEE_APP_SHIM_CORE_ONLY.

#include <math.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// ---- the mic module's portable core ----

enum { SIMEE_MIC_OFF = 0, SIMEE_MIC_SILENCE = 1, SIMEE_MIC_TONE = 2, SIMEE_MIC_FILE = 3 };

// One source, as published to the render path.
struct simee_mic_source {
    int mode;
    double hz;
    float gain;
    const float *pcm;     // FILE: the mapped samples (mono)
    uint64_t pcm_frames;  // FILE: how many
    uint32_t pcm_rate;    // FILE: their rate
    char pcm_path[1024];  // FILE: where they are (the poller maps it)
    bool once;            // FILE: silence after its last sample instead of starting again
    uint64_t delay_ms;    // silence before the first sample
    uint64_t duration_ms; // how long it plays after the delay; 0 for no limit
    uint64_t serial;      // rises with every publish: a new source starts at its first sample
};

// A unit's input format, as much of it as filling a buffer needs.
struct simee_mic_format {
    double rate;
    uint32_t channels;
    uint32_t bits;      // 16, 32
    bool is_float;      // float32 when true, else signed integer
    bool interleaved;   // one buffer with every channel, else one buffer per channel
};

static const char *simee_skip_spaces(const char *p, const char *end) {
    while (p < end && (*p == ' ' || *p == '\t')) {
        p++;
    }
    return p;
}

// Parses a source file's text into `out`. 0 when it is a source this build understands, else -1
// (the caller then keeps the real input).
static int simee_mic_parse(const char *text, size_t len, struct simee_mic_source *out) {
    memset(out, 0, sizeof(*out));
    out->gain = 0.5f;
    out->hz = 440.0;
    out->pcm_rate = 48000;
    bool versioned = false, has_source = false;
    const char *p = text, *end = text + len;
    while (p < end) {
        const char *eol = memchr(p, '\n', (size_t)(end - p));
        if (eol == NULL) {
            eol = end;
        }
        const char *key = simee_skip_spaces(p, eol);
        const char *k_end = key;
        while (k_end < eol && *k_end != ' ' && *k_end != '\t') {
            k_end++;
        }
        const char *val = simee_skip_spaces(k_end, eol);
        size_t vlen = (size_t)(eol - val);
        while (vlen > 0 && (val[vlen - 1] == ' ' || val[vlen - 1] == '\r')) {
            vlen--;
        }
        size_t klen = (size_t)(k_end - key);
        char num[64];
        size_t nlen = vlen < sizeof(num) - 1 ? vlen : sizeof(num) - 1;
        memcpy(num, val, nlen);
        num[nlen] = '\0';
#define SIMEE_KEY(s) (klen == sizeof(s) - 1 && memcmp(key, s, klen) == 0)
#define SIMEE_VAL(s) (vlen == sizeof(s) - 1 && memcmp(val, s, vlen) == 0)
        if (SIMEE_KEY("simee-mic")) {
            if (!SIMEE_VAL("1")) {
                return -1;
            }
            versioned = true;
        } else if (SIMEE_KEY("source")) {
            has_source = true;
            if (SIMEE_VAL("off")) {
                out->mode = SIMEE_MIC_OFF;
            } else if (SIMEE_VAL("silence")) {
                out->mode = SIMEE_MIC_SILENCE;
            } else if (SIMEE_VAL("tone")) {
                out->mode = SIMEE_MIC_TONE;
            } else if (SIMEE_VAL("file")) {
                out->mode = SIMEE_MIC_FILE;
            } else {
                return -1;
            }
        } else if (SIMEE_KEY("hz")) {
            out->hz = strtod(num, NULL);
        } else if (SIMEE_KEY("gain")) {
            out->gain = strtof(num, NULL);
        } else if (SIMEE_KEY("rate")) {
            out->pcm_rate = (uint32_t)strtoul(num, NULL, 10);
        } else if (SIMEE_KEY("loop")) {
            out->once = SIMEE_VAL("0");
        } else if (SIMEE_KEY("delay_ms")) {
            out->delay_ms = strtoull(num, NULL, 10);
        } else if (SIMEE_KEY("duration_ms")) {
            out->duration_ms = strtoull(num, NULL, 10);
        } else if (SIMEE_KEY("pcm")) {
            if (vlen >= sizeof(out->pcm_path)) {
                return -1;
            }
            memcpy(out->pcm_path, val, vlen);
            out->pcm_path[vlen] = '\0';
        }
        // Other keys belong to a newer simee: ignored.
#undef SIMEE_KEY
#undef SIMEE_VAL
        p = eol + 1;
    }
    if (!versioned || !has_source || !(out->gain >= 0.0f && out->gain <= 10.0f)) {
        return -1;
    }
    if (out->mode == SIMEE_MIC_TONE && !(out->hz > 0.0 && out->hz < 100000.0)) {
        return -1;
    }
    if (out->mode == SIMEE_MIC_FILE && (out->pcm_path[0] == '\0' || out->pcm_rate == 0)) {
        return -1;
    }
    return 0;
}

// Full scale is the most a sample can be: a file's gain may be over 1.
static float simee_mic_clip(float v) {
    return v > 1.0f ? 1.0f : v < -1.0f ? -1.0f : v;
}

// The source's mono sample at `frame` of a stream at `rate`, counted from the first frame the app
// recorded with this source.
static float simee_mic_sample(const struct simee_mic_source *s, uint64_t frame, double rate) {
    uint64_t delay = (uint64_t)((double)s->delay_ms * rate / 1000.0);
    if (frame < delay) {
        return 0.0f;
    }
    frame -= delay;
    if (s->duration_ms != 0 && (double)frame >= (double)s->duration_ms * rate / 1000.0) {
        return 0.0f;
    }
    switch (s->mode) {
    case SIMEE_MIC_TONE: {
        // The phase from the frame number alone (no state), reduced first so hours of frames keep
        // their precision.
        double cycles = fmod((double)frame * s->hz / rate, 1.0);
        return simee_mic_clip(s->gain * (float)sin(2.0 * M_PI * cycles));
    }
    case SIMEE_MIC_FILE: {
        if (s->pcm == NULL || s->pcm_frames == 0) {
            return 0.0f;
        }
        // Linearly interpolated from the file's rate to the stream's; looped, or once and then silence.
        double pos = (double)frame * (double)s->pcm_rate / rate;
        if (s->once && pos >= (double)s->pcm_frames) {
            return 0.0f;
        }
        pos = fmod(pos, (double)s->pcm_frames);
        uint64_t i = (uint64_t)pos;
        float frac = (float)(pos - (double)i);
        float a = s->pcm[i % s->pcm_frames];
        float b = s->once && i + 1 >= s->pcm_frames ? 0.0f : s->pcm[(i + 1) % s->pcm_frames];
        return simee_mic_clip(s->gain * (a + (b - a) * frac));
    }
    default:
        return 0.0f;
    }
}

// Writes `frames` frames from `start` into a unit's buffers in format `f`: `bufs[i]` has
// `sizes[i]` bytes. Every channel gets the same sample. Frames past a buffer's end are dropped.
static void simee_mic_fill(const struct simee_mic_source *s, const struct simee_mic_format *f, uint64_t start, uint32_t frames,
                           void *const *bufs, const uint32_t *sizes, uint32_t nbufs) {
    uint32_t bytes = f->bits / 8;
    uint32_t per_buf = f->interleaved ? f->channels : 1;
    if (bytes == 0 || per_buf == 0) {
        return;
    }
    for (uint32_t b = 0; b < nbufs; b++) {
        if (bufs[b] == NULL) {
            continue;
        }
        uint32_t n = sizes[b] / (bytes * per_buf);
        if (n > frames) {
            n = frames;
        }
        for (uint32_t i = 0; i < n; i++) {
            float v = simee_mic_sample(s, start + i, f->rate);
            for (uint32_t c = 0; c < per_buf; c++) {
                size_t at = (size_t)i * per_buf + c;
                if (f->is_float && bytes == 4) {
                    ((float *)bufs[b])[at] = v;
                } else if (!f->is_float && bytes == 2) {
                    float x = v * 32767.0f;
                    ((int16_t *)bufs[b])[at] = (int16_t)(x > 32767.0f ? 32767.0f : x < -32768.0f ? -32768.0f : x);
                } else if (!f->is_float && bytes == 4) {
                    double x = (double)v * 2147483647.0;
                    ((int32_t *)bufs[b])[at] = (int32_t)(x > 2147483647.0 ? 2147483647.0 : x < -2147483648.0 ? -2147483648.0 : x);
                }
            }
        }
    }
}

// The scratch a proc's input copy lives in: SIMEE_MIC_BUFFERS buffers of SIMEE_MIC_BUFFER_FLOATS
// samples each (32 KiB). A cycle whose input has more buffers, or a buffer larger than that, is
// passed through untouched (the app hears the device's own input for that cycle) rather than cut
// short: a shorter buffer than the device's frame count is wrong data, a pass-through is only the
// host's microphone.
#define SIMEE_MIC_BUFFERS 4
#define SIMEE_MIC_BUFFER_FLOATS 8192

// Whether `n` input buffers of `sizes` bytes each fit the scratch.
static bool simee_mic_fits(uint32_t n, const uint32_t *sizes) {
    if (n == 0 || n > SIMEE_MIC_BUFFERS) {
        return false;
    }
    for (uint32_t i = 0; i < n; i++) {
        if (sizes[i] > SIMEE_MIC_BUFFER_FLOATS * sizeof(float)) {
            return false;
        }
    }
    return true;
}

#ifndef SIMEE_APP_SHIM_CORE_ONLY

// ---- the injected half (Apple only) ----

#include <CoreAudio/CoreAudioTypes.h>
#if __has_include(<CoreAudio/AudioHardwareBase.h>)
#include <CoreAudio/AudioHardwareBase.h>
#else
// The simulator SDKs before Xcode 27 leave this header out: what is used of it.
typedef UInt32 AudioObjectID;
typedef struct AudioObjectPropertyAddress {
    UInt32 mSelector, mScope, mElement;
} AudioObjectPropertyAddress;
enum { kAudioObjectPropertyScopeGlobal = 'glob', kAudioObjectPropertyElementMain = 0, kAudioDevicePropertyNominalSampleRate = 'nsrt' };
#endif
#include <dispatch/dispatch.h>
#include <fcntl.h>
#include <os/log.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define DYLD_INTERPOSE(_replacement, _replacee)                                                  \
    __attribute__((used)) static struct {                                                        \
        const void *replacement;                                                                 \
        const void *replacee;                                                                    \
    } _interpose_##_replacee __attribute__((section("__DATA,__interpose"))) = {                  \
        (const void *)(unsigned long)&_replacement, (const void *)(unsigned long)&_replacee};

// The HAL's client API is in the simulator's CoreAudio but not in the iOS SDK's headers: declared
// here as macOS's AudioHardware.h has it, and weak, so a runtime without one leaves its interpose
// unbound (that hook is off) instead of failing to load.
typedef OSStatus (*simee_io_proc)(AudioObjectID, const AudioTimeStamp *, const AudioBufferList *, const AudioTimeStamp *,
                                  AudioBufferList *, const AudioTimeStamp *, void *);
typedef simee_io_proc simee_io_proc_id;
extern OSStatus AudioDeviceCreateIOProcID(AudioObjectID, simee_io_proc, void *, simee_io_proc_id *) __attribute__((weak_import));
extern OSStatus AudioDeviceDestroyIOProcID(AudioObjectID, simee_io_proc_id) __attribute__((weak_import));
extern OSStatus AudioDeviceStart(AudioObjectID, simee_io_proc_id) __attribute__((weak_import));
extern OSStatus AudioObjectGetPropertyData(AudioObjectID, const AudioObjectPropertyAddress *, UInt32, const void *, UInt32 *, void *)
    __attribute__((weak_import));

// The poller publishes each new source into the next of these slots; a slot comes round again only
// SIMEE_MIC_SLOTS changes (at least two seconds) later, long after any I/O cycle that read it.
#define SIMEE_MIC_SLOTS 8
static struct simee_mic_source g_mic_slots[SIMEE_MIC_SLOTS];
static unsigned g_mic_next;
// The current source, or NULL for the real input. Written by the poller, read by I/O cycles.
static _Atomic(const struct simee_mic_source *) g_mic;

// One wrapped IOProc: the app's (its audio stack's) proc, and the input the wrapper hands it in
// place of the device's. The wrapper is registered with the slot as its client data.
#define SIMEE_MIC_PROCS 8
struct simee_mic_proc {
    _Atomic bool used;
    simee_io_proc proc;
    void *client;
    AudioObjectID device;
    simee_io_proc_id id;
    _Atomic double rate;
    uint64_t frame;  // the next frame's number, so a tone stays continuous across cycles
    uint64_t serial; // the source `frame` counts from
    struct {
        UInt32 mNumberBuffers;
        AudioBuffer mBuffers[SIMEE_MIC_BUFFERS];
    } input;
    float scratch[SIMEE_MIC_BUFFERS][SIMEE_MIC_BUFFER_FLOATS];
};
static struct simee_mic_proc g_procs[SIMEE_MIC_PROCS];

static char g_dir[1024];
static char g_app_file[1300];
static char g_device_file[1100];

// The device's sample rate (a property read: at create and start, never in an I/O cycle).
static double simee_mic_rate(AudioObjectID device) {
    Float64 rate = 0;
    UInt32 size = sizeof(rate);
    AudioObjectPropertyAddress addr = {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal,
                                       kAudioObjectPropertyElementMain};
    if (AudioObjectGetPropertyData == NULL || AudioObjectGetPropertyData(device, &addr, 0, NULL, &size, &rate) != noErr || !(rate > 0)) {
        return 48000.0;
    }
    return rate;
}

// The I/O cycle: with a source set, the proc gets a copy of the input's layout whose samples come
// from the source; the device's own input buffers are never written. No allocation, lock or
// syscall.
static OSStatus simee_mic_io(AudioObjectID device, const AudioTimeStamp *now, const AudioBufferList *in, const AudioTimeStamp *in_time,
                             AudioBufferList *out, const AudioTimeStamp *out_time, void *client) {
    struct simee_mic_proc *p = client;
    const struct simee_mic_source *s = atomic_load_explicit(&g_mic, memory_order_acquire);
    uint32_t sizes[SIMEE_MIC_BUFFERS];
    if (s != NULL && in != NULL && in->mNumberBuffers > 0 && in->mNumberBuffers <= SIMEE_MIC_BUFFERS) {
        for (UInt32 i = 0; i < in->mNumberBuffers; i++) {
            sizes[i] = in->mBuffers[i].mDataByteSize;
        }
    }
    if (s == NULL || in == NULL || !simee_mic_fits(in->mNumberBuffers, sizes)) {
        return p->proc(device, now, in, in_time, out, out_time, p->client);
    }
    if (p->serial != s->serial) {
        p->serial = s->serial;
        p->frame = 0;
    }
    struct simee_mic_format f = {atomic_load_explicit(&p->rate, memory_order_relaxed), 1, 32, true, true};
    uint32_t frames = 0;
    p->input.mNumberBuffers = in->mNumberBuffers;
    for (UInt32 i = 0; i < in->mNumberBuffers; i++) {
        const AudioBuffer *b = &in->mBuffers[i];
        uint32_t channels = b->mNumberChannels ? b->mNumberChannels : 1;
        uint32_t bytes = b->mDataByteSize;
        p->input.mBuffers[i] = (AudioBuffer){channels, bytes, p->scratch[i]};
        uint32_t n = bytes / (4 * channels);
        f.channels = channels;
        void *buf = p->scratch[i];
        simee_mic_fill(s, &f, p->frame, n, &buf, &bytes, 1);
        frames = n > frames ? n : frames;
    }
    p->frame += frames;
    return p->proc(device, now, (const AudioBufferList *)&p->input, in_time, out, out_time, p->client);
}

static OSStatus simee_AudioDeviceCreateIOProcID(AudioObjectID device, simee_io_proc proc, void *client, simee_io_proc_id *id) {
    struct simee_mic_proc *slot = NULL;
    for (int i = 0; proc != NULL && g_dir[0] != '\0' && i < SIMEE_MIC_PROCS && slot == NULL; i++) {
        bool free_slot = false;
        if (atomic_compare_exchange_strong(&g_procs[i].used, &free_slot, true)) {
            slot = &g_procs[i];
        }
    }
    if (slot == NULL) {
        // No mic module, or every slot taken: this proc keeps the device's input.
        return AudioDeviceCreateIOProcID(device, proc, client, id);
    }
    slot->proc = proc;
    slot->client = client;
    slot->device = device;
    slot->frame = 0;
    atomic_store_explicit(&slot->rate, simee_mic_rate(device), memory_order_relaxed);
    OSStatus status = AudioDeviceCreateIOProcID(device, simee_mic_io, slot, id);
    if (status != noErr || id == NULL) {
        atomic_store(&slot->used, false);
        return status;
    }
    slot->id = *id;
    return status;
}
DYLD_INTERPOSE(simee_AudioDeviceCreateIOProcID, AudioDeviceCreateIOProcID)

static OSStatus simee_AudioDeviceStart(AudioObjectID device, simee_io_proc_id id) {
    for (int i = 0; id != NULL && i < SIMEE_MIC_PROCS; i++) {
        if (atomic_load(&g_procs[i].used) && g_procs[i].device == device && g_procs[i].id == id) {
            atomic_store_explicit(&g_procs[i].rate, simee_mic_rate(device), memory_order_relaxed);
        }
    }
    return AudioDeviceStart(device, id);
}
DYLD_INTERPOSE(simee_AudioDeviceStart, AudioDeviceStart)

static OSStatus simee_AudioDeviceDestroyIOProcID(AudioObjectID device, simee_io_proc_id id) {
    OSStatus status = AudioDeviceDestroyIOProcID(device, id);
    for (int i = 0; status == noErr && i < SIMEE_MIC_PROCS; i++) {
        if (atomic_load(&g_procs[i].used) && g_procs[i].device == device && g_procs[i].id == id) {
            g_procs[i].id = NULL;
            atomic_store(&g_procs[i].used, false);
        }
    }
    return status;
}
DYLD_INTERPOSE(simee_AudioDeviceDestroyIOProcID, AudioDeviceDestroyIOProcID)

// ---- the poller ----

// What the poller last read: the file it came from, that file's stamp, and the mapping it holds.
static char g_seen_path[1300];
static struct timespec g_seen_mtime;
static off_t g_seen_size;
static bool g_seen_any;

static void simee_mic_unmap_later(const float *pcm, size_t bytes) {
    if (pcm == NULL) {
        return;
    }
    // Renders that read the old source finish within a buffer (tens of ms); 3 s is ample.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC), dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
      munmap((void *)pcm, bytes);
    });
}

static void simee_mic_publish(const struct simee_mic_source *next) {
    const struct simee_mic_source *old = atomic_load_explicit(&g_mic, memory_order_acquire);
    const struct simee_mic_source *now = NULL;
    if (next != NULL && next->mode != SIMEE_MIC_OFF) {
        struct simee_mic_source *slot = &g_mic_slots[g_mic_next++ % SIMEE_MIC_SLOTS];
        *slot = *next;
        slot->serial = g_mic_next;
        now = slot;
    }
    atomic_store_explicit(&g_mic, now, memory_order_release);
    if (old != NULL && old->mode == SIMEE_MIC_FILE) {
        simee_mic_unmap_later(old->pcm, (size_t)old->pcm_frames * sizeof(float));
    }
}

// Reads `path` into `src`; false when it is missing or not a source.
static bool simee_mic_read(const char *path, struct simee_mic_source *src) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    char text[4096];
    ssize_t n = read(fd, text, sizeof(text));
    close(fd);
    if (n <= 0 || simee_mic_parse(text, (size_t)n, src) != 0) {
        return false;
    }
    if (src->mode == SIMEE_MIC_FILE) {
        int pfd = open(src->pcm_path, O_RDONLY | O_CLOEXEC);
        struct stat st;
        if (pfd < 0 || fstat(pfd, &st) != 0 || st.st_size < (off_t)sizeof(float)) {
            if (pfd >= 0) {
                close(pfd);
            }
            return false;
        }
        void *map = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE, pfd, 0);
        close(pfd);
        if (map == MAP_FAILED) {
            return false;
        }
        src->pcm = map;
        src->pcm_frames = (uint64_t)st.st_size / sizeof(float);
    }
    return true;
}

static void simee_mic_poll(void) {
    // The app's own source wins over the device's.
    const char *path = g_app_file;
    struct stat st;
    if (g_app_file[0] == '\0' || stat(g_app_file, &st) != 0) {
        path = g_device_file;
        if (stat(g_device_file, &st) != 0) {
            path = NULL;
        }
    }
    if (path == NULL) {
        if (g_seen_any) {
            g_seen_any = false;
            g_seen_path[0] = '\0';
            simee_mic_publish(NULL);
            os_log(OS_LOG_DEFAULT, "simee-app-shim: mic source off, the real input is back");
        }
        return;
    }
    if (g_seen_any && strcmp(path, g_seen_path) == 0 && st.st_mtimespec.tv_sec == g_seen_mtime.tv_sec &&
        st.st_mtimespec.tv_nsec == g_seen_mtime.tv_nsec && st.st_size == g_seen_size) {
        return;
    }
    g_seen_any = true;
    snprintf(g_seen_path, sizeof(g_seen_path), "%s", path);
    g_seen_mtime = st.st_mtimespec;
    g_seen_size = st.st_size;
    struct simee_mic_source src;
    if (!simee_mic_read(path, &src)) {
        os_log(OS_LOG_DEFAULT, "simee-app-shim: %{public}s is not a mic source this shim reads; the real input stays", path);
        simee_mic_publish(NULL);
        return;
    }
    simee_mic_publish(&src);
    os_log(OS_LOG_DEFAULT, "simee-app-shim: mic source %{public}s (mode %d, %.1f Hz)", path, src.mode, src.hz);
}

__attribute__((constructor)) static void simee_app_shim(void) {
    const char *dir = getenv("SIMEE_APP_SHIM_MIC_DIR");
    const char *bundle = getenv("SIMEE_APP_SHIM_BUNDLE");
    if (dir == NULL || dir[0] == '\0' || strlen(dir) >= sizeof(g_dir)) {
        return;
    }
    snprintf(g_dir, sizeof(g_dir), "%s", dir);
    snprintf(g_device_file, sizeof(g_device_file), "%s/device.mic", g_dir);
    if (bundle != NULL && bundle[0] != '\0' && strchr(bundle, '/') == NULL) {
        snprintf(g_app_file, sizeof(g_app_file), "%s/app-%s.mic", g_dir, bundle);
    }
    // The first read before the app's own code runs, so its first render already has the source.
    simee_mic_poll();
    dispatch_queue_t q = dispatch_queue_create("dev.simee.app-shim.mic", DISPATCH_QUEUE_SERIAL);
    dispatch_source_t t = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, q);
    dispatch_source_set_timer(t, dispatch_time(DISPATCH_TIME_NOW, 250 * NSEC_PER_MSEC), 250 * NSEC_PER_MSEC, 50 * NSEC_PER_MSEC);
    dispatch_source_set_event_handler(t, ^{
      simee_mic_poll();
    });
    dispatch_resume(t);
}

#endif // SIMEE_APP_SHIM_CORE_ONLY
