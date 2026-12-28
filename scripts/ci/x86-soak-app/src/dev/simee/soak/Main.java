package dev.simee.soak;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.media.Image;
import android.media.ImageReader;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLDisplay;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;
import android.view.WindowManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebView;
import android.widget.TextView;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Collections;

/**
 * The test app of scripts/ci/x86-soak.py. Extras: `do` is webview, press, sound, camera, idle, or throw, signal or hang, `id` a number that
 * comes back, `limit` the seconds it may take, and `last` those that press lasts at least. It logs one line, `simee-soak: <do> ok|fail|none #<id> <detail>`; none is for a device
 * that has no such thing.
 */
public class Main extends Activity {
    /** What assets/page.js works out, from node: with its compilers and with --jitless. */
    private static final String EXPECTED = "fef060a9-b7d0ddc5-fd71fb63-9bc6b1fe";
    /** 300 numbers without a third of those that are left at each step, the canvas's color, and a list that has a height. */
    private static final String EXPECTED_PAGE = "225 33750 200,100,50 true";
    private static final int RATE = 48000;

    private String what;
    private int id;
    private int limit;
    private volatile boolean said;
    private volatile String beat = "none";
    /** Set as long as `press` goes on, and what its page said. */
    private volatile Mill press;
    private volatile String page;
    private final ArrayList<ServiceConnection> connections = new ArrayList<>();

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        what = getIntent().getStringExtra("do");
        if (what == null) what = "idle";
        id = getIntent().getIntExtra("id", 0);
        limit = getIntent().getIntExtra("limit", 60);
        TextView text = new TextView(this);
        text.setText("simee soak: " + what);
        text.setTextSize(24);
        setContentView(text);
        switch (what) {
            case "webview": webview(); break;
            case "press": press(); break;
            case "egl": refused(); say("ok", ""); break;
            case "sound": aside(this::sound); break;
            case "jit": aside(() -> say("ok", Warm.run())); break;
            case "camera": aside(this::camera); break;
            // Failures on purpose, to see that a device's logs tell of them. None of the three answers.
            case "throw": throw new IllegalStateException("thrown on purpose");
            case "signal": Process.sendSignal(Process.myPid(), 11); break;
            // Input that finds the main thread asleep is what makes it an ANR.
            case "hang": text.postDelayed(() -> SystemClock.sleep(600_000), 2000); break;
            default: say("ok", "");
        }
    }

    private interface Step {
        void run() throws Exception;
    }

    private void aside(Step step) {
        new Thread(() -> {
            try {
                step.run();
            } catch (Throwable e) {
                say("fail", e.toString());
            }
        }, what).start();
    }

    private synchronized void say(String how, String detail) {
        if (said) return;
        if (press != null && !"fail".equals(how)) {
            // The page is done: the rest goes on until its time is over.
            if (page == null) page = how + " #" + id + " " + detail;
            return;
        }
        said = true;
        Log.i("simee-soak", what + " " + how + " #" + id + " " + detail.replace('\n', ' '));
    }

    private void webview() {
        PackageInfo provider = WebView.getCurrentWebViewPackage();
        if (provider == null) {
            say("none", "no WebView provider");
            return;
        }
        try {
            WebView view = new WebView(this);
            view.getSettings().setJavaScriptEnabled(true);
            view.addJavascriptInterface(new Page(provider.packageName + " " + provider.versionName), "soak");
            setContentView(view);
            view.loadUrl("file:///android_asset/page.html");
            aside(() -> {
                SystemClock.sleep(limit * 1000L);
                say("fail", "no answer; the page's last beat: " + beat);
            });
        } catch (RuntimeException e) {
            say("fail", e.toString());
        }
    }

    /**
     * The same page while there is little memory and much to collect: ART's collector works in this process and in two others, a fourth
     * takes the memory that is left, and Android ends what is in the background for it.
     */
    private void press() {
        press = new Mill(this);
        for (Class<?> service : new Class<?>[] {Mill.One.class, Mill.Two.class, Mill.Hog.class}) {
            ServiceConnection connection = new ServiceConnection() {
                @Override
                public void onServiceConnected(ComponentName name, IBinder binder) {}

                @Override
                public void onServiceDisconnected(ComponentName name) {
                    Log.i("simee-soak-mill", "#" + id + " " + name.getShortClassName() + " is gone");
                }
            };
            bindService(new Intent(this, service).putExtra("id", id), connection, BIND_AUTO_CREATE | BIND_IMPORTANT);
            connections.add(connection);
        }
        long until = SystemClock.uptimeMillis() + 1000L * getIntent().getIntExtra("last", 20);
        Mill mill = press;
        new Thread(() -> {
            String did, how;
            try {
                did = mill.run();
                how = null;
            } catch (Throwable e) {
                did = e.toString();
                how = "fail";
            }
            for (ServiceConnection connection : connections) unbindService(connection);
            synchronized (this) {
                press = null;
                if (how == null) {
                    how = page.substring(0, page.indexOf(' '));
                    did += "; the page: " + page.substring(page.indexOf(' ') + 1);
                }
                say(how, did);
            }
        }, "mill").start();
        aside(() -> {
            while (!said && (SystemClock.uptimeMillis() < until || page == null)) SystemClock.sleep(100);
            mill.over = true;
        });
        webview();
    }

    /**
     * A surface that no driver makes. ANGLE has to log why it said no: a surface that fails without a line of its is not one that
     * Vulkan refused.
     */
    private void refused() {
        EGLDisplay display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2], count = new int[1];
        EGLConfig[] configs = new EGLConfig[1];
        boolean up = EGL14.eglInitialize(display, version, 0, version, 1);
        up &= EGL14.eglChooseConfig(display, new int[] {EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT, EGL14.EGL_NONE}, 0, configs, 0, 1, count, 0);
        if (!up || count[0] == 0) {
            Log.i("simee-soak-egl", "#" + id + " no display or config: " + Integer.toHexString(EGL14.eglGetError()));
            return;
        }
        int[] size = {EGL14.EGL_WIDTH, -1, EGL14.EGL_HEIGHT, 16, EGL14.EGL_NONE};
        String made;
        try {
            made = String.valueOf(EGL14.eglCreatePbufferSurface(display, configs[0], size, 0));
        } catch (IllegalArgumentException e) {
            made = e.toString();
        }
        Log.i("simee-soak-egl", "#" + id + " a surface of -1 by 16, on purpose: error " + Integer.toHexString(EGL14.eglGetError()) + ", " + made);
    }

    private class Page {
        private final String provider;

        Page(String provider) {
            this.provider = provider;
        }

        @JavascriptInterface
        public void done(String work, String page) {
            boolean right = EXPECTED.equals(work) && EXPECTED_PAGE.equals(page);
            say(right ? "ok" : "fail", right ? provider : "it worked out " + work + " and " + page + " on " + provider);
        }

        /** The page's timer runs and its script works, but nothing asks it for another frame. */
        @JavascriptInterface
        public void stalled(String work, String page, String where) {
            if (EXPECTED.equals(work) && EXPECTED_PAGE.equals(page)) say("stalled", where + " on " + provider);
            else done(work, page);
        }

        @JavascriptInterface
        public void beat(int frames, boolean worked) {
            beat = "frame " + frames + (worked ? ", work done" : ", work not done") + ", " + SystemClock.uptimeMillis() + " ms up";
            Log.i("simee-soak-beat", "#" + id + " " + beat);
        }

        @JavascriptInterface
        public void failed(String why) {
            say("fail", why + " on " + provider);
        }
    }

    /** Two seconds of a 440 Hz tone. The guest's mixer has to take it at a card's pace, whether or not a host plays it. */
    private void sound() throws Exception {
        if (!getPackageManager().hasSystemFeature(PackageManager.FEATURE_AUDIO_OUTPUT)) {
            say("none", "no audio output");
            return;
        }
        AudioManager manager = getSystemService(AudioManager.class);
        AudioDeviceInfo[] outputs = manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS);
        int most = manager.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        if (outputs.length == 0 || most <= 0) {
            say("fail", outputs.length + " outputs, " + most + " volume steps");
            return;
        }
        short[] tone = new short[2 * RATE];
        for (int i = 0; i < tone.length; i++) tone[i] = (short) (8000 * Math.sin(2 * Math.PI * 440 * i / RATE));
        AudioTrack track = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
                .setBufferSizeInBytes(Math.max(AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_MONO,
                        AudioFormat.ENCODING_PCM_16BIT), RATE / 2))
                .build();
        long began = System.nanoTime(), end = began + limit * 1_000_000_000L;
        try {
            track.play();
            // Not blocking: a card that takes nothing would hold the thread for ever.
            int written = 0;
            while (written < tone.length && System.nanoTime() < end) {
                int n = track.write(tone, written, tone.length - written, AudioTrack.WRITE_NON_BLOCKING);
                if (n < 0) throw new IllegalStateException("AudioTrack.write: " + n);
                written += n;
                if (n == 0) Thread.sleep(20);
            }
            // Not stopped first: a stopped track's position is 0.
            int head;
            while ((head = track.getPlaybackHeadPosition()) < tone.length * 9 / 10 && System.nanoTime() < end) Thread.sleep(50);
            String detail = "played " + head + " of " + tone.length + " frames in " + (System.nanoTime() - began) / 1_000_000 + " ms, "
                    + track.getUnderrunCount() + " underruns";
            say(head >= tone.length * 9 / 10 ? "ok" : "fail", detail);
        } finally {
            track.release();
        }
    }

    private void camera() throws Exception {
        CameraManager manager = getSystemService(CameraManager.class);
        String[] ids = manager.getCameraIdList();
        if (ids.length == 0) {
            say("none", "no camera");
            return;
        }
        HandlerThread thread = new HandlerThread("frames");
        thread.start();
        Handler handler = new Handler(thread.getLooper());
        ImageReader reader = ImageReader.newInstance(640, 480, ImageFormat.YUV_420_888, 3);
        int[] seen = {0, 255, 0};
        CameraDevice[] open = {null};
        reader.setOnImageAvailableListener(r -> {
            try (Image image = r.acquireNextImage()) {
                if (image == null) return;
                ByteBuffer luma = image.getPlanes()[0].getBuffer();
                for (int i = 0; i < luma.limit(); i += 97) {
                    int v = luma.get(i) & 255;
                    seen[1] = Math.min(seen[1], v);
                    seen[2] = Math.max(seen[2], v);
                }
                // The source is a test card, which isn't one gray.
                if (++seen[0] == 5) say(seen[2] - seen[1] > 16 ? "ok" : "fail", "5 frames of camera " + ids[0] + ", luma " + seen[1] + " to " + seen[2]);
            } catch (RuntimeException e) {
                say("fail", e.toString());
            }
        }, handler);
        manager.openCamera(ids[0], new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice camera) {
                open[0] = camera;
                try {
                    Surface surface = reader.getSurface();
                    CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                    request.addTarget(surface);
                    camera.createCaptureSession(Collections.singletonList(surface), new CameraCaptureSession.StateCallback() {
                        @Override
                        public void onConfigured(CameraCaptureSession session) {
                            try {
                                session.setRepeatingRequest(request.build(), null, handler);
                            } catch (Exception e) {
                                say("fail", e.toString());
                            }
                        }

                        @Override
                        public void onConfigureFailed(CameraCaptureSession session) {
                            say("fail", "the session wasn't configured");
                        }
                    }, handler);
                } catch (Exception e) {
                    say("fail", e.toString());
                }
            }

            @Override
            public void onDisconnected(CameraDevice camera) {
                say("fail", "camera disconnected");
            }

            @Override
            public void onError(CameraDevice camera, int error) {
                say("fail", "camera error " + error);
            }
        }, handler);
        long end = System.nanoTime() + limit * 1_000_000_000L;
        while (System.nanoTime() < end) {
            synchronized (this) {
                if (said) break;
            }
            Thread.sleep(50);
        }
        say("fail", seen[0] + " frames in " + limit + " s");
        if (open[0] != null) open[0].close();
    }
}
