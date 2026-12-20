package dev.simee.hostart;

import android.app.ActivityThread;
import android.content.res.AssetManager;
import android.graphics.Bitmap;
import java.io.FileOutputStream;

/**
 * The runner's entry point, run by FrameworkProbe's launcher after libandroid_runtime is loaded
 * and the image's properties are set: the app process's own start, on host ART. It does what
 * ActivityThread.main does (it calls it), with the services a device would have given the
 * process already in ServiceManager's cache.
 */
public final class Boot {
  private Boot() {}

  public static void main(String[] args) throws Exception {
    Config cfg = Config.parse(args);
    if (System.getenv("SIMEE_HART_WATCHDOG") != null) watchdog(Long.parseLong(System.getenv("SIMEE_HART_WATCHDOG")));
    Log.i("runner start, apk " + cfg.apk);
    System.load(System.getenv("SIMEE_HOST_NATIVES"));
    Vsync.setPaced(!cfg.unpaced);
    Device dev = new Device(cfg.width, cfg.height, cfg.density);
    // The framework's resources: a device has them at /system/framework/framework-res.apk, which
    // AssetManager reads at the first use; here the file is the image's, wherever it was extracted.
    String frameworkRes = System.getenv("SIMEE_HART_FW") + "/system/framework/framework-res.apk";
    AssetManager.createSystemAssetsInZygoteLocked(false, frameworkRes);
    Apk apk = Apk.load(cfg.apk, cfg.data);
    Log.i("package " + apk.info.packageName + ", activities " + apk.info.activities.length);
    Services.install(cfg, dev, apk);
    if (cfg.sock != null) Server.start(cfg.sock);
    if (cfg.shot != null) {
      Thread t = new Thread(() -> shotAndExit(cfg), "host-art-shot");
      t.setDaemon(true);
      t.start();
    }
    ActivityThread.main(new String[0]);
  }

  /** Debugging: every `secs` seconds, the main thread's stack (where a run that hangs is). */
  private static void watchdog(long secs) {
    Thread main = Thread.currentThread();
    Thread t = new Thread(() -> {
      while (true) {
        try {
          Thread.sleep(secs * 1000);
        } catch (InterruptedException e) {
          return;
        }
        StringBuilder sb = new StringBuilder("watchdog: main thread at");
        StackTraceElement[] st = main.getStackTrace();
        for (int i = 0; i < Math.min(st.length, 25); i++) sb.append("\n    ").append(st[i]);
        Log.i(sb.toString());
      }
    }, "host-art-watchdog");
    t.setDaemon(true);
    t.start();
  }

  /** Level 2: wait for the first frame, let the screen settle, write it and end the process. */
  private static void shotAndExit(Config cfg) {
    try {
      if (!Frames.await(0, cfg.timeoutMs)) {
        Log.i("no frame in " + cfg.timeoutMs + " ms");
        try {
          Log.i("view root: " + Diag.vri());
        } catch (Throwable t) {
          Log.e("view root", t);
        }
        Runtime.getRuntime().halt(3);
      }
      Server.idle(300);
      Surfaces.Queue q = Surfaces.top();
      Bitmap b = q.bitmap();
      try (FileOutputStream o = new FileOutputStream(cfg.shot)) {
        b.compress(Bitmap.CompressFormat.PNG, 100, o);
      }
      Log.i("wrote " + cfg.shot + " (" + b.getWidth() + "x" + b.getHeight() + ", frames " + q.frames + ")");
      Log.i("fake service calls: " + Server.calls());
      System.out.flush();
      Runtime.getRuntime().halt(0);
    } catch (Throwable t) {
      Log.e("screenshot", t);
      Runtime.getRuntime().halt(4);
    }
  }
}
