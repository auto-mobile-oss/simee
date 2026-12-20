package dev.simee.hostart;

import android.app.ActivityThread;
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
    Log.i("runner start, apk " + cfg.apk);
    System.load(System.getenv("SIMEE_HOST_NATIVES"));
    Vsync.setPaced(!cfg.unpaced);
    Device dev = new Device(cfg.width, cfg.height, cfg.density);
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

  /** Level 2: wait for the first frame, let the screen settle, write it and end the process. */
  private static void shotAndExit(Config cfg) {
    try {
      if (!Frames.await(0, cfg.timeoutMs)) {
        Log.i("no frame in " + cfg.timeoutMs + " ms");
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
