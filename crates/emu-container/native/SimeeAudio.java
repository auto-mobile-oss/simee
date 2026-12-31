// The sound of a device in a container (#210), which has no sound card: what it plays goes to emu, and what emu sends
// is what its apps record. init starts it as the shell user, who may do both, once Android has booted:
// `CLASSPATH=<dex> app_process /system/bin SimeeAudio <socket>`.
//
// What plays is Android's own mix (the remote submix a screen recorder reads), recorded only while emu listens. An app
// that records gets its audio from here instead of the image's silent microphone, by an audio policy: silence, unless
// emu sends some.
//
// Messages on the socket, both ways: a kind, the length of the rest in four bytes (big-endian), and the rest. PCM is
// 48000 Hz, two channels, 16 bits, little-endian.
// From emu: LISTEN (one byte, 1 or 0) and HEAR (PCM). To emu: PLAYED (PCM), RECORDING (one byte, whether an app
// records) and NOTE (what went wrong).
//
// For a check from a shell: `SimeeAudio play <hz> <ms>` plays a tone as an app does, and `SimeeAudio record <ms>` says
// what an app that records hears.

import android.content.AttributionSource;
import android.content.Context;
import android.content.ContextWrapper;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.media.audiopolicy.AudioMix;
import android.media.audiopolicy.AudioMixingRule;
import android.media.audiopolicy.AudioPolicy;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.Process;
import java.io.BufferedInputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;

public final class SimeeAudio {
    private static final int LISTEN = 1, HEAR = 2, PLAYED = 1, RECORDING = 2, NOTE = 3;
    private static final int RATE = 48000, FRAME = 4;
    /** 10 ms. */
    private static final int CHUNK = RATE / 100 * FRAME;
    private static final int MAX_MESSAGE = 1 << 16;
    /** What apps record from: `MediaRecorder.AudioSource`, all but the phone's and the system's own. */
    private static final int[] SOURCES = {
        MediaRecorder.AudioSource.DEFAULT,
        MediaRecorder.AudioSource.MIC,
        MediaRecorder.AudioSource.CAMCORDER,
        MediaRecorder.AudioSource.VOICE_RECOGNITION,
        MediaRecorder.AudioSource.VOICE_COMMUNICATION,
        MediaRecorder.AudioSource.UNPROCESSED,
        MediaRecorder.AudioSource.VOICE_PERFORMANCE,
    };

    private final Context context;
    private final DataOutputStream out;
    private final Object listening = new Object();
    private boolean listen;
    /** What apps record, while one does. */
    private AudioTrack heard;
    private AudioPolicy policy;
    private AudioMix mix;

    private SimeeAudio(Context context, DataOutputStream out) {
        this.context = context;
        this.out = out;
    }

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        IBinder service = audioService();
        Context context = shell();
        if (args[0].equals("play")) {
            play(Double.parseDouble(args[1]), Integer.parseInt(args[2]));
            System.exit(0);
        }
        if (args[0].equals("record")) {
            record(context, Integer.parseInt(args[1]));
            System.exit(0);
        }
        LocalSocket socket = new LocalSocket();
        socket.connect(new LocalSocketAddress(args[0], LocalSocketAddress.Namespace.FILESYSTEM));
        SimeeAudio audio = new SimeeAudio(context, new DataOutputStream(socket.getOutputStream()));
        // The framework restarted: init starts this again, and it registers with the new one.
        service.linkToDeath(() -> System.exit(1), 0);
        try {
            audio.feedApps();
        } catch (Exception | LinkageError e) {
            audio.note("apps can't record: " + why(e));
        }
        Thread recorder = new Thread(audio::recordWhatPlays, "played");
        recorder.setDaemon(true);
        recorder.start();
        audio.serve(new DataInputStream(new BufferedInputStream(socket.getInputStream(), MAX_MESSAGE)));
        System.exit(0);
    }

    /** Waits for Android's audio service. */
    private static IBinder audioService() throws Exception {
        while (true) {
            Object service = Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "audio");
            if (service != null) return (IBinder) service;
            Thread.sleep(500);
        }
    }

    /** The system's context as the shell's, whose permissions these are. */
    private static Context shell() throws Exception {
        Object thread = Class.forName("android.app.ActivityThread").getMethod("systemMain").invoke(null);
        Context system = (Context) thread.getClass().getMethod("getSystemContext").invoke(thread);
        return new ContextWrapper(system) {
            @Override
            public String getPackageName() {
                return "com.android.shell";
            }

            @Override
            public String getOpPackageName() {
                return "com.android.shell";
            }

            @Override
            public AttributionSource getAttributionSource() {
                return new AttributionSource.Builder(Process.myUid()).setPackageName("com.android.shell").build();
            }

            @Override
            public Context getApplicationContext() {
                return this;
            }
        };
    }

    private void serve(DataInputStream in) {
        try {
            while (true) {
                int kind = in.readUnsignedByte();
                int length = in.readInt();
                if (length < 0 || length > MAX_MESSAGE) throw new IOException("a message of " + length + " bytes");
                byte[] data = new byte[length];
                in.readFully(data);
                if (kind == LISTEN && length == 1) {
                    synchronized (listening) {
                        listen = data[0] != 0;
                        listening.notifyAll();
                    }
                } else if (kind == HEAR) {
                    AudioTrack to;
                    synchronized (this) {
                        to = heard;
                    }
                    // Waits when the app is behind; what comes after it stopped recording is dropped.
                    try {
                        if (to != null) to.write(data, 0, length);
                    } catch (IllegalStateException e) {
                        // It stopped just now.
                    }
                }
            }
        } catch (IOException e) {
            // emu is gone.
        }
    }

    private void send(int kind, byte[] data, int length) {
        try {
            synchronized (out) {
                out.writeByte(kind);
                out.writeInt(length);
                out.write(data, 0, length);
                out.flush();
            }
        } catch (IOException e) {
            System.exit(0);
        }
    }

    private void note(String what) {
        byte[] text = what.getBytes(StandardCharsets.UTF_8);
        send(NOTE, text, Math.min(text.length, 1000));
    }

    private static String why(Throwable e) {
        return String.valueOf(e.getCause() != null ? e.getCause() : e);
    }

    /** Sends what plays, for as long as emu listens. */
    private void recordWhatPlays() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
        String told = "";
        while (true) {
            try {
                synchronized (listening) {
                    while (!listen) listening.wait();
                }
                AudioRecord from = recorder(context, MediaRecorder.AudioSource.REMOTE_SUBMIX, AudioFormat.CHANNEL_IN_STEREO);
                try {
                    from.startRecording();
                    byte[] data = new byte[CHUNK];
                    for (int n; wanted(); send(PLAYED, data, n)) {
                        n = from.read(data, 0, CHUNK);
                        if (n < 0) throw new IOException("reading what plays: error " + n);
                    }
                } finally {
                    from.release();
                }
            } catch (InterruptedException e) {
                return;
            } catch (Exception e) {
                if (!told.equals(why(e))) note("what plays can't be recorded: " + (told = why(e)));
                try {
                    Thread.sleep(500);
                } catch (InterruptedException stop) {
                    return;
                }
            }
        }
    }

    private boolean wanted() {
        synchronized (listening) {
            return listen;
        }
    }

    private static AudioRecord recorder(Context context, int source, int channels) {
        AudioRecord from = new AudioRecord.Builder()
            .setContext(context)
            .setAudioSource(source)
            .setAudioFormat(new AudioFormat.Builder()
                .setSampleRate(RATE).setChannelMask(channels).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
            .setBufferSizeInBytes(CHUNK * 20)
            .build();
        if (from.getState() != AudioRecord.STATE_INITIALIZED) throw new IllegalStateException("no recorder");
        return from;
    }

    /** From now on, apps record what emu sends. */
    private void feedApps() throws Exception {
        AudioMixingRule.Builder rule = new AudioMixingRule.Builder();
        for (int source : SOURCES) {
            AudioAttributes.Builder attributes = new AudioAttributes.Builder();
            attributes.getClass().getMethod("setCapturePreset", int.class).invoke(attributes, source);
            rule.addRule(attributes.build(), AudioMixingRule.RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET);
        }
        mix = new AudioMix.Builder(rule.build())
            .setFormat(new AudioFormat.Builder()
                .setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
            .setRouteFlags(AudioMix.ROUTE_FLAG_LOOP_BACK)
            .build();
        HandlerThread thread = new HandlerThread("policy");
        thread.start();
        AudioPolicy.Builder builder = new AudioPolicy.Builder(context).addMix(mix).setLooper(thread.getLooper());
        builder.setAudioPolicyStatusListener(new AudioPolicy.AudioPolicyStatusListener() {
            @Override
            public void onMixStateUpdate(AudioMix changed) {
                try {
                    recorded(changed.getMixState() == AudioMix.MIX_STATE_MIXING);
                } catch (RuntimeException e) {
                    note("feeding an app that records: " + why(e));
                }
            }
        });
        policy = builder.build();
        Method register = AudioManager.class.getDeclaredMethod("registerAudioPolicyStatic", AudioPolicy.class);
        register.setAccessible(true);
        Object result = register.invoke(null, policy);
        if (!result.equals(0)) throw new IllegalStateException("the audio policy was refused: " + result);
    }

    /** An app started to record, or the last one stopped. */
    private void recorded(boolean on) {
        AudioTrack old, now = null;
        if (on) {
            now = policy.createAudioTrackSource(mix);
            if (now == null) throw new IllegalStateException("no way in");
            now.play();
        }
        synchronized (this) {
            old = heard;
            heard = now;
        }
        send(RECORDING, new byte[] {(byte) (on ? 1 : 0)}, 1);
        if (old != null) old.release();
    }

    private static void play(double hz, int ms) {
        AudioTrack track = new AudioTrack.Builder()
            .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setAudioFormat(new AudioFormat.Builder()
                .setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
            .build();
        short[] tone = new short[RATE / 1000 * ms];
        for (int i = 0; i < tone.length; i++) tone[i] = (short) (16000 * Math.sin(2 * Math.PI * hz * i / RATE));
        track.play();
        track.write(tone, 0, tone.length);
        track.stop();
        System.out.println("played " + ms + " ms");
    }

    /** Prints the loudest sample and how often the sound swings, over the second half of the recording. */
    private static void record(Context context, int ms) {
        AudioRecord from = recorder(context, MediaRecorder.AudioSource.MIC, AudioFormat.CHANNEL_IN_MONO);
        from.startRecording();
        short[] data = new short[RATE / 1000 * ms];
        for (int at = 0, n; at < data.length; at += n) {
            n = from.read(data, at, data.length - at);
            if (n <= 0) throw new IllegalStateException("reading: error " + n);
        }
        from.release();
        int peak = 0, swings = 0, half = data.length / 2;
        for (int i = half; i < data.length; i++) {
            peak = Math.max(peak, Math.abs(data[i]));
            if (data[i - 1] < 0 && data[i] >= 0) swings++;
        }
        System.out.println("heard peak " + peak + " hz " + Math.round(swings * (double) RATE / (data.length - half)));
    }
}
