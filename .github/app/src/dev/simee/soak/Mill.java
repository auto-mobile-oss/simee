package dev.simee.soak;

import android.app.ActivityManager;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.os.Debug;
import android.os.IBinder;
import android.os.Process;
import android.os.SharedMemory;
import android.os.SystemClock;
import android.util.Log;
import dalvik.system.PathClassLoader;
import java.lang.ref.WeakReference;
import java.nio.ByteBuffer;
import java.nio.LongBuffer;
import java.util.ArrayList;
import java.util.Random;

/**
 * Work for ART's collector, which moves objects and rewrites every reference to them while the app's threads run: a graph of live
 * objects that is changed all the time, garbage, and classes loaded and dropped, whose methods the collector visits too. What
 * lives has to stay what it was. The two below run it in processes of their own, and {@link Hog} takes the device's memory away.
 */
final class Mill {
    private static final int LIVE = 1 << 15;

    /** Loaded over and over, each time as another class. */
    public static final class Shape {
        private static final int[] TABLE = new int[64];

        static {
            for (int i = 0; i < TABLE.length; i++) TABLE[i] = i * 31 + 7;
        }

        public static int twist(int n) {
            int x = n;
            for (int i = 0; i < TABLE.length; i++) x = x * 33 ^ TABLE[(x ^ i) & 63];
            return x;
        }
    }

    private static final class Node {
        final int at, turn;
        final String name;
        final long[] body;
        Node next;
        Object kind;

        Node(int at, int turn) {
            this.at = at;
            this.turn = turn;
            name = at + ":" + turn;
            body = new long[at & 31];
            for (int i = 0; i < body.length; i++) body[i] = (long) at << 32 | (turn + i);
        }

        String wrong(int where) {
            if (at != where) return "object " + where + " is " + at;
            if (!name.equals(at + ":" + turn)) return "object " + where + " is named " + name + ", not " + at + ":" + turn;
            if (body.length != (at & 31)) return "object " + where + " has " + body.length + " numbers";
            for (int i = 0; i < body.length; i++) {
                if (body[i] != ((long) at << 32 | (turn + i))) return "number " + i + " of object " + where + " is " + Long.toHexString(body[i]);
            }
            return next != null && next.name.isEmpty() ? "the object after " + where + " has no name" : null;
        }
    }

    volatile boolean over;
    private final Context context;
    private final Random random = new Random(Process.myPid());

    Mill(Context context) {
        this.context = context;
    }

    static int collections() {
        String n = Debug.getRuntimeStat("art.gc.gc-count");
        return n == null || n.isEmpty() ? 0 : Integer.parseInt(n);
    }

    /** Runs until `over`. Answers what it did; throws if an object isn't what it was. */
    String run() throws Exception {
        Node[] live = new Node[LIVE];
        for (int i = 0; i < LIVE; i++) live[i] = new Node(i, 0);
        ArrayList<Object> loaders = new ArrayList<>();
        ArrayList<WeakReference<Object>> gone = new ArrayList<>();
        int began = collections(), turn = 0, classes = 0;
        Thread asks = new Thread(() -> {
            while (!over) {
                Runtime.getRuntime().gc();
                SystemClock.sleep(100);
            }
        }, "asks for collections");
        asks.start();
        try {
            for (; !over; turn++) {
                for (int i = 0; i < 4000; i++) {
                    int at = random.nextInt(LIVE);
                    String wrong = live[at].wrong(at);
                    if (wrong != null) throw new IllegalStateException("turn " + turn + ": " + wrong);
                    Node node = new Node(at, turn);
                    node.next = live[random.nextInt(LIVE)];
                    // No chain gets long: what it leads to would never be garbage.
                    node.next.next = null;
                    node.kind = loaders.isEmpty() ? null : loaders.get(random.nextInt(loaders.size()));
                    live[at] = node;
                }
                ClassLoader loader = new PathClassLoader(context.getPackageCodePath(), ClassLoader.getSystemClassLoader().getParent());
                Class<?> shape = loader.loadClass("dev.simee.soak.Mill$Shape");
                if (shape == Shape.class) throw new IllegalStateException("no class of its own");
                java.lang.reflect.Method twist = shape.getMethod("twist", int.class);
                for (int i = 0; i < 200; i++) {
                    int n = random.nextInt(), said = (Integer) twist.invoke(null, n);
                    if (said != Shape.twist(n)) throw new IllegalStateException("twist(" + n + ") is " + said + ", and " + Shape.twist(n));
                }
                classes++;
                loaders.add(shape);
                if (loaders.size() > 12) gone.add(new WeakReference<>(loaders.remove(random.nextInt(loaders.size()))));
            }
        } finally {
            over = true;
            asks.join();
        }
        int left = 0;
        for (WeakReference<Object> g : gone) if (g.get() != null) left++;
        return turn + " turns, " + (collections() - began) + " collections, " + classes + " classes loaded, " + left + " of " + gone.size() + " dropped are left";
    }

    /** A mill in a process of its own, for as long as somebody is bound to it. It logs only its end, and as a failure only one. */
    public static class Apart extends Service {
        private Mill mill;

        @Override
        public IBinder onBind(Intent intent) {
            int id = intent.getIntExtra("id", 0);
            mill = new Mill(this);
            new Thread(() -> {
                try {
                    Log.i("simee-soak-mill", "#" + id + " " + work());
                } catch (Throwable e) {
                    Log.i("simee-soak", "mill fail #" + id + " " + getClass().getSimpleName() + ": " + e);
                }
            }, "mill").start();
            return new android.os.Binder();
        }

        String work() throws Exception {
            return mill.run();
        }

        boolean over() {
            return mill.over;
        }

        @Override
        public boolean onUnbind(Intent intent) {
            mill.over = true;
            return false;
        }
    }

    public static class One extends Apart {}

    public static class Two extends Apart {}

    /** Takes memory until Android calls it low, holds it, gives half of it back, and begins again. What it wrote has to be there. */
    public static class Hog extends Apart {
        private static final int PIECE = 8 << 20;

        @Override
        String work() throws Exception {
            ActivityManager manager = getSystemService(ActivityManager.class);
            ActivityManager.MemoryInfo info = new ActivityManager.MemoryInfo();
            byte[] noise = new byte[4096];
            new Random(1).nextBytes(noise);
            ArrayList<SharedMemory> held = new ArrayList<>();
            ArrayList<ByteBuffer> maps = new ArrayList<>();
            int most = 0, times = 0;
            long made = 0;
            while (!over()) {
                manager.getMemoryInfo(info);
                if (info.lowMemory || held.size() > 1024) {
                    times++;
                    for (int i = 0; i < 20 && !over(); i++) SystemClock.sleep(100);
                    for (int n = held.size() / 2; n > 0; n--) {
                        int at = held.size() - 1;
                        LongBuffer longs = maps.get(at).asLongBuffer();
                        long first = longs.get(0);
                        for (int page = 0; page < PIECE / 4096; page++) {
                            if (longs.get(page * 512) != first + page) {
                                throw new IllegalStateException("page " + page + " of a piece begins with " + longs.get(page * 512) + ", not " + (first + page));
                            }
                        }
                        SharedMemory.unmap(maps.remove(at));
                        held.remove(at).close();
                    }
                    continue;
                }
                SharedMemory piece = SharedMemory.create("hog", PIECE);
                ByteBuffer map = piece.mapReadWrite();
                for (int page = 0; page < PIECE / 4096; page++) {
                    map.put(noise);
                    map.putLong(page * 4096, made + page);
                }
                map.rewind();
                made += PIECE;
                held.add(piece);
                maps.add(map);
                most = Math.max(most, held.size());
            }
            return "hog: " + most * (PIECE >> 20) + " MiB at most, low " + times + " times";
        }
    }
}
