package dev.simee.hostart;

import android.app.Activity;
import android.app.ActivityThread;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewRootImpl;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Input as the window manager's input dispatcher would deliver it: real MotionEvents and
 * KeyEvents, stamped with the uptime clock, enqueued on the top Activity's ViewRootImpl, which runs
 * them through its own input stages (the view tree, the back callbacks, the focus path).
 */
final class Input {
  private Input() {}

  /** The top Activity's view root. */
  static ViewRootImpl root() throws Exception {
    return Main.call(5000, () -> {
      Tasks.Rec top = Tasks.top();
      if (top == null) throw new IllegalStateException("no Activity is showing");
      Activity a = ActivityThread.currentActivityThread().getActivity(top.token);
      if (a == null) throw new IllegalStateException(top.info.name + " has no Activity yet");
      ViewRootImpl r = a.getWindow().getDecorView().getViewRootImpl();
      if (r == null) throw new IllegalStateException(top.info.name + " is not attached to a window yet");
      return r;
    });
  }

  static Activity topActivity() throws Exception {
    return Main.call(5000, () -> {
      Tasks.Rec top = Tasks.top();
      return top == null ? null : ActivityThread.currentActivityThread().getActivity(top.token);
    });
  }

  private static MotionEvent motion(long down, long when, int action, float x, float y) {
    MotionEvent e = MotionEvent.obtain(down, when, action, x, y, 0);
    e.setSource(InputDevice.SOURCE_TOUCHSCREEN);
    return e;
  }

  /** Schedules `step` at each offset (ms from now) on the main thread and waits for the last. */
  private static void schedule(long[] offsets, java.util.function.IntConsumer step) throws Exception {
    CountDownLatch done = new CountDownLatch(offsets.length);
    for (int i = 0; i < offsets.length; i++) {
      final int n = i;
      Main.later(offsets[i], () -> {
        try {
          step.accept(n);
        } finally {
          done.countDown();
        }
      });
    }
    if (!done.await(60, TimeUnit.SECONDS)) throw new IllegalStateException("input did not finish");
  }

  /** A tap: down, then up pressMs later. */
  static void tap(float x, float y, long pressMs) throws Exception {
    ViewRootImpl r = root();
    long[] down = new long[1];
    schedule(new long[] {0, pressMs}, n -> {
      long now = SystemClock.uptimeMillis();
      if (n == 0) down[0] = now;
      r.enqueueInputEvent(motion(down[0], now, n == 0 ? MotionEvent.ACTION_DOWN : MotionEvent.ACTION_UP, x, y));
    });
  }

  /** Two taps; `gapMs` is the time from the first one's up to the second one's down. */
  static void taps(float x, float y, long pressMs, long gapMs) throws Exception {
    ViewRootImpl r = root();
    long[] at = {0, pressMs, pressMs + gapMs, 2 * pressMs + gapMs};
    long[] down = new long[2];
    schedule(at, n -> {
      long now = SystemClock.uptimeMillis();
      if (n % 2 == 0) down[n / 2] = now;
      r.enqueueInputEvent(motion(down[n / 2], now, n % 2 == 0 ? MotionEvent.ACTION_DOWN : MotionEvent.ACTION_UP, x, y));
    });
  }

  /** A swipe: down, moves every 8 ms along the line, up. */
  static void swipe(float x1, float y1, float x2, float y2, long durationMs) throws Exception {
    ViewRootImpl r = root();
    int steps = (int) Math.max(2, durationMs / 8);
    long[] at = new long[steps + 2];
    for (int i = 0; i < at.length; i++) at[i] = (long) (durationMs * (double) Math.max(0, i - 1) / steps);
    long[] down = new long[1];
    schedule(at, n -> {
      long now = SystemClock.uptimeMillis();
      float f = n == 0 ? 0f : Math.min(1f, (n - 1f) / steps);
      float x = x1 + (x2 - x1) * f, y = y1 + (y2 - y1) * f;
      int action = n == 0 ? MotionEvent.ACTION_DOWN : n == at.length - 1 ? MotionEvent.ACTION_UP : MotionEvent.ACTION_MOVE;
      if (n == 0) down[0] = now;
      r.enqueueInputEvent(motion(down[0], now, action, x, y));
    });
  }

  static void key(int keyCode) throws Exception {
    ViewRootImpl r = root();
    schedule(new long[] {0, 5}, n -> {
      long now = SystemClock.uptimeMillis();
      KeyEvent e = new KeyEvent(now, now, n == 0 ? KeyEvent.ACTION_DOWN : KeyEvent.ACTION_UP, keyCode, 0, 0,
          android.view.KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
      r.enqueueInputEvent(e);
    });
  }

  /**
   * Text without an IME: what the input method would send the focused view, through that view's own
   * InputConnection (commitText), so EditText, Compose's text fields and password transformation see
   * the same calls.
   */
  static void text(String s) throws Exception {
    Main.call(10_000, () -> {
      Activity a = topActivity();
      View focus = a == null ? null : a.getCurrentFocus();
      if (focus == null) throw new IllegalStateException("nothing is focused");
      InputConnection ic = focus.onCreateInputConnection(new EditorInfo());
      if (ic == null) throw new IllegalStateException(focus.getClass().getName() + " takes no text input (no InputConnection)");
      ic.commitText(s, 1);
      return null;
    });
  }
}
