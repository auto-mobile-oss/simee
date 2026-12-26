package dev.simee.soak;

import android.app.Service;
import android.content.Intent;
import android.graphics.HardwareRenderer;
import android.graphics.PixelFormat;
import android.graphics.RecordingCanvas;
import android.graphics.RenderNode;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Message;
import android.os.Messenger;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * A process that starts the device's graphics once and tells Starts what it was told: on two threads at the same moment, or on one. Each
 * thread starts Vulkan and EGL by itself (start.c), in the order that `kind` has: v for Vulkan first, e for EGL first, w for a picture by
 * HWUI, as every app's window has it, and Vulkan and EGL after that. Each subclass is a process.
 */
public class Start extends Service {
    public static final class A extends Start {}
    public static final class B extends Start {}
    public static final class C extends Start {}
    public static final class D extends Start {}

    /** start.c's `enum Field`. */
    static final int INSTANCE = 0, DEVICES = 1, COUNTED = 2, COUNT = 3, FILLED = 4, GOT = 5, SWAPCHAIN = 6, EGL = 7, EGL_BEGAN = 12, EGL_ENDED = 13, VULKAN_SUM = 14, EGL_SUM = 15, FIELDS = 17;

    static native int load();
    static native void arrive(int count);
    static native void start(int who, int count, int late, boolean eglFirst, int plant);
    static native long get(int who, int field);
    static native void write(int who, int to);

    /** What HWUI's picture has to be. */
    private static final int COLOR = 0xffc86432;
    private volatile String note = "";

    @Override
    public IBinder onBind(Intent intent) {
        // The work begins with a message: Android starts a service again whose process died before it was bound.
        return new Messenger(new Handler(Looper.getMainLooper(), this::go)).getBinder();
    }

    private boolean go(Message asked) {
        Bundle with = asked.getData();
        int number = asked.what, plant = asked.arg1, gap = asked.arg2;
        String kind = with.getString("kind");
        Messenger to = asked.replyTo;
        try {
            to.send(Message.obtain(null, number, Process.myPid(), 0));
        } catch (RemoteException e) {
            throw new IllegalStateException(e);
        }
        System.loadLibrary("start");
        if (load() == 0) note += "a function isn't there; ";
        int many = kind.length();
        Thread[] threads = new Thread[many];
        for (int i = 0; i < many; i++) {
            int me = i;
            // Above 0, the first thread comes so many microseconds later; below, the second one.
            int late = many == 1 ? 0 : Math.max(me == 0 ? gap : -gap, 0);
            threads[i] = new Thread(() -> {
                try {
                    boolean window = kind.charAt(me) == 'w';
                    if (window) {
                        arrive(many);
                        if (late > 0) SystemClock.sleep(late / 1000);
                        draw();
                    }
                    start(me, window ? 0 : many, window ? 0 : late, kind.charAt(me) == 'e', me == 0 ? plant : 0);
                } catch (Throwable e) {
                    note += e + "; ";
                }
            }, "start-" + i);
        }
        for (Thread one : threads) one.start();
        // This process's main thread stays free, as an app's does.
        new Thread(() -> {
            try {
                for (Thread one : threads) one.join();
                Bundle says = new Bundle();
                boolean good = note.isEmpty();
                for (int who = 0; who < many; who++) {
                    long[] fields = new long[FIELDS];
                    for (int i = 0; i < FIELDS; i++) fields[i] = get(who, i);
                    says.putLongArray("thread" + who, fields);
                    good &= good(fields, with.getLong("vulkan"), with.getLong("egl"));
                }
                if (!good) keep(number, many);
                says.putBoolean("good", good);
                says.putInt("threads", many);
                says.putLong("egl", get(0, EGL_ENDED) - get(0, EGL_BEGAN));
                says.putString("note", note);
                Message answer = Message.obtain(null, number);
                answer.setData(says);
                to.send(answer);
            } catch (InterruptedException | RemoteException e) {
                throw new IllegalStateException(e);
            }
        }, "start-both").start();
        return true;
    }

    /** Everything worked, and it was told the same as the first good one. */
    static boolean good(long[] f, long vulkan, long egl) {
        return f[INSTANCE] == 0 && f[DEVICES] == 0 && f[COUNTED] == 0 && f[FILLED] == 0 && f[GOT] == f[COUNT] && f[SWAPCHAIN] == 1 && f[EGL] == 1
                && f[VULKAN_SUM] == vulkan && f[EGL_SUM] == egl;
    }

    /** One picture by HWUI, which starts Vulkan on its own RenderThread as it does for a window. */
    private void draw() throws Exception {
        long usage = HardwareBuffer.USAGE_CPU_READ_OFTEN | HardwareBuffer.USAGE_GPU_COLOR_OUTPUT | HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE;
        ImageReader reader = ImageReader.newInstance(64, 64, PixelFormat.RGBA_8888, 2, usage);
        RenderNode node = new RenderNode("start");
        node.setPosition(0, 0, 64, 64);
        RecordingCanvas canvas = node.beginRecording();
        canvas.drawColor(COLOR);
        node.endRecording();
        HardwareRenderer renderer = new HardwareRenderer();
        renderer.setContentRoot(node);
        renderer.setSurface(reader.getSurface());
        renderer.start();
        int status = 0;
        Image image = null;
        // HWUI may drop a frame, as it does for a window, and says so.
        for (int i = 0; i < 1000 && image == null; i++) {
            if (i % 200 == 0) status = renderer.createRenderRequest().setWaitForPresent(true).syncAndDraw();
            image = reader.acquireNextImage();
            if (image == null) SystemClock.sleep(5);
        }
        if (image == null) {
            note += "HWUI drew nothing in five times, its status " + status + "; ";
            return;
        }
        Image.Plane plane = image.getPlanes()[0];
        int at = 32 * plane.getRowStride() + 32 * plane.getPixelStride();
        int[] rgba = new int[4];
        for (int i = 0; i < 4; i++) rgba[i] = plane.getBuffer().get(at + i) & 255;
        image.close();
        renderer.destroy();
        reader.close();
        if (rgba[0] != 200 || rgba[1] != 100 || rgba[2] != 50 || rgba[3] != 255) {
            note += "HWUI's pixel is " + rgba[0] + "," + rgba[1] + "," + rgba[2] + "," + rgba[3] + ", its status " + status + "; ";
        }
    }

    /** Everything that it was told, and where its memory is: what was wrong is looked for there. */
    private void keep(int number, int many) {
        // The first ones are enough.
        String[] there = getFilesDir().list((dir, name) -> name.startsWith("told-"));
        if (there != null && there.length > 90) return;
        for (int who = 0; who < many; who++) {
            File file = new File(getFilesDir(), "told-" + number + "." + who);
            try (ParcelFileDescriptor to = ParcelFileDescriptor.open(file, ParcelFileDescriptor.parseMode("wt"))) {
                write(who, to.getFd());
            } catch (Exception e) {
                android.util.Log.e("simee-start", "#" + number + " " + e);
            }
        }
        try (InputStream in = new FileInputStream("/proc/self/maps"); OutputStream out = new FileOutputStream(new File(getFilesDir(), "told-" + number + ".maps"))) {
            byte[] some = new byte[65536];
            for (int n; (n = in.read(some)) > 0; ) out.write(some, 0, n);
        } catch (Exception e) {
            android.util.Log.e("simee-start", "#" + number + " " + e);
        }
    }
}
