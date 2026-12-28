// Initializes every class of the given dex jars on host ART and reports what fails, by root
// cause and by package; or, with --calls, calls a few framework APIs instead. Run by
// scripts/host-art/framework-smoke.sh.
//
//   FrameworkProbe <out-dir> [--props <build.prop>] [--load <native lib>] [--fonts <dir>]
//                  [--app <apk>] [--calls <name>,...] <jar>...
//   FrameworkProbe <out-dir> [--props <build.prop>] [--load <native lib>] --main <class> [arg...]
//                  (a launcher: <class> must be on the classpath; the program's own exit stands)
//
// Writes <out-dir>/natives.txt (every native method the classes declare, "class method"),
// <out-dir>/unsatisfied.txt (each UnsatisfiedLinkError message seen) and
// <out-dir>/failures.txt (class, root cause, message), and prints a summary.
//
// --props before --load sets the properties while the native lib loads, which android.os.Build
// needs (see Seed). A second --load adds natives the first lib lacks.
//
// --fonts <dir> loads the system fonts from <dir> (font_fallback.xml and the font files, as
// layoutlib's data/fonts has them) the way Typeface.loadPreinstalledSystemFontMap does from
// /system/etc and /system/fonts, so text measures and draws (#4519).
import dalvik.system.DexFile;
import java.io.*;
import java.lang.reflect.*;
import java.util.*;
import java.util.concurrent.*;

public class FrameworkProbe {
  static String pkg(String c) {
    String[] p = c.split("\\.");
    return p.length > 3 ? p[0] + "." + p[1] + "." + p[2] : c.substring(0, Math.max(0, c.lastIndexOf('.')));
  }

  // Sets each key=value of a build.prop through SystemProperties (the native runtime keeps them
  // in memory); ro.system.product.* also fill in ro.product.*, which a device reads from vendor.
  static int props(String path) throws Exception {
    Method set = Class.forName("android.os.SystemProperties").getMethod("set", String.class, String.class);
    Map<String, String> m = new LinkedHashMap<>();
    try (BufferedReader r = new BufferedReader(new FileReader(path))) {
      for (String l; (l = r.readLine()) != null; ) {
        int eq = l.indexOf('=');
        if (l.startsWith("#") || eq <= 0) continue;
        m.put(l.substring(0, eq).trim(), l.substring(eq + 1).trim());
      }
    }
    for (Map.Entry<String, String> e : new ArrayList<>(m.entrySet())) {
      if (e.getKey().startsWith("ro.system.product.")) {
        m.putIfAbsent("ro.product." + e.getKey().substring("ro.system.product.".length()), e.getValue());
      }
    }
    // A ro.* property is set once; the native runtime presets a few (ro.product.cpu.abilist).
    int n = 0;
    for (Map.Entry<String, String> e : m.entrySet()) {
      try {
        set.invoke(null, e.getKey(), e.getValue());
        n++;
      } catch (InvocationTargetException ex) {
        // Already set.
      }
    }
    return n;
  }

  // The system properties as they are, except that asking for graphics_native_classes first sets
  // the build.prop. layoutlib's JNI_OnLoad registers the core classes' natives (SystemProperties
  // among them), asks System.getProperty for that list, and only then works out
  // ro.product.cpu.abilist from ro.system.product.cpu.abilist64, once: set any later, the list
  // stays empty, and android.os.Build's initializer (so SQLiteDatabase's too) fails indexing it.
  static class Seed extends Properties {
    final String path;
    int count = -1;
    Exception error;

    Seed(Properties real, String path) {
      super(real);
      this.path = path;
    }

    @Override public String getProperty(String key, String def) {
      if (count < 0 && key.equals("graphics_native_classes")) {
        count = 0;
        try {
          count = props(path);
        } catch (Exception e) {
          error = e; // thrown by load: the caller here is native code
        }
      }
      return super.getProperty(key, def);
    }
  }

  // System.load, with the build.prop at <path> (if any) set on the way; how many properties were.
  static int load(String lib, String path) throws Exception {
    if (path == null) {
      System.load(lib);
      return 0;
    }
    Field f = System.class.getDeclaredField("props"); // System.setProperties would copy the Seed
    f.setAccessible(true);
    Properties real = (Properties) f.get(null);
    Seed seed = new Seed(real, path);
    f.set(null, seed);
    try {
      System.load(lib);
    } finally {
      f.set(null, real);
    }
    if (seed.error != null) throw seed.error;
    return seed.count < 0 ? props(path) : seed.count;
  }

  static Throwable root(Throwable t) {
    while (t.getCause() != null && t != t.getCause()) t = t.getCause();
    return t;
  }

  static final long HANG_MS = 2000;

  static ExecutorService newPool(Thread[] worker) {
    return Executors.newSingleThreadExecutor(r -> {
      Thread t = new Thread(r, "init");
      t.setDaemon(true);
      worker[0] = t;
      return t;
    });
  }

  // Typeface.loadPreinstalledSystemFontMap with the directories as arguments; reflection, since
  // these are hidden APIs whose signatures move between releases.
  @SuppressWarnings("unchecked")
  static int fonts(String dir) throws Exception {
    Class<?> sf = Class.forName("android.graphics.fonts.SystemFonts");
    Class<?> tf = Class.forName("android.graphics.Typeface");
    Class<?> fc = Class.forName("android.text.FontConfig");
    Method internal = sf.getDeclaredMethod("getSystemFontConfigInternal", String.class, String.class,
        String.class, String.class, Map.class, long.class, int.class);
    internal.setAccessible(true);
    String d = dir.endsWith("/") ? dir : dir + "/";
    Object config = internal.invoke(null, d + "font_fallback.xml", d, d + "no-oem.xml", d,
        new HashMap<String, File>(), 0L, 0);
    Map<String, ?> fallback = (Map<String, ?>) sf.getMethod("buildSystemFallback", fc).invoke(null, config);
    Map<String, ?> faces = (Map<String, ?>) sf.getMethod("buildSystemTypefaces", fc, Map.class)
        .invoke(null, config, fallback);
    tf.getMethod("initSystemDefaultTypefaces", Map.class, List.class, Map.class)
        .invoke(null, fallback, fc.getMethod("getAliases").invoke(config), faces);
    // setSystemFontMap writes Typeface's static finals (DEFAULT, ...) through JNI. ART 16 aborts on
    // that unless the process targets API 36 or earlier, and a host runtime has no target. Only for
    // this call: with a target, ART also verifies dex files in the background and leaves a .vdex
    // beside them, which the macOS build can't open.
    Class<?> vm = Class.forName("dalvik.system.VMRuntime");
    Object runtime = vm.getMethod("getRuntime").invoke(null);
    Method target = vm.getDeclaredMethod("setTargetSdkVersionNative", int.class);
    target.setAccessible(true);
    target.invoke(runtime, 36);
    try {
      tf.getMethod("setSystemFontMap", Map.class).invoke(null, faces);
    } finally {
      target.invoke(runtime, 0); // none again
    }
    return faces.size();
  }

  static void inc(Map<String, Integer> m, String k) { m.merge(k, 1, Integer::sum); }

  @SuppressWarnings("deprecation")
  // The system's resources, which Resources.getSystem would look for in /system/framework: what
  // AssetManager.createSystemAssetsInZygoteLocked does, less the image's overlays, whose lookup
  // needs a digest and so Conscrypt's native library, which not every host ART has.
  static void frameworkRes(String apk) throws Exception {
    Class<?> am = Class.forName("android.content.res.AssetManager"), one = Class.forName("android.content.res.ApkAssets");
    int system = one.getDeclaredField("PROPERTY_SYSTEM").getInt(null);
    Object apks = java.lang.reflect.Array.newInstance(one, 1);
    java.lang.reflect.Array.set(apks, 0, one.getMethod("loadFromPath", String.class, int.class).invoke(null, apk, system));
    setStatic(am, "sSystemApkAssets", apks);
    setStatic(am, "sSystemApkAssetsSet", Class.forName("android.util.ArraySet").getConstructor(Object[].class).newInstance((Object) apks));
    java.lang.reflect.Constructor<?> make = am.getDeclaredConstructor(boolean.class);
    make.setAccessible(true);
    Object assets = make.newInstance(true);
    am.getMethod("setApkAssets", apks.getClass(), boolean.class).invoke(assets, apks, false);
    setStatic(am, "sSystem", assets);
  }

  static void setStatic(Class<?> c, String field, Object value) throws Exception {
    java.lang.reflect.Field f = c.getDeclaredField(field);
    f.setAccessible(true);
    f.set(null, value);
  }

  public static void main(String[] a) throws Exception {
    File out = new File(a[0]);
    out.mkdirs();
    int i = 1;
    String[] calls = null;
    String app = null, props = null;
    while (i + 1 < a.length && a[i].startsWith("--")) {
      if (a[i].equals("--load")) {
        long t = System.nanoTime();
        int n = load(a[i + 1], props);
        System.out.printf("loaded %s in %.0f ms%n", a[i + 1], (System.nanoTime() - t) / 1e6);
        if (props != null) System.out.printf("set %d system properties from %s%n", n, props);
        props = null; // the first lib's: another adds natives to it
      } else if (a[i].equals("--props")) {
        props = a[i + 1];
      } else if (a[i].equals("--framework-res")) {
        frameworkRes(a[i + 1]);
      } else if (a[i].equals("--fonts")) {
        System.out.printf("loaded %d system typefaces from %s%n", fonts(a[i + 1]), a[i + 1]);
      } else if (a[i].equals("--main")) {
        // A launcher: the native lib loaded and the properties set, run that class's main.
        Class.forName(a[i + 1]).getMethod("main", String[].class)
            .invoke(null, (Object) Arrays.copyOfRange(a, i + 2, a.length));
        System.out.flush();
        Runtime.getRuntime().halt(0);
      } else if (a[i].equals("--app")) {
        app = a[i + 1];
      } else if (a[i].equals("--calls")) {
        calls = a[i + 1].split(",");
      }
      i += 2;
    }
    Thread[] worker = new Thread[1];
    ExecutorService pool = newPool(worker);
    if (calls != null) {
      runCalls(calls, pool, worker);
      System.out.flush();
      Runtime.getRuntime().halt(0);
    }
    // With --app, the classes of that APK (its own loader, as an app process has); otherwise those
    // of the boot jars given.
    List<String> names = new ArrayList<>();
    ClassLoader cl = app != null
        ? new dalvik.system.PathClassLoader(app, FrameworkProbe.class.getClassLoader())
        : FrameworkProbe.class.getClassLoader();
    if (app != null) {
      DexFile d = new DexFile(app);
      for (Enumeration<String> e = d.entries(); e.hasMoreElements(); ) names.add(e.nextElement());
      d.close();
    } else {
      for (; i < a.length; i++) {
        DexFile d = new DexFile(a[i]);
        for (Enumeration<String> e = d.entries(); e.hasMoreElements(); ) names.add(e.nextElement());
        d.close();
      }
    }
    PrintWriter natives = new PrintWriter(new File(out, "natives.txt"));
    PrintWriter failures = new PrintWriter(new File(out, "failures.txt"));
    Set<String> unsatisfied = new TreeSet<>();
    Map<String, Integer> errs = new TreeMap<>(), byPkg = new TreeMap<>(), pkgTotal = new TreeMap<>();
    int ok = 0, declared = 0;
    long t0 = System.nanoTime();
    for (String n : names) {
      inc(pkgTotal, pkg(n));
      try {
        Class<?> c = Class.forName(n, false, cl);
        for (Method m : c.getDeclaredMethods()) {
          if (Modifier.isNative(m.getModifiers())) {
            natives.println(n + " " + m.getName());
            declared++;
          }
        }
      } catch (Throwable t) {
        // Declared natives of a class that can't even load are not counted.
      }
      // Each initializer runs on a worker with a deadline: one that blocks (waiting on a service, a
      // looper or another class's lock) is reported as a Timeout and left behind.
      Future<?> f = pool.submit(() -> { Class.forName(n, true, cl); return null; });
      try {
        f.get(HANG_MS, TimeUnit.MILLISECONDS);
        ok++;
      } catch (Throwable t) {
        Throwable r = t instanceof ExecutionException ? root(t.getCause()) : t;
        if (t instanceof TimeoutException) {
          StackTraceElement[] st = worker[0].getStackTrace();
          r = new TimeoutException("blocked in " + (st.length > 0 ? st[0] + " < " + (st.length > 1 ? st[1] : "") : "?"));
          pool.shutdownNow();
          pool = newPool(worker);
        }
        String k = r.getClass().getSimpleName();
        inc(errs, k);
        inc(byPkg, pkg(n));
        String msg = String.valueOf(r.getMessage()).replace('\n', ' ');
        StackTraceElement[] st = r.getStackTrace();
        String at = st.length > 0 ? st[0].toString() : "?";
        failures.println(n + "\t" + k + "\t" + msg + "\tat " + at);
        if (r instanceof UnsatisfiedLinkError) unsatisfied.add(msg);
      }
    }
    double ms = (System.nanoTime() - t0) / 1e6;
    natives.close();
    failures.close();
    try (PrintWriter w = new PrintWriter(new File(out, "unsatisfied.txt"))) {
      for (String s : unsatisfied) w.println(s);
    }
    System.out.printf("classes=%d initialized=%d failed=%d ms=%.0f declared_natives=%d distinct_unsatisfied=%d%n",
        names.size(), ok, names.size() - ok, ms, declared, unsatisfied.size());
    System.out.println("failures by root cause: " + errs);
    List<Map.Entry<String, Integer>> top = new ArrayList<>(byPkg.entrySet());
    top.sort((x, y) -> y.getValue() - x.getValue());
    StringBuilder sb = new StringBuilder("failed by package (failed/total): ");
    for (int j = 0; j < Math.min(15, top.size()); j++) {
      Map.Entry<String, Integer> e = top.get(j);
      sb.append(e.getKey()).append(' ').append(e.getValue()).append('/').append(pkgTotal.get(e.getKey())).append(", ");
    }
    System.out.println(sb);
    System.out.flush();
    Runtime.getRuntime().halt(0);
  }

  static void runCalls(String[] calls, ExecutorService pool, Thread[] worker) {
    for (String c : calls) {
      Future<Object> f = pool.submit(() -> call(c));
      try {
        System.out.println("call " + c + " -> " + f.get(HANG_MS, TimeUnit.MILLISECONDS));
      } catch (TimeoutException t) {
        System.out.println("call " + c + " TIMEOUT");
        pool.shutdownNow();
        pool = newPool(worker);
      } catch (Throwable t) {
        System.out.println("call " + c + " FAILED " + root(t instanceof ExecutionException ? t.getCause() : t));
      }
    }
  }

  // Draws a known picture (a blue 4x3 rectangle at (2, 1) on red) and compares every pixel as
  // Bitmap.getPixels gives it, with an offset and a stride wider than the rows, whose padding must
  // stay as it was; then the same for a patch written with setPixels. Both natives take ten
  // arguments, so two go on the stack, where a wrong native calling convention shows (#4666).
  static Object pixels() {
    int w = 9, h = 6, off = 3, stride = 11, pad = 0x01020304, red = 0xffff0000, blue = 0xff0000ff, green = 0xff00ff00;
    android.graphics.Bitmap b = android.graphics.Bitmap.createBitmap(w, h, android.graphics.Bitmap.Config.ARGB_8888);
    android.graphics.Canvas canvas = new android.graphics.Canvas(b);
    canvas.drawColor(red);
    android.graphics.Paint p = new android.graphics.Paint();
    p.setColor(blue);
    canvas.drawRect(2, 1, 6, 4, p);
    int compared = 0;
    for (int pass = 0; pass < 2; pass++) {
      if (pass == 1) b.setPixels(new int[] {green, green, pad, green, green, pad}, 0, 3, 7, 4, 2, 2);
      int[] got = new int[off + stride * h];
      Arrays.fill(got, pad);
      b.getPixels(got, off, stride, 0, 0, w, h);
      for (int i = 0; i < got.length; i++) {
        int x = i < off ? w : (i - off) % stride, y = i < off ? 0 : (i - off) / stride;
        int want = x >= w ? pad : pass == 1 && x >= 7 && y >= 4 ? green : x >= 2 && x < 6 && y >= 1 && y < 4 ? blue : red;
        if (got[i] != want) {
          throw new AssertionError((pass == 0 ? "drawn" : "setPixels") + ": (" + x + "," + y + ") is " + Integer.toHexString(got[i]) + ", not " + Integer.toHexString(want));
        }
        compared++;
      }
    }
    return compared + " as drawn";
  }

  static Object call(String c) throws Exception {
    switch (c) {
      case "uri": return android.net.Uri.parse("https://example.com/a?b=c").getQueryParameter("b");
      case "textutils": return android.text.TextUtils.join(",", new String[] {"a", "b"});
      case "arraymap": { android.util.ArrayMap<String, Integer> m = new android.util.ArrayMap<>(); m.put("x", 1); return m; }
      case "bundle": { android.os.Bundle b = new android.os.Bundle(); b.putString("k", "v"); return b.getString("k"); }
      case "log": return android.util.Log.d("probe", "hello");
      case "sparsearray": { android.util.SparseArray<String> s = new android.util.SparseArray<>(); s.put(3, "x"); return s.get(3); }
      case "rect": return new android.graphics.Rect(0, 0, 10, 20).height();
      case "color": return Integer.toHexString(android.graphics.Color.parseColor("#ff8800"));
      case "systemclock": return android.os.SystemClock.uptimeMillis() > 0;
      case "systemproperties": {
        Method get = Class.forName("android.os.SystemProperties").getMethod("get", String.class, String.class);
        StringBuilder sb = new StringBuilder();
        for (String k : new String[] {"ro.build.version.sdk", "ro.product.cpu.abilist", "ro.product.cpu.abilist64"}) sb.append(k).append('=').append(get.invoke(null, k, "unset")).append(' ');
        // The same property through a Handle, whose getters are @CriticalNative.
        Object handle = Class.forName("android.os.SystemProperties").getMethod("find", String.class).invoke(null, "ro.build.version.sdk");
        return sb + "handle=" + (handle == null ? null : handle.getClass().getMethod("getInt", int.class).invoke(handle, -1));
      }
      case "looper": { android.os.Looper.prepare(); return android.os.Looper.myLooper() != null; }
      case "parcel": { android.os.Parcel p = android.os.Parcel.obtain(); p.writeInt(42); p.setDataPosition(0); int v = p.readInt(); p.recycle(); return v; }
      // What a Bundle holds, through the bytes of one parcel into another.
      case "bundleparcel": {
        android.os.Bundle b = new android.os.Bundle(), nested = new android.os.Bundle();
        nested.putDouble("d", 2.5);
        b.putString("s", "\u00e9t\u00e9");
        b.putLong("l", 1L << 40);
        b.putByteArray("b", new byte[] {1, 2, 3});
        b.putParcelable("r", new android.graphics.Rect(1, 2, 3, 4));
        b.putBundle("n", nested);
        android.os.Parcel p = android.os.Parcel.obtain(), q = android.os.Parcel.obtain();
        b.writeToParcel(p, 0);
        byte[] bytes = p.marshall();
        q.unmarshall(bytes, 0, bytes.length);
        q.setDataPosition(0);
        android.os.Bundle r = android.os.Bundle.CREATOR.createFromParcel(q);
        String got = r.getString("s") + " " + r.getLong("l") + " " + Arrays.toString(r.getByteArray("b")) + " " + r.getParcelable("r") + " " + r.getBundle("n").getDouble("d");
        if (!got.equals("\u00e9t\u00e9 1099511627776 [1, 2, 3] Rect(1, 2 - 3, 4) 2.5")) throw new AssertionError(got);
        return bytes.length + " bytes";
      }
      // Messages from this thread to a HandlerThread's looper: one now, one after 50 ms.
      case "handlerthread": {
        android.os.HandlerThread t = new android.os.HandlerThread("probe");
        t.start();
        android.os.Handler h = new android.os.Handler(t.getLooper());
        BlockingQueue<String> got = new LinkedBlockingQueue<>();
        long start = System.nanoTime();
        h.postDelayed(() -> got.add("late"), 50);
        h.post(() -> got.add("now on " + Thread.currentThread().getName()));
        String order = got.poll(1, TimeUnit.SECONDS) + ", " + got.poll(1, TimeUnit.SECONDS);
        long ms = (System.nanoTime() - start) / 1000000;
        t.quit();
        t.join(1000);
        if (!order.equals("now on probe, late") || ms < 50 || t.isAlive()) throw new AssertionError(order + " after " + ms + " ms, alive " + t.isAlive());
        return order;
      }
      case "matrix": { android.graphics.Matrix m = new android.graphics.Matrix(); m.setScale(2, 3); float[] v = new float[9]; m.getValues(v); return v[0] + "," + v[4]; }
      case "path": { android.graphics.Path p = new android.graphics.Path(); p.addRect(0, 0, 10, 10, android.graphics.Path.Direction.CW); android.graphics.RectF r = new android.graphics.RectF(); p.computeBounds(r, true); return r; }
      case "bitmap": { android.graphics.Bitmap b = android.graphics.Bitmap.createBitmap(4, 4, android.graphics.Bitmap.Config.ARGB_8888); b.setPixel(1, 1, 0xff00ff00); return Integer.toHexString(b.getPixel(1, 1)); }
      case "pixels": return pixels();
      case "canvas": { android.graphics.Bitmap b = android.graphics.Bitmap.createBitmap(4, 4, android.graphics.Bitmap.Config.ARGB_8888); new android.graphics.Canvas(b).drawColor(0xffff0000); return Integer.toHexString(b.getPixel(2, 2)); }
      case "paint": { android.graphics.Paint p = new android.graphics.Paint(); p.setTextSize(20); return p.measureText("hello"); }
      case "glyphs": {
        android.graphics.text.PositionedGlyphs g = android.graphics.text.TextRunShaper.shapeTextRun("hello", 0, 5, 0, 5, 0, 0, false, new android.graphics.Paint());
        return g.glyphCount() + " glyphs, advance " + g.getAdvance();
      }
      // Two words a line: line breaking (minikin) and the font's own metrics.
      case "staticlayout": {
        android.text.TextPaint p = new android.text.TextPaint();
        p.setTextSize(20);
        String text = "hello world hello world";
        int width = (int) Math.ceil(p.measureText("hello world"));
        android.text.StaticLayout l = android.text.StaticLayout.Builder.obtain(text, 0, text.length(), p, width).build();
        if (l.getLineCount() != 2 || l.getLineStart(1) != 12 || l.getHeight() <= 20) {
          throw new AssertionError(l.getLineCount() + " lines, the second from " + l.getLineStart(l.getLineCount() - 1) + ", height " + l.getHeight());
        }
        return l.getLineCount() + " lines, height " + l.getHeight();
      }
      case "motionevent": {
        android.view.MotionEvent m = android.view.MotionEvent.obtain(10, 20, android.view.MotionEvent.ACTION_MOVE, 3, 4, 5);
        String got = "action " + m.getAction() + " at " + m.getX() + "," + m.getY() + " meta " + m.getMetaState();
        if (!got.equals("action 2 at 3.0,4.0 meta 5")) throw new AssertionError(got);
        return got;
      }
      case "build": return android.os.Build.VERSION.SDK_INT + " " + Arrays.toString(android.os.Build.SUPPORTED_ABIS);
      case "sqlite": {
        android.database.sqlite.SQLiteDatabase db = android.database.sqlite.SQLiteDatabase.create(null);
        db.execSQL("create table t(x)");
        db.execSQL("insert into t values (7)");
        android.database.Cursor cur = db.rawQuery("select x from t", null);
        cur.moveToFirst();
        int v = cur.getInt(0);
        cur.close();
        db.close();
        return v;
      }
      case "json": return new org.json.JSONObject("{\"a\":[1,2]}").getJSONArray("a").length();
      case "spannable": { android.text.SpannableString s = new android.text.SpannableString("hello"); s.setSpan(new android.text.style.StyleSpan(1), 0, 2, 0); return s.getSpans(0, 5, Object.class).length; }
    }
    return null;
  }
}
