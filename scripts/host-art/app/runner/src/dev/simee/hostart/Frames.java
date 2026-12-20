package dev.simee.hostart;

import android.view.View;
import android.view.ViewTreeObserver;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import org.json.JSONObject;

/**
 * Frame bookkeeping: how many frames each window produced, a wait for the next, and the cost of
 * each frame split at the pre-draw callback. A frame starts at the vsync pulse (Choreographer's
 * doFrame: input, animation, traversal: measure and layout), reaches the pre-draw callback when
 * layout is done, and ends when the window's buffer arrives (display list recorded and rasterized
 * on CPU). On a device the last part runs on RenderThread on a GPU; here it is CPU Skia, so these
 * are costs of this host, not device frame rates.
 */
final class Frames {
  private Frames() {}

  private static final Object LOCK = new Object();
  private static int total;
  static volatile long firstFrameNanos;

  private static long vsyncAt, preDrawAt;
  private static final List<double[]> SAMPLES = new ArrayList<>(); // layout, draw, total (ms)
  private static boolean sampling;

  static void onVsync(long ts) {
    synchronized (LOCK) {
      vsyncAt = ts;
      preDrawAt = 0;
    }
  }

  static void onPreDraw() {
    synchronized (LOCK) {
      if (preDrawAt == 0) preDrawAt = System.nanoTime();
    }
  }

  static void onFrame(Surfaces.Queue q) {
    long now = System.nanoTime();
    synchronized (LOCK) {
      if (total++ == 0) {
        firstFrameNanos = now;
        Log.i("first frame drawn (window " + q.name + ", " + q.width + "x" + q.height + ")");
      }
      if (sampling && vsyncAt != 0 && preDrawAt != 0 && preDrawAt >= vsyncAt) {
        SAMPLES.add(new double[] {(preDrawAt - vsyncAt) / 1e6, (now - preDrawAt) / 1e6, (now - vsyncAt) / 1e6});
        preDrawAt = 0;
      }
      LOCK.notifyAll();
    }
  }

  static int total() {
    synchronized (LOCK) {
      return total;
    }
  }

  /** Waits until the frame count passes `after`; true if it did within timeoutMs. */
  static boolean await(int after, long timeoutMs) throws InterruptedException {
    long end = System.nanoTime() + timeoutMs * 1_000_000L;
    synchronized (LOCK) {
      while (total <= after) {
        long left = (end - System.nanoTime()) / 1_000_000L;
        if (left <= 0) return false;
        LOCK.wait(left);
      }
      return true;
    }
  }

  private static final ViewTreeObserver.OnPreDrawListener PRE_DRAW = () -> {
    onPreDraw();
    return true;
  };

  /** Starts collecting per-frame costs for the top window. */
  static void startSampling() throws Exception {
    View decor = Input.topActivity().getWindow().getDecorView();
    Main.call(5000, () -> {
      decor.getViewTreeObserver().removeOnPreDrawListener(PRE_DRAW);
      decor.getViewTreeObserver().addOnPreDrawListener(PRE_DRAW);
      return null;
    });
    synchronized (LOCK) {
      SAMPLES.clear();
      sampling = true;
    }
  }

  static JSONObject stopSampling() throws Exception {
    List<double[]> s;
    synchronized (LOCK) {
      sampling = false;
      s = new ArrayList<>(SAMPLES);
    }
    JSONObject o = new JSONObject();
    o.put("frames", s.size());
    String[] names = {"layout_ms", "draw_ms", "total_ms"};
    for (int k = 0; k < 3; k++) {
      List<Double> v = new ArrayList<>();
      for (double[] x : s) v.add(x[k]);
      Collections.sort(v);
      JSONObject m = new JSONObject();
      if (!v.isEmpty()) {
        m.put("median", v.get(v.size() / 2));
        m.put("p95", v.get(Math.min(v.size() - 1, (int) Math.ceil(v.size() * 0.95) - 1)));
        m.put("worst", v.get(v.size() - 1));
      }
      o.put(names[k], m);
    }
    int fit = 0;
    for (double[] x : s) if (x[2] <= 1000.0 / 60) fit++;
    o.put("within_16_7_ms", fit);
    return o;
  }
}
