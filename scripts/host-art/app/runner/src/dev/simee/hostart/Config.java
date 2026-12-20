package dev.simee.hostart;

import java.io.File;

/** The runner's command line: what to run and on what virtual device. */
final class Config {
  String apk;
  String activity;
  int width = 1080;
  int height = 2400;
  int density = 420;
  String sock;
  File out = new File("out");
  File data = new File("data");
  /** After the first frame, write this PNG and exit (level 2); with no socket. */
  String shot;
  boolean unpaced;
  long timeoutMs = 120_000;

  static Config parse(String[] a) {
    Config c = new Config();
    for (int i = 0; i < a.length; i++) {
      switch (a[i]) {
        case "--apk": c.apk = a[++i]; break;
        case "--activity": c.activity = a[++i]; break;
        case "--size": {
          String[] wh = a[++i].split("x");
          c.width = Integer.parseInt(wh[0]);
          c.height = Integer.parseInt(wh[1]);
          break;
        }
        case "--density": c.density = Integer.parseInt(a[++i]); break;
        case "--sock": c.sock = a[++i]; break;
        case "--out": c.out = new File(a[++i]); break;
        case "--data": c.data = new File(a[++i]); break;
        case "--shot": c.shot = a[++i]; break;
        case "--unpaced": c.unpaced = true; break;
        case "--timeout-ms": c.timeoutMs = Long.parseLong(a[++i]); break;
        default: throw new IllegalArgumentException("unknown option " + a[i]);
      }
    }
    if (c.apk == null) throw new IllegalArgumentException("--apk is required");
    return c;
  }
}
