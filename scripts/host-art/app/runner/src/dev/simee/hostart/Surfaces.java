package dev.simee.hostart;

import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;

/**
 * The buffer queue behind each window's Surface: an ImageReader, whose Surface the window's real
 * ThreadedRenderer draws into (CPU Skia in libandroid_runtime's null-GPU hwui) and from which the
 * runner reads the last frame. layoutlib draws the same way (its LayoutlibRenderer, AOSP's
 * frameworks/layoutlib, Apache-2.0); here ViewRootImpl itself does the drawing and the runner only
 * answers BLASTBufferQueue's natives.
 */
final class Surfaces {
  private Surfaces() {}

  /** One window's queue. */
  static final class Queue {
    final long id;
    final String name;
    ImageReader reader;
    Surface surface;
    int width, height;
    volatile Image latest;
    volatile int frames;
    volatile long lastFrameNanos;

    Queue(long id, String name) {
      this.id = id;
      this.name = name;
    }

    synchronized void onImage(ImageReader r) {
      Image img = r.acquireLatestImage();
      if (img == null) return;
      Image old = latest;
      latest = img;
      frames++;
      lastFrameNanos = System.nanoTime();
      if (old != null) old.close();
      Frames.onFrame(this);
    }

    /** The latest frame as a Bitmap (a copy), or null before the first. */
    synchronized Bitmap bitmap() {
      Image img = latest;
      if (img == null) return null;
      Image.Plane p = img.getPlanes()[0];
      ByteBuffer buf = p.getBuffer();
      int stride = p.getRowStride() / p.getPixelStride();
      Bitmap full = Bitmap.createBitmap(stride, img.getHeight(), Bitmap.Config.ARGB_8888);
      buf.rewind();
      full.copyPixelsFromBuffer(buf);
      if (stride == img.getWidth()) return full;
      Bitmap cut = Bitmap.createBitmap(full, 0, 0, img.getWidth(), img.getHeight());
      full.recycle();
      return cut;
    }
  }

  private static final AtomicLong NEXT = new AtomicLong(1);
  static final Map<Long, Queue> QUEUES = new ConcurrentHashMap<>();
  private static HandlerThread thread;

  private static synchronized Handler handler() {
    if (thread == null) {
      thread = new HandlerThread("host-art-images");
      thread.start();
    }
    return new Handler(thread.getLooper());
  }

  static long create(String name) {
    long id = NEXT.getAndIncrement();
    QUEUES.put(id, new Queue(id, name));
    Log.i("window surface " + id + " for " + name);
    return id;
  }

  static void update(long id, int w, int h) {
    Log.i("window surface " + id + " update " + w + "x" + h);
    Queue q = QUEUES.get(id);
    if (q == null || w <= 0 || h <= 0) return;
    if (q.reader != null) {
      if (q.width != w || q.height != h) Log.i("window " + q.name + " resized to " + w + "x" + h + ": the queue keeps " + q.width + "x" + q.height);
      return;
    }
    q.width = w;
    q.height = h;
    q.reader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 3);
    q.reader.setOnImageAvailableListener(r -> q.onImage(r), handler());
    q.surface = q.reader.getSurface();
  }

  static Object surface(long id) {
    Queue q = QUEUES.get(id);
    Log.i("window surface " + id + " asked for its Surface: " + (q == null ? "no such queue" : q.surface));
    return q == null ? null : q.surface;
  }

  /** The queue of the window drawn last: what a screenshot shows. */
  static Queue top() {
    Queue best = null;
    for (Queue q : QUEUES.values()) {
      if (q.frames > 0 && (best == null || q.lastFrameNanos > best.lastFrameNanos)) best = q;
    }
    return best;
  }
}
