package dev.simee.hostart;

import android.graphics.Bitmap;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.UnixSocketAddress;
import java.io.BufferedReader;
import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStreamReader;
import java.io.PrintWriter;
import java.nio.charset.StandardCharsets;
import java.util.Map;

/**
 * The control socket: one line in, one line out, on a Unix socket. Commands:
 *
 *   tap X Y [PRESS_MS]          taps X Y (press 10 ms by default)
 *   taps X Y GAP_MS [PRESS_MS]  two taps, GAP_MS from the first one's up to the second one's down
 *   swipe X1 Y1 X2 Y2 [MS]      a swipe (300 ms by default)
 *   text STRING                 text into the focused view, through its InputConnection
 *   key CODE | back | home      a key event (back is 4)
 *   screenshot PATH             the top window's last frame as a PNG
 *   observe                     the view tree as JSON (accessibility nodes)
 *   idle [MS]                   waits until nothing is drawing for MS (default 200)
 *   sample start|stop           per-frame costs: start, then stop answers the statistics as JSON
 *   top                         the top Activity's class and the stack depth
 *   stats                       frames, vsync pulses, fake service calls
 *   quit                        ends the process
 *
 * Replies are "ok ..." or "err ...", one line; observe's reply is the JSON.
 */
final class Server {
  private Server() {}

  static void start(String path) throws ErrnoException, java.net.SocketException {
    new java.io.File(path).delete();
    FileDescriptor srv = Os.socket(OsConstants.AF_UNIX, OsConstants.SOCK_STREAM, 0);
    Os.bind(srv, UnixSocketAddress.createFileSystem(path));
    Os.listen(srv, 4);
    Thread t = new Thread(() -> {
      while (true) {
        try {
          FileDescriptor c = Os.accept(srv, null);
          new Thread(() -> serve(c), "host-art-client").start();
        } catch (ErrnoException | java.net.SocketException e) {
          Log.e("accept", e);
          return;
        }
      }
    }, "host-art-server");
    t.setDaemon(true);
    t.start();
    Log.i("control socket " + path);
  }

  private static void serve(FileDescriptor fd) {
    try (BufferedReader in = new BufferedReader(new InputStreamReader(new FileInputStream(fd), StandardCharsets.UTF_8));
        PrintWriter out = new PrintWriter(new FileOutputStream(fd), true, StandardCharsets.UTF_8)) {
      for (String line; (line = in.readLine()) != null; ) {
        long t0 = System.nanoTime();
        String reply;
        try {
          reply = handle(line.trim());
        } catch (Throwable t) {
          Log.e("command '" + line + "'", t);
          reply = "err " + t;
        }
        if (reply.startsWith("ok")) reply += String.format(" ms=%.1f", (System.nanoTime() - t0) / 1e6);
        out.println(reply);
        if (line.trim().equals("quit")) {
          Runtime.getRuntime().halt(0);
        }
      }
    } catch (Exception e) {
      Log.e("client", e);
    }
  }

  private static float f(String s) {
    return Float.parseFloat(s);
  }

  static String handle(String line) throws Exception {
    String[] a = line.split(" ", 2);
    String[] p = a.length > 1 ? a[1].split(" ") : new String[0];
    switch (a[0]) {
      case "tap":
        Input.tap(f(p[0]), f(p[1]), p.length > 2 ? Long.parseLong(p[2]) : 10);
        return "ok";
      case "taps":
        Input.taps(f(p[0]), f(p[1]), p.length > 3 ? Long.parseLong(p[3]) : 5, Long.parseLong(p[2]));
        return "ok";
      case "swipe":
        Input.swipe(f(p[0]), f(p[1]), f(p[2]), f(p[3]), p.length > 4 ? Long.parseLong(p[4]) : 300);
        return "ok";
      case "text":
        Input.text(a[1]);
        return "ok";
      case "key":
        Input.key(Integer.parseInt(p[0]));
        return "ok";
      case "back":
        Input.key(4);
        return "ok";
      case "home":
        Input.key(3);
        return "ok";
      case "screenshot": {
        Surfaces.Queue q = Surfaces.top();
        if (q == null) return "err no frame yet";
        Bitmap b = q.bitmap();
        try (FileOutputStream o = new FileOutputStream(p[0])) {
          b.compress(Bitmap.CompressFormat.PNG, 100, o);
        }
        return "ok " + b.getWidth() + "x" + b.getHeight() + " frames=" + q.frames;
      }
      case "observe":
        return Observe.tree().toString();
      case "idle":
        return idle(p.length > 0 ? Long.parseLong(p[0]) : 200) ? "ok" : "err still drawing";
      case "top": {
        Tasks.Rec top = Tasks.top();
        return "ok " + (top == null ? "none" : top.info.name) + " depth=" + Tasks.depth();
      }
      case "stats":
        return "ok frames=" + Frames.total() + " vsync=" + Vsync.pulses + " " + calls();
      case "sample":
        if (p[0].equals("start")) {
          Frames.startSampling();
          return "ok";
        }
        return "ok " + Frames.stopSampling();
      case "quit":
        return "ok";
      default:
        return "err unknown command " + a[0];
    }
  }

  /** True when no vsync pulse was delivered for quietMs: the app has nothing left to draw. */
  static boolean idle(long quietMs) throws Exception {
    long end = System.nanoTime() + 20_000_000_000L;
    int last = -1;
    long since = System.nanoTime();
    while (System.nanoTime() < end) {
      Main.barrier(5000);
      int now = Vsync.pulses;
      if (now != last) {
        last = now;
        since = System.nanoTime();
      } else if ((System.nanoTime() - since) / 1_000_000 >= quietMs) {
        return true;
      }
      Thread.sleep(5);
    }
    return false;
  }

  static String calls() {
    StringBuilder sb = new StringBuilder("calls={");
    for (Map.Entry<String, java.util.concurrent.atomic.AtomicInteger> e : Fakes.CALLS.entrySet()) {
      sb.append(e.getKey()).append('=').append(e.getValue()).append(',');
    }
    return sb.append('}').toString();
  }
}
