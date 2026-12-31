// The screen and the input of a device in a container (#210), which has no GPU or input devices of emu's.
// `apps/emu/src/container_screen.rs` runs it through adb as the shell user:
// `CLASSPATH=<dex> app_process /system/bin SimeeScreen <file> <slot bytes>`.
//
// While someone watches, it mirrors the main display into a virtual one and copies each frame's RGBA
// rows into the next of SLOTS slots of <file>, which emu made and bound into the container; nothing is
// encoded. After the slots, a little-endian long for each says which frame it holds, 0 while it is written. With nobody watching there is no mirror, so nothing is composed twice.
//
// Lines on stdin: `watch`, `unwatch`, `touch down|move|up <x> <y> [<x> <y>...]` in pixels of the upright
// screen, `key <linux keycode>` (pressed and released), `keydown|keyup <linux keycode>`, `wheel <clicks>`,
// `geo <longitude> <latitude> <altitude> <meters per second>` and `geo clear`, each answered with a line. Its end ends the program.
// Lines on stdout: `ready`, `frame <n> <slot> <width> <height>`, `note <what went wrong>`,
// `answer ok` or `answer <why not>`.

import android.graphics.PixelFormat;
import android.hardware.display.VirtualDisplay;
import android.location.Location;
import android.location.provider.ProviderProperties;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.ViewConfiguration;
import java.io.BufferedReader;
import java.io.FileReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.io.RandomAccessFile;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

public final class SimeeScreen {
    private static final int SLOTS = 3;
    /** How often the display's size is read while watched: a rotation. */
    private static final int SIZE_MS = 100;

    private static final PrintStream OUT = System.out;

    private final MappedByteBuffer file;
    private final int slotBytes;
    private final Handler handler;
    private boolean watched;
    private ImageReader reader;
    private VirtualDisplay mirror;
    private int width, height;
    private long frames;
    private volatile int order;

    private SimeeScreen(MappedByteBuffer file, int slotBytes, Handler handler) {
        this.file = file;
        this.slotBytes = slotBytes;
        this.handler = handler;
    }

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        int slotBytes = Integer.parseInt(args[1]);
        MappedByteBuffer map;
        try (RandomAccessFile f = new RandomAccessFile(args[0], "rw")) {
            map = f.getChannel().map(FileChannel.MapMode.READ_WRITE, 0, (long) slotBytes * SLOTS + SLOTS * 8);
            map.order(ByteOrder.LITTLE_ENDIAN);
        }
        HandlerThread thread = new HandlerThread("screen");
        thread.start();
        HandlerThread repeats = new HandlerThread("repeats");
        repeats.start();
        SimeeScreen screen = new SimeeScreen(map, slotBytes, new Handler(thread.getLooper()));
        Input input = new Input(new Handler(repeats.getLooper()));
        Place place = new Place(new Handler(repeats.getLooper()));
        say("ready");
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, "UTF-8"));
        for (String line; (line = in.readLine()) != null; ) {
            String[] w = line.trim().split(" +");
            try {
                switch (w[0]) {
                    case "watch":
                        screen.handler.post(() -> screen.watch(true));
                        break;
                    case "unwatch":
                        screen.handler.post(() -> screen.watch(false));
                        break;
                    case "touch":
                        input.touch(w);
                        break;
                    case "key":
                        input.key(Integer.parseInt(w[1]));
                        break;
                    case "keydown":
                        input.keyDown(Integer.parseInt(w[1]));
                        break;
                    case "keyup":
                        input.keyUp(Integer.parseInt(w[1]));
                        break;
                    case "geo":
                        say("answer " + place.command(w));
                        break;
                    case "wheel":
                        input.wheel(Float.parseFloat(w[1]));
                        break;
                    default:
                        break;
                }
            } catch (Exception e) {
                say("note " + w[0] + ": " + cause(e));
            }
        }
        System.exit(0);
    }

    private static void say(String line) {
        synchronized (OUT) {
            OUT.println(line);
            OUT.flush();
        }
    }

    private static String cause(Throwable e) {
        while (e.getCause() != null) e = e.getCause();
        return e.toString().replace('\n', ' ');
    }

    private void watch(boolean on) {
        if (on == watched) return;
        watched = on;
        if (on) follow();
        else close();
    }

    /** Mirrors the display at its size now, and again when that changes. */
    private void follow() {
        if (!watched) return;
        try {
            int[] size = displaySize();
            if (mirror == null || size[0] != width || size[1] != height) {
                close();
                open(size[0], size[1]);
            }
        } catch (Exception e) {
            say("note mirror: " + cause(e));
            close();
            handler.postDelayed(this::follow, 1000);
            return;
        }
        handler.postDelayed(this::follow, SIZE_MS);
    }

    private static int[] displaySize() throws Exception {
        Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
        Object info = global.getMethod("getDisplayInfo", int.class).invoke(global.getMethod("getInstance").invoke(null), 0);
        if (info == null) throw new IllegalStateException("no main display");
        Field w = info.getClass().getField("logicalWidth"), h = info.getClass().getField("logicalHeight");
        return new int[] {w.getInt(info), h.getInt(info)};
    }

    private void open(int w, int h) throws Exception {
        if ((long) w * h * 4 > slotBytes) throw new IllegalStateException(w + "x" + h + " is larger than the frame file's slots");
        width = w;
        height = h;
        reader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 3);
        reader.setOnImageAvailableListener(this::frame, handler);
        // The mirroring variant (name, width, height, display to mirror, surface) is hidden, and the shell may call it.
        Method create = Class.forName("android.hardware.display.DisplayManager")
                .getMethod("createVirtualDisplay", String.class, int.class, int.class, int.class, Surface.class);
        mirror = (VirtualDisplay) create.invoke(null, "simee-screen", w, h, 0, reader.getSurface());
        if (mirror == null) throw new IllegalStateException("no virtual display");
    }

    private void close() {
        if (mirror != null) mirror.release();
        if (reader != null) reader.close();
        mirror = null;
        reader = null;
    }

    private void frame(ImageReader from) {
        if (from != reader) return;
        try (Image image = from.acquireLatestImage()) {
            if (image == null) return;
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer src = plane.getBuffer();
            int row = width * 4, stride = plane.getRowStride();
            int slot = (int) (++frames % SLOTS);
            holds(slot, 0);
            ByteBuffer dst = file.duplicate();
            dst.position(slot * slotBytes);
            if (stride == row) {
                src.limit(row * height);
                dst.put(src);
            } else {
                for (int y = 0; y < height; y++) {
                    src.limit(y * stride + row).position(y * stride);
                    dst.put(src);
                }
            }
            holds(slot, frames);
            say("frame " + frames + " " + slot + " " + width + " " + height);
        } catch (RuntimeException e) {
            say("note frame: " + cause(e));
        }
    }

    /** Says what `slot` holds, after all that was written before and before all that is written next. */
    private void holds(int slot, long frame) {
        order++;
        file.putLong(slotBytes * SLOTS + slot * 8, frame);
        order++;
    }

    /** Events the system takes as a user's: injected, as `adb shell input` does, with no process for each. */
    /**
     * The GPS: a test provider of Android's location service, which takes one from the shell once that may mock
     * locations. It gives the place it was told every second, as a receiver does, so an app that asks for a new fix gets one.
     */
    private static final class Place implements Runnable {
        private static final String GPS = "gps", SHELL = "com.android.shell";
        private static final int EVERY_MS = 1000;

        private final Handler handler;
        private Object service;
        private double[] at;

        Place(Handler handler) {
            this.handler = handler;
        }

        synchronized String command(String[] w) {
            try {
                handler.removeCallbacks(this);
                if (w[1].equals("clear")) {
                    if (at != null) call("removeTestProvider", new Class<?>[] {String.class, String.class, String.class}, GPS, SHELL, null);
                    at = null;
                    return "ok";
                }
                double[] to = new double[4];
                for (int i = 0; i < to.length; i++) to[i] = Double.parseDouble(w[1 + i]);
                if (at == null) start();
                at = to;
                give();
                handler.postDelayed(this, EVERY_MS);
                return "ok";
            } catch (Exception e) {
                return cause(e);
            }
        }

        private void start() throws Exception {
            int status = new ProcessBuilder("cmd", "appops", "set", SHELL, "android:mock_location", "allow").start().waitFor();
            if (status != 0) throw new IOException("the shell may not mock locations (cmd appops ended with " + status + ")");
            ProviderProperties gps = new ProviderProperties.Builder().setHasSatelliteRequirement(true).setHasAltitudeSupport(true)
                    .setHasSpeedSupport(true).setHasBearingSupport(true).setAccuracy(ProviderProperties.ACCURACY_FINE)
                    .setPowerUsage(ProviderProperties.POWER_USAGE_HIGH).build();
            call("addTestProvider", new Class<?>[] {String.class, ProviderProperties.class, List.class, String.class, String.class},
                    GPS, gps, Collections.emptyList(), SHELL, null);
            call("setTestProviderEnabled", new Class<?>[] {String.class, boolean.class, String.class, String.class}, GPS, true, SHELL, null);
        }

        private void give() throws Exception {
            Location fix = new Location(GPS);
            fix.setLongitude(at[0]);
            fix.setLatitude(at[1]);
            fix.setAltitude(at[2]);
            fix.setSpeed((float) at[3]);
            fix.setBearing(0);
            fix.setAccuracy(5);
            fix.setTime(System.currentTimeMillis());
            fix.setElapsedRealtimeNanos(SystemClock.elapsedRealtimeNanos());
            call("setTestProviderLocation", new Class<?>[] {String.class, Location.class, String.class, String.class}, GPS, fix, SHELL, null);
        }

        @Override
        public synchronized void run() {
            if (at == null) return;
            try {
                give();
                handler.postDelayed(this, EVERY_MS);
            } catch (Exception e) {
                say("note geo: " + cause(e));
            }
        }

        private void call(String method, Class<?>[] types, Object... args) throws Exception {
            if (service == null) {
                IBinder binder = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "location");
                service = Class.forName("android.location.ILocationManager$Stub").getMethod("asInterface", IBinder.class).invoke(null, binder);
            }
            Class.forName("android.location.ILocationManager").getMethod(method, types).invoke(service, args);
        }
    }

    private static final class Input {
        /**
         * What the emulator's keyboard (`qwerty2.kl`, read from Google's API 35 image) makes of a Linux keycode where the
         * generic keyboard's table has another key or none: clients send the emulator's codes, and a container's
         * image has only the generic table.
         */
        private static final String EMULATOR_KEYS =
                "1=BACK 59=MENU 60=SOFT_LEFT 61=CALL 62=ENDCALL 68=MENU 102=HOME 107=ENDCALL 127=SEARCH 215=AT 227=STAR 228=POUND"
                        + " 229=MENU 230=SOFT_RIGHT 231=CALL 232=DPAD_CENTER 399=GRAVE 452=MOVE_HOME 453=MOVE_END"
                        + " 581=STEM_PRIMARY 582=STEM_1 583=STEM_2 584=STEM_3 585=ASSIST";

        private final Object manager;
        private final Method inject;
        private final Map<Integer, Integer> keys = new HashMap<>();
        private final Handler repeats;
        /** The keys held down: Linux keycode to its repeats. */
        private final Map<Integer, Held> held = new HashMap<>();
        private long downTime;
        private int fingers;

        Input(Handler repeats) throws Exception {
            this.repeats = repeats;
            Class<?> global = Class.forName("android.hardware.input.InputManagerGlobal");
            manager = global.getMethod("getInstance").invoke(null);
            inject = global.getMethod("injectInputEvent", InputEvent.class, int.class);
            for (String key : EMULATOR_KEYS.split(" ")) {
                String[] w = key.split("=");
                keys.put(Integer.parseInt(w[0]), KeyEvent.keyCodeFromString("KEYCODE_" + w[1]));
            }
            // Every other key is as the image's own table has it.
            try (BufferedReader kl = new BufferedReader(new FileReader("/system/usr/keylayout/Generic.kl"))) {
                for (String line; (line = kl.readLine()) != null; ) {
                    String[] w = line.trim().split("\\s+");
                    if (w.length < 3 || !w[0].equals("key") || !w[1].matches("\\d+")) continue;
                    int code = KeyEvent.keyCodeFromString("KEYCODE_" + w[2]);
                    if (code != KeyEvent.KEYCODE_UNKNOWN) keys.putIfAbsent(Integer.parseInt(w[1]), code);
                }
            } catch (IOException e) {
                say("note keys: " + cause(e));
            }
        }

        private void send(InputEvent event) throws Exception {
            // 0: doesn't wait for the app, so a slow one doesn't hold up the next event.
            if (!(Boolean) inject.invoke(manager, event, 0)) say("note input: the system refused an event");
        }

        void touch(String[] w) throws Exception {
            int n = (w.length - 2) / 2;
            if (n == 0) return;
            float[] at = new float[n * 2];
            for (int i = 0; i < at.length; i++) at[i] = Float.parseFloat(w[2 + i]);
            switch (w[1]) {
                case "down":
                    downTime = SystemClock.uptimeMillis();
                    for (fingers = 1; fingers <= n; fingers++) motion(pointer(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN), at);
                    fingers = n;
                    break;
                case "move":
                    if (fingers == n) motion(MotionEvent.ACTION_MOVE, at);
                    break;
                case "up":
                    if (fingers != n) return;
                    for (; fingers > 0; fingers--) motion(pointer(MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP), at);
                    break;
                default:
                    break;
            }
        }

        /** The action for the last finger down: the first's, or a further one's with its index. */
        private int pointer(int first, int further) {
            return fingers == 1 ? first : further | (fingers - 1) << MotionEvent.ACTION_POINTER_INDEX_SHIFT;
        }

        private void motion(int action, float[] at) throws Exception {
            MotionEvent.PointerProperties[] who = new MotionEvent.PointerProperties[fingers];
            MotionEvent.PointerCoords[] where = new MotionEvent.PointerCoords[fingers];
            for (int i = 0; i < fingers; i++) {
                who[i] = new MotionEvent.PointerProperties();
                who[i].id = i;
                who[i].toolType = MotionEvent.TOOL_TYPE_FINGER;
                where[i] = new MotionEvent.PointerCoords();
                where[i].x = at[2 * i];
                where[i].y = at[2 * i + 1];
                where[i].pressure = where[i].size = 1;
            }
            send(MotionEvent.obtain(downTime, SystemClock.uptimeMillis(), action, fingers, who, where, 0, 0, 1, 1, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0));
        }

        /** A key held down. The system repeats a real keyboard's keys and not injected ones, so this does, as it would. */
        private final class Held implements Runnable {
            final int linux, code;
            final long since = SystemClock.uptimeMillis();
            int repeat;

            Held(int linux, int code) {
                this.linux = linux;
                this.code = code;
            }

            void send(int action) throws Exception {
                int flags = action == KeyEvent.ACTION_DOWN && repeat == 1 ? KeyEvent.FLAG_LONG_PRESS : 0;
                Input.this.send(new KeyEvent(since, SystemClock.uptimeMillis(), action, code,
                        action == KeyEvent.ACTION_DOWN ? repeat : 0, meta(), -1, linux, flags, InputDevice.SOURCE_KEYBOARD));
            }

            @Override
            public void run() {
                synchronized (held) {
                    if (held.get(linux) != this) return;
                    repeat++;
                    try {
                        send(KeyEvent.ACTION_DOWN);
                    } catch (Exception e) {
                        say("note key: " + cause(e));
                        return;
                    }
                    repeats.postDelayed(this, ViewConfiguration.getKeyRepeatDelay());
                }
            }
        }

        /** The modifiers held. */
        private int meta() {
            int meta = 0;
            for (Held key : held.values()) {
                switch (key.code) {
                    case KeyEvent.KEYCODE_SHIFT_LEFT: meta |= KeyEvent.META_SHIFT_LEFT_ON; break;
                    case KeyEvent.KEYCODE_SHIFT_RIGHT: meta |= KeyEvent.META_SHIFT_RIGHT_ON; break;
                    case KeyEvent.KEYCODE_CTRL_LEFT: meta |= KeyEvent.META_CTRL_LEFT_ON; break;
                    case KeyEvent.KEYCODE_CTRL_RIGHT: meta |= KeyEvent.META_CTRL_RIGHT_ON; break;
                    case KeyEvent.KEYCODE_ALT_LEFT: meta |= KeyEvent.META_ALT_LEFT_ON; break;
                    case KeyEvent.KEYCODE_ALT_RIGHT: meta |= KeyEvent.META_ALT_RIGHT_ON; break;
                    case KeyEvent.KEYCODE_META_LEFT: meta |= KeyEvent.META_META_LEFT_ON; break;
                    case KeyEvent.KEYCODE_META_RIGHT: meta |= KeyEvent.META_META_RIGHT_ON; break;
                    default: break;
                }
            }
            return KeyEvent.normalizeMetaState(meta);
        }

        void key(int linux) throws Exception {
            keyDown(linux);
            keyUp(linux);
        }

        void keyDown(int linux) throws Exception {
            Integer code = keys.get(linux);
            if (code == null) {
                say("note key: the image has no key " + linux);
                return;
            }
            synchronized (held) {
                if (held.containsKey(linux)) return;
                Held key = new Held(linux, code);
                held.put(linux, key);
                key.send(KeyEvent.ACTION_DOWN);
                if (!KeyEvent.isModifierKey(code)) repeats.postDelayed(key, ViewConfiguration.getKeyRepeatTimeout());
            }
        }

        void keyUp(int linux) throws Exception {
            synchronized (held) {
                Held key = held.remove(linux);
                if (key == null) return;
                repeats.removeCallbacks(key);
                key.send(KeyEvent.ACTION_UP);
            }
        }

        void wheel(float clicks) throws Exception {
            MotionEvent.PointerProperties who = new MotionEvent.PointerProperties();
            who.id = 0;
            MotionEvent.PointerCoords where = new MotionEvent.PointerCoords();
            where.setAxisValue(MotionEvent.AXIS_SCROLL, clicks);
            long now = SystemClock.uptimeMillis();
            send(MotionEvent.obtain(now, now, MotionEvent.ACTION_SCROLL, 1, new MotionEvent.PointerProperties[] {who},
                    new MotionEvent.PointerCoords[] {where}, 0, 0, 1, 1, 0, 0, InputDevice.SOURCE_ROTARY_ENCODER, 0));
        }
    }
}
