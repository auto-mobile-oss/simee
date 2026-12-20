package dev.simee.hostart;

/** Frame bookkeeping: how many frames each window has produced, and a wait for the next. */
final class Frames {
  private Frames() {}

  private static final Object LOCK = new Object();
  private static int total;
  static volatile long firstFrameNanos;

  static void onFrame(Surfaces.Queue q) {
    synchronized (LOCK) {
      if (total++ == 0) {
        firstFrameNanos = System.nanoTime();
        Log.i("first frame drawn (window " + q.name + ", " + q.width + "x" + q.height + ")");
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
}
