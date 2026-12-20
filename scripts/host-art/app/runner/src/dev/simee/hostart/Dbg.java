package dev.simee.hostart;

import android.content.res.ApkAssets;
import android.content.res.AssetManager;
import android.content.res.XmlResourceParser;

/** Experiments, run as `Dbg <apk>` in place of Boot: what the native XML parser says of an APK's manifest. */
public final class Dbg {
  private Dbg() {}

  /** `Dbg classes <file>`: which of the listed classes (one per line, with slashes) the boot class path lacks. */
  static void missingClasses(String file) throws Exception {
    for (String l : java.nio.file.Files.readAllLines(java.nio.file.Paths.get(file))) {
      String n = l.trim().replace('/', '.');
      if (n.isEmpty() || n.startsWith("[")) continue;
      try {
        Class.forName(n, false, null);
      } catch (Throwable t) {
        System.out.println("MISSING " + n + " " + t.getClass().getSimpleName());
      }
    }
  }

  public static void main(String[] a) throws Exception {
    if (a[0].equals("looper")) {
      System.load(System.getenv("SIMEE_HOST_NATIVES"));
      android.os.Looper.prepareMainLooper();
      android.os.Handler h = new android.os.Handler(android.os.Looper.getMainLooper());
      long t0 = System.nanoTime();
      h.postDelayed(() -> System.out.println("delayed 100 fired after ms " + (System.nanoTime() - t0) / 1e6), 100);
      h.postDelayed(() -> System.out.println("delayed 20 fired after ms " + (System.nanoTime() - t0) / 1e6), 20);
      h.postDelayed(() -> { System.out.println("quit"); android.os.Looper.getMainLooper().quit(); }, 1500);
      android.os.Looper.loop();
      return;
    }
    if (a[0].equals("init")) {
      try {
        Class.forName(a[1]);
      } catch (Throwable t) {
        System.out.println("INIT FAILED " + t);
        for (Throwable c = t.getCause(); c != null; c = c.getCause()) System.out.println("  cause " + c);
      }
      return;
    }
    if (a[0].equals("classes")) {
      missingClasses(a[1]);
      return;
    }
    System.load(System.getenv("SIMEE_HOST_NATIVES"));
    AssetManager.createSystemAssetsInZygoteLocked(false, System.getenv("SIMEE_FRAMEWORK_RES"));
    AssetManager am = new AssetManager();
    ApkAssets aa = ApkAssets.loadFromPath(a[0]);
    am.setApkAssets(new ApkAssets[] {aa}, false);
    if (a.length > 1) {
      // The same bytes through XmlBlock's own byte[] constructor.
      byte[] data = java.nio.file.Files.readAllBytes(java.nio.file.Paths.get(a[1]));
      android.content.res.XmlBlock xb = new android.content.res.XmlBlock(data);
      XmlResourceParser q = xb.newParser();
      for (int i = 0; i < 12; i++) {
        int t;
        try {
          t = q.next();
        } catch (Exception e) {
          System.out.println("bytes: " + e);
          break;
        }
        System.out.println("bytes event " + t + " " + (t == 2 ? q.getName() : ""));
        if (t == 1) break;
      }
    }
    XmlResourceParser p = am.openXmlResourceParser("AndroidManifest.xml");
    for (int i = 0; i < 40; i++) {
      int t = p.next();
      System.out.println("event " + t + " " + (t == 2 ? p.getName() : ""));
      if (t == 1) break;
    }
  }
}
