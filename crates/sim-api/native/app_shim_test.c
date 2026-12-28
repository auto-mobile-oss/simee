// Host tests for the in-app shim's portable core (`app_shim.c` built with SIMEE_APP_SHIM_CORE_ONLY):
// source parsing, the tone, a file source's looping and interpolation, and the sample formats.
// `tests/app_shim.rs` builds and runs it.
//
//   app_shim_test              runs every check; exit 0 when they pass
//   app_shim_test parse FILE   prints what the shim makes of a source file (one line) or `invalid`

#define SIMEE_APP_SHIM_CORE_ONLY 1
#include "app_shim.c"

static int failures;

#define CHECK(cond, ...)                                                                           \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            fprintf(stderr, "FAIL %s:%d: ", __FILE__, __LINE__);                                   \
            fprintf(stderr, __VA_ARGS__);                                                          \
            fputc('\n', stderr);                                                                   \
            failures++;                                                                            \
        }                                                                                          \
    } while (0)

static int parse_text(const char *text, struct simee_mic_source *s) {
    return simee_mic_parse(text, strlen(text), s);
}

// Sign changes over `n` samples `stride` apart, as a frequency at `rate`.
static double crossing_hz(const float *x, size_t n, size_t stride, double rate) {
    size_t crossings = 0;
    for (size_t i = 1; i < n; i++) {
        if ((x[(i - 1) * stride] < 0) != (x[i * stride] < 0)) {
            crossings++;
        }
    }
    return (double)crossings / 2.0 / ((double)n / rate);
}

static void parsing(void) {
    struct simee_mic_source s;
    CHECK(parse_text("simee-mic 1\nsource tone\nhz 660\ngain 0.25\n", &s) == 0, "tone");
    CHECK(s.mode == SIMEE_MIC_TONE && s.hz == 660.0 && s.gain == 0.25f, "tone fields");
    CHECK(parse_text("simee-mic 1\nsource silence\n", &s) == 0 && s.mode == SIMEE_MIC_SILENCE, "silence");
    CHECK(parse_text("simee-mic 1\r\nsource off\r\n", &s) == 0 && s.mode == SIMEE_MIC_OFF, "off, CRLF");
    CHECK(parse_text("simee-mic 1\nsource file\nrate 44100\npcm /a b/c.f32\nfuture 7\n", &s) == 0, "file");
    CHECK(s.mode == SIMEE_MIC_FILE && s.pcm_rate == 44100 && strcmp(s.pcm_path, "/a b/c.f32") == 0, "file fields: %s", s.pcm_path);
    // Refused: another version, no header, no source, an unknown source, gain out of range, a tone
    // without a usable frequency, a file without its samples.
    CHECK(parse_text("simee-mic 2\nsource tone\n", &s) != 0, "version 2");
    CHECK(parse_text("source tone\n", &s) != 0, "no header");
    CHECK(parse_text("simee-mic 1\n", &s) != 0, "no source");
    CHECK(parse_text("simee-mic 1\nsource noise\n", &s) != 0, "unknown source");
    CHECK(parse_text("simee-mic 1\nsource tone\ngain 10.5\n", &s) != 0, "gain");
    CHECK(parse_text("simee-mic 1\nsource file\nloop 0\ndelay_ms 250\nduration_ms 900\npcm /x.f32\nfrom /a b.wav\n", &s) == 0, "play");
    CHECK(s.once && s.delay_ms == 250 && s.duration_ms == 900 && strcmp(s.pcm_path, "/x.f32") == 0, "play fields");
    CHECK(parse_text("simee-mic 1\nsource tone\nhz 0\n", &s) != 0, "hz 0");
    CHECK(parse_text("simee-mic 1\nsource file\n", &s) != 0, "file without pcm");
}

static void tone(void) {
    struct simee_mic_source s;
    parse_text("simee-mic 1\nsource tone\nhz 440\ngain 0.5\n", &s);
    // Float, mono, 48 kHz: 1 s in two cycles, so the second continues the first.
    static float mono[48000];
    struct simee_mic_format f = {48000.0, 1, 32, true, true};
    void *b0 = mono;
    uint32_t half = 24000 * 4;
    simee_mic_fill(&s, &f, 0, 24000, &b0, &half, 1);
    void *b1 = mono + 24000;
    simee_mic_fill(&s, &f, 24000, 24000, &b1, &half, 1);
    double hz = crossing_hz(mono, 48000, 1, 48000.0);
    CHECK(hz > 438.0 && hz < 442.0, "float tone at %.1f Hz", hz);
    float peak = 0;
    for (int i = 0; i < 48000; i++) {
        peak = fabsf(mono[i]) > peak ? fabsf(mono[i]) : peak;
    }
    CHECK(peak > 0.49f && peak <= 0.5f, "peak %f", peak);

    // 16-bit interleaved stereo at 44.1 kHz: both channels the same sample.
    static int16_t stereo[44100 * 2];
    static float left[44100];
    struct simee_mic_format g = {44100.0, 2, 16, false, true};
    void *b = stereo;
    uint32_t bytes = sizeof(stereo);
    simee_mic_fill(&s, &g, 0, 44100, &b, &bytes, 1);
    bool same = true;
    for (int i = 0; i < 44100; i++) {
        same &= stereo[2 * i] == stereo[2 * i + 1];
        left[i] = stereo[2 * i];
    }
    CHECK(same, "stereo channels differ");
    hz = crossing_hz(left, 44100, 1, 44100.0);
    CHECK(hz > 438.0 && hz < 442.0, "int16 tone at %.1f Hz", hz);

    // Non-interleaved: one buffer per channel, both filled.
    static float ch[2][1000];
    struct simee_mic_format n = {48000.0, 2, 32, true, false};
    void *bufs[2] = {ch[0], ch[1]};
    uint32_t sizes[2] = {sizeof(ch[0]), sizeof(ch[1])};
    simee_mic_fill(&s, &n, 0, 1000, bufs, sizes, 2);
    CHECK(memcmp(ch[0], ch[1], sizeof(ch[0])) == 0 && ch[0][10] != 0.0f, "planar channels");
}

static void silence_and_bounds(void) {
    struct simee_mic_source s;
    parse_text("simee-mic 1\nsource silence\n", &s);
    float buf[64];
    for (int i = 0; i < 64; i++) {
        buf[i] = 9.0f;
    }
    struct simee_mic_format f = {48000.0, 1, 32, true, true};
    void *b = buf;
    // The buffer holds 32 frames although 64 are asked for: the rest is left alone.
    uint32_t size = 32 * 4;
    simee_mic_fill(&s, &f, 0, 64, &b, &size, 1);
    bool zero = true, kept = true;
    for (int i = 0; i < 32; i++) {
        zero &= buf[i] == 0.0f;
    }
    for (int i = 32; i < 64; i++) {
        kept &= buf[i] == 9.0f;
    }
    CHECK(zero, "silence isn't zero");
    CHECK(kept, "wrote past the buffer");
    // A NULL buffer is skipped, not written.
    void *none = NULL;
    simee_mic_fill(&s, &f, 0, 64, &none, &size, 1);
}

static void file(void) {
    // 4 samples at 4 Hz, read at 8 Hz: every other sample is halfway, and it loops.
    static const float pcm[4] = {0.0f, 1.0f, 0.0f, -1.0f};
    struct simee_mic_source s;
    parse_text("simee-mic 1\nsource file\ngain 1\nrate 4\npcm /x.f32\n", &s);
    s.pcm = pcm;
    s.pcm_frames = 4;
    float out[10];
    struct simee_mic_format f = {8.0, 1, 32, true, true};
    void *b = out;
    uint32_t size = sizeof(out);
    simee_mic_fill(&s, &f, 0, 10, &b, &size, 1);
    const float want[10] = {0.0f, 0.5f, 1.0f, 0.5f, 0.0f, -0.5f, -1.0f, -0.5f, 0.0f, 0.5f};
    for (int i = 0; i < 10; i++) {
        CHECK(fabsf(out[i] - want[i]) < 1e-6f, "file sample %d: %f, want %f", i, out[i], want[i]);
    }
    // Once: the last sample falls to silence, and stays there.
    s.once = true;
    s.gain = 2.0f;
    simee_mic_fill(&s, &f, 0, 10, &b, &size, 1);
    CHECK(out[2] == 1.0f && out[6] == -1.0f && out[7] == -1.0f && out[8] == 0.0f && out[9] == 0.0f, "once, clipped: %f %f %f", out[6], out[7], out[8]);
    // 250 ms is two frames at 8 Hz: the file starts there and plays for 500 ms, four frames.
    s.once = false;
    s.gain = 1.0f;
    s.delay_ms = 250;
    s.duration_ms = 500;
    simee_mic_fill(&s, &f, 0, 10, &b, &size, 1);
    const float late[10] = {0.0f, 0.0f, 0.0f, 0.5f, 1.0f, 0.5f, 0.0f, 0.0f, 0.0f, 0.0f};
    for (int i = 0; i < 10; i++) {
        CHECK(fabsf(out[i] - late[i]) < 1e-6f, "delayed sample %d: %f, want %f", i, out[i], late[i]);
    }
    s.delay_ms = 0;
    s.duration_ms = 0;
    // Unmapped samples are silence, never a read through NULL.
    s.pcm = NULL;
    simee_mic_fill(&s, &f, 0, 10, &b, &size, 1);
    CHECK(out[2] == 0.0f, "no samples");
}

static void scratch_fit(void) {
    const uint32_t full[2] = {SIMEE_MIC_BUFFER_FLOATS * 4, 100};
    CHECK(simee_mic_fits(1, full), "a full scratch buffer fits");
    CHECK(simee_mic_fits(2, full), "two buffers fit");
    const uint32_t big[2] = {100, SIMEE_MIC_BUFFER_FLOATS * 4 + 4};
    CHECK(!simee_mic_fits(2, big), "an oversized buffer is passed through, not cut short");
    CHECK(simee_mic_fits(1, big), "only the buffers present count");
    CHECK(!simee_mic_fits(0, full), "no buffers");
    CHECK(!simee_mic_fits(SIMEE_MIC_BUFFERS + 1, full), "too many buffers");
}

int main(int argc, char **argv) {
    if (argc == 3 && strcmp(argv[1], "parse") == 0) {
        FILE *fp = fopen(argv[2], "rb");
        if (fp == NULL) {
            perror(argv[2]);
            return 2;
        }
        char text[4096];
        size_t n = fread(text, 1, sizeof(text), fp);
        fclose(fp);
        struct simee_mic_source s;
        if (simee_mic_parse(text, n, &s) != 0) {
            printf("invalid\n");
            return 0;
        }
        printf("mode=%d hz=%g gain=%g rate=%u once=%d delay=%llu duration=%llu pcm=%s\n", s.mode, s.hz, (double)s.gain, s.pcm_rate,
               s.once, (unsigned long long)s.delay_ms, (unsigned long long)s.duration_ms, s.pcm_path);
        return 0;
    }
    parsing();
    tone();
    silence_and_bounds();
    file();
    scratch_fit();
    if (failures == 0) {
        printf("ok\n");
    }
    return failures == 0 ? 0 : 1;
}
