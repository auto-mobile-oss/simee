package dev.simee.hostart;

import android.os.Handler;
import android.os.Looper;
import android.os.Message;
import java.lang.ref.WeakReference;
import java.util.concurrent.ConcurrentHashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicLong;

/**
 * A virtual display's vsync: what SurfaceFlinger's event thread is to Choreographer. A receiver
 * that asks for a pulse gets one on the main looper at the next 60 Hz tick of the host's monotonic
 * clock, or at once in unpaced mode (a benchmark of how fast frames can be made, not a frame rate).
 * The frame number and the timestamp are what Choreographer expects: the nanoTime timebase.
 */
final class Vsync {
  private Vsync() {}

  static final long INTERVAL_NS = 16_666_667L;

  private static final AtomicLong NEXT_ID = new AtomicLong(1);
  private static final Map<Long, WeakReference<?>> RECEIVERS = new ConcurrentHashMap<>();
  private static Handler main;
  private static volatile boolean paced = true;
  private static boolean armed;
  private static long lastTick;
  private static int frame;
  /** Pulses delivered, for the report. */
  static volatile int pulses;

  static void setPaced(boolean p) {
    paced = p;
  }

  static long register(Object receiverRef) {
    long id = NEXT_ID.getAndIncrement();
    Log.i("vsync receiver " + id + " registered");
    RECEIVERS.put(id, (WeakReference<?>) receiverRef);
    return id;
  }

  private static Handler handler() {
    if (main == null) main = new Handler(Looper.getMainLooper());
    return main;
  }

  /** The receiver's shared VsyncEventData, filled in before each pulse. */
  static Object latestData(long id) {
    Object r = RECEIVERS.get(id).get();
    return r == null ? null : Reflect.get(r, "mVsyncEventData");
  }

  static void schedule(long id) {
    if (pulses < 3) Log.i("vsync asked by receiver " + id);
    // Choreographer asks from the main thread; the first ask of a tick arms it, the rest ride along.
    Handler h = handler();
    synchronized (Vsync.class) {
      if (armed) return;
      armed = true;
    }
    long now = System.nanoTime();
    long due = paced ? Math.max(now, lastTick + INTERVAL_NS) : now;
    long delayMs = Math.max(0, (due - now) / 1_000_000);
    if (pulses < 5) Log.i("vsync pulse due in " + delayMs + " ms");
    // Asynchronous, as the native looper's vsync callback is: ViewRootImpl holds a sync barrier in the
    // queue from scheduleTraversals until the traversal runs, and the traversal runs from this pulse.
    Message m = Message.obtain(h, () -> fire(id));
    m.setAsynchronous(true);
    h.sendMessageDelayed(m, delayMs);
  }

  private static void fire(long id) {
    try {
      fire0(id);
    } catch (Throwable t) {
      Log.e("vsync pulse", t);
      throw t;
    }
  }

  private static void fire0(long id) {
    synchronized (Vsync.class) {
      armed = false;
    }
    Object r = RECEIVERS.get(id).get();
    if (r == null) return;
    long ts = System.nanoTime();
    if (paced && lastTick != 0 && ts - lastTick < INTERVAL_NS) ts = lastTick + INTERVAL_NS;
    lastTick = ts;
    Object data = Reflect.get(r, "mVsyncEventData");
    Object[] timelines = (Object[]) Reflect.get(data, "frameTimelines");
    Object t0 = timelines[0];
    Reflect.set(t0, "vsyncId", (long) frame + 1);
    Reflect.set(t0, "expectedPresentationTime", ts + INTERVAL_NS);
    Reflect.set(t0, "deadline", ts + INTERVAL_NS - 2_000_000L);
    Reflect.set(data, "preferredFrameTimelineIndex", 0);
    Reflect.set(data, "frameTimelinesLength", 1);
    Reflect.set(data, "frameInterval", INTERVAL_NS);
    pulses++;
    if (pulses < 5) Log.i("vsync pulse " + pulses);
    Frames.onVsync(System.nanoTime());
    Reflect.call(r, "dispatchVsync", ts, 0L, frame++);
  }
}
