package dev.simee.hostart;

import android.os.Handler;
import android.os.Looper;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/** Runs work on the app's main thread (the one ActivityThread's looper owns) and waits for it. */
final class Main {
  private Main() {}

  private static Handler handler;

  static synchronized Handler handler() {
    if (handler == null) handler = new Handler(Looper.getMainLooper());
    return handler;
  }

  static boolean isMain() {
    return Looper.myLooper() == Looper.getMainLooper();
  }

  /** Runs `job` on the main thread and returns its result; a throw there is rethrown here. */
  static <T> T call(long timeoutMs, Callable<T> job) throws Exception {
    if (isMain()) return job.call();
    Object[] box = new Object[2];
    CountDownLatch done = new CountDownLatch(1);
    handler().post(() -> {
      try {
        box[0] = job.call();
      } catch (Throwable t) {
        box[1] = t;
      } finally {
        done.countDown();
      }
    });
    if (!done.await(timeoutMs, TimeUnit.MILLISECONDS)) throw new IllegalStateException("the main thread did not answer in " + timeoutMs + " ms");
    if (box[1] instanceof Exception) throw (Exception) box[1];
    if (box[1] != null) throw new IllegalStateException((Throwable) box[1]);
    @SuppressWarnings("unchecked")
    T r = (T) box[0];
    return r;
  }

  /** Posts `job` to run `delayMs` from now on the main thread. */
  static void later(long delayMs, Runnable job) {
    handler().postDelayed(job, delayMs);
  }

  /** Waits until the main looper has run everything queued before this call. */
  static void barrier(long timeoutMs) throws Exception {
    call(timeoutMs, () -> null);
  }
}
