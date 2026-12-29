// The same tests on host ART and on a booted device (scripts/bench/host-art-tests.sh): plain
// Android framework code, no JUnit, no instrumentation, so one dex runs unchanged under
// `dalvikvm64` on a Linux host and `app_process` on a device. Each public void test*() method
// of each class below is a test; a test passes when it returns.
//
//   Suite [repeat]    prints one line per failure and
//                     "suite tests=N passed=P failed=F ms=X" (X: the tests alone, in-process)
//
// The tests stay inside what host ART runs today with layoutlib's natives (docs/research/host-art.md
// section 9): no Binder.
import android.app.Application;
import android.content.pm.ApplicationInfo;
import android.database.Cursor;
import android.database.sqlite.SQLiteDatabase;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Parcel;
import android.text.SpannableStringBuilder;
import android.text.StaticLayout;
import android.text.TextPaint;
import android.text.TextUtils;
import android.text.style.StyleSpan;
import android.util.ArrayMap;
import android.util.ArraySet;
import android.util.Base64;
import android.util.LongSparseArray;
import android.util.LruCache;
import android.util.Patterns;
import android.util.SparseArray;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.json.JSONArray;
import org.json.JSONObject;

public class Suite {
  static void check(boolean ok, String what) {
    if (!ok) throw new AssertionError(what);
  }

  static void eq(Object want, Object got) {
    if (want == null ? got != null : !want.equals(got)) throw new AssertionError("want " + want + ", got " + got);
  }

  public static class UriTests {
    public void testParseQuery() {
      for (int i = 0; i < 2000; i++) {
        Uri u = Uri.parse("https://example.com/a/b?x=" + i + "&y=two#frag");
        eq(String.valueOf(i), u.getQueryParameter("x"));
        eq("frag", u.getFragment());
        eq(2, u.getPathSegments().size());
      }
    }

    public void testBuilder() {
      Uri u = new Uri.Builder().scheme("content").authority("simee.test").appendPath("items")
          .appendQueryParameter("q", "a b&c").build();
      eq("content://simee.test/items?q=a%20b%26c", u.toString());
      eq("a b&c", u.getQueryParameter("q"));
    }
  }

  public static class ParcelTests {
    public void testPrimitives() {
      Parcel p = Parcel.obtain();
      for (int i = 0; i < 5000; i++) {
        p.writeInt(i);
        p.writeLong(i * 3L);
        p.writeString("s" + i);
      }
      p.setDataPosition(0);
      for (int i = 0; i < 5000; i++) {
        eq(i, p.readInt());
        eq(i * 3L, p.readLong());
        eq("s" + i, p.readString());
      }
      p.recycle();
    }

    public void testBundleRoundTrip() {
      Bundle b = new Bundle();
      b.putString("name", "simee");
      b.putInt("n", 42);
      b.putIntArray("xs", new int[] {1, 2, 3});
      Bundle inner = new Bundle();
      inner.putBoolean("ok", true);
      b.putBundle("inner", inner);
      Parcel p = Parcel.obtain();
      p.writeBundle(b);
      p.setDataPosition(0);
      Bundle back = p.readBundle(Suite.class.getClassLoader());
      p.recycle();
      eq("simee", back.getString("name"));
      eq(42, back.getInt("n"));
      eq(3, back.getIntArray("xs").length);
      check(back.getBundle("inner").getBoolean("ok"), "inner bundle");
    }
  }

  public static class JsonTests {
    public void testBuildAndParse() throws Exception {
      JSONArray items = new JSONArray();
      for (int i = 0; i < 500; i++) items.put(new JSONObject().put("id", i).put("name", "item" + i));
      String text = new JSONObject().put("items", items).toString();
      JSONArray back = new JSONObject(text).getJSONArray("items");
      eq(500, back.length());
      eq("item499", back.getJSONObject(499).getString("name"));
    }
  }

  public static class TextTests {
    public void testUtils() {
      String[] parts = TextUtils.split("a,b,,c", ",");
      eq(4, parts.length);
      eq("a|b||c", TextUtils.join("|", parts));
      check(TextUtils.isEmpty(""), "isEmpty");
      eq("hello", TextUtils.htmlEncode("hello"));
    }

    public void testSpans() {
      SpannableStringBuilder s = new SpannableStringBuilder();
      for (int i = 0; i < 300; i++) {
        int start = s.length();
        s.append("word").append(' ');
        s.setSpan(new StyleSpan(i % 3), start, start + 4, 0);
      }
      eq(300, s.getSpans(0, s.length(), StyleSpan.class).length);
    }

    public void testPatterns() {
      check(Patterns.EMAIL_ADDRESS.matcher("dev@example.com").matches(), "email");
      check(Patterns.WEB_URL.matcher("https://example.com/x").matches(), "url");
      eq("aGVsbG8gc2ltZWU=", Base64.encodeToString("hello simee".getBytes(), Base64.NO_WRAP));
    }

    // Sizes depend on the fonts, which differ between the two arms: only what holds for any.
    public void testMeasureAndWrap() throws Exception {
      TextPaint p = new TextPaint();
      p.setTextSize(20);
      float one = p.measureText("hello world");
      check(one > 20 && p.measureText("hello world hello world") > 2 * one, "one line measures " + one);
      String text = "hello world hello world";
      StaticLayout.Builder b = StaticLayout.Builder.obtain(text, 0, text.length(), p, (int) Math.ceil(one));
      boolean set = setApplication();
      StaticLayout l = b.build();
      if (set) set(Class.forName("android.app.ActivityThread"), "sCurrentActivityThread", null, null);
      eq(2, l.getLineCount());
      eq(12, l.getLineStart(1));
      check(l.getHeight() > 20, "height " + l.getHeight());
    }
  }

  public static class DatabaseTests {
    public void testInMemory() {
      SQLiteDatabase db = SQLiteDatabase.create(null);
      db.execSQL("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)");
      db.beginTransaction();
      for (int i = 0; i < 200; i++) db.execSQL("INSERT INTO t (name) VALUES (?)", new Object[] {"n" + i});
      db.setTransactionSuccessful();
      db.endTransaction();
      try (Cursor c = db.rawQuery("SELECT id, name FROM t WHERE name = ?", new String[] {"n41"})) {
        check(c.moveToFirst(), "a row");
        eq(42, c.getInt(0));
        eq("n41", c.getString(1));
      }
      db.close();
    }
  }

  public static class CollectionTests {
    public void testArrayMapAndSet() {
      ArrayMap<String, Integer> m = new ArrayMap<>();
      ArraySet<Integer> s = new ArraySet<>();
      for (int i = 0; i < 3000; i++) {
        m.put("k" + i, i);
        s.add(i % 1000);
      }
      eq(3000, m.size());
      eq(1000, s.size());
      eq(2999, m.get("k2999"));
    }

    public void testSparseArrays() {
      SparseArray<String> a = new SparseArray<>();
      LongSparseArray<String> b = new LongSparseArray<>();
      for (int i = 0; i < 3000; i++) {
        a.put(i * 7, "v" + i);
        b.put(i * 7L << 20, "v" + i);
      }
      eq("v100", a.get(700));
      eq("v100", b.get(700L << 20));
    }

    public void testLruCache() {
      LruCache<Integer, String> c = new LruCache<>(100);
      for (int i = 0; i < 1000; i++) c.put(i, "v" + i);
      eq(100, c.size());
      check(c.get(0) == null, "evicted");
      eq("v999", c.get(999));
    }
  }

  public static class GraphicsTests {
    public void testMatrix() {
      Matrix m = new Matrix();
      m.setRotate(90);
      m.postTranslate(10, 0);
      float[] pts = {1, 0};
      m.mapPoints(pts);
      check(Math.abs(pts[0] - 10) < 1e-4 && Math.abs(pts[1] - 1) < 1e-4, "mapped " + pts[0] + "," + pts[1]);
      Matrix inv = new Matrix();
      check(m.invert(inv), "invertible");
    }

    public void testPath() {
      Path p = new Path();
      p.addRect(0, 0, 10, 10, Path.Direction.CW);
      Path q = new Path();
      q.addRect(5, 5, 15, 15, Path.Direction.CW);
      check(p.op(q, Path.Op.INTERSECT), "op");
      RectF r = new RectF();
      p.computeBounds(r, true);
      eq(new RectF(5, 5, 10, 10), r);
    }

    public void testRects() {
      Rect a = new Rect(0, 0, 100, 100);
      check(a.intersect(50, 50, 150, 150), "intersect");
      eq(new Rect(50, 50, 100, 100), a);
      eq(0xff112233, Color.parseColor("#112233"));
    }

    public void testDrawIntoBitmap() {
      Bitmap b = Bitmap.createBitmap(64, 64, Bitmap.Config.ARGB_8888);
      Canvas c = new Canvas(b);
      c.drawColor(Color.WHITE);
      Paint p = new Paint();
      p.setColor(Color.RED);
      for (int i = 0; i < 50; i++) c.drawRect(8, 8, 32, 32, p);
      eq(Color.RED, b.getPixel(16, 16));
      eq(Color.WHITE, b.getPixel(48, 48));
      b.recycle();
    }
  }

  public static class LooperTests {
    public void testHandlerDelivers() throws Exception {
      AtomicInteger seen = new AtomicInteger();
      CountDownLatch done = new CountDownLatch(1);
      Thread t = new Thread(() -> {
        Looper.prepare();
        Handler h = new Handler(Looper.myLooper());
        for (int i = 0; i < 1000; i++) h.post(seen::incrementAndGet);
        h.post(() -> Looper.myLooper().quit());
        Looper.loop();
        done.countDown();
      });
      t.start();
      check(done.await(10, TimeUnit.SECONDS), "looper finished");
      eq(1000, seen.get());
    }
  }

  static final Class<?>[] CLASSES = {
    UriTests.class, ParcelTests.class, JsonTests.class, TextTests.class, DatabaseTests.class,
    CollectionTests.class, GraphicsTests.class, LooperTests.class,
  };

  // An app gets the system fonts as its process starts. A bare app_process has none, and measuring
  // text ends it, so this does what Typeface.loadPreinstalledSystemFontMap does, but from fonts.xml:
  // the shell user may not read font_fallback.xml. On host ART, lib.sh has loaded them by now.
  static void loadSystemFonts() throws Exception {
    Class<?> fonts = Class.forName("android.graphics.fonts.SystemFonts"), config = Class.forName("android.text.FontConfig");
    Object c = fonts.getMethod("getSystemPreinstalledFontConfigFromLegacyXml").invoke(null);
    Object fallback = fonts.getMethod("buildSystemFallback", config).invoke(null, c);
    Object faces = fonts.getMethod("buildSystemTypefaces", config, Map.class).invoke(null, c, fallback);
    Typeface.class.getMethod("setSystemFontMap", Map.class).invoke(null, faces);
  }

  // Android 15 reads the target SDK of the process's application for every line it breaks, so a
  // StaticLayout fails without one, on a device too. This is the least that answers; only while the
  // layout is built, since SQLite asks an application it finds for its settings.
  static boolean setApplication() throws Exception {
    Class<?> thread = Class.forName("android.app.ActivityThread");
    if (thread.getMethod("currentApplication").invoke(null) != null) return false;
    if (Looper.getMainLooper() == null) Looper.prepareMainLooper();
    ApplicationInfo info = new ApplicationInfo();
    info.targetSdkVersion = Build.VERSION.SDK_INT;
    Constructor<?> create = thread.getDeclaredConstructor();
    create.setAccessible(true);
    Object current = create.newInstance();
    set(thread, "mInitialApplication", current, new Application() {
      @Override public ApplicationInfo getApplicationInfo() { return info; }
    });
    set(thread, "sCurrentActivityThread", null, current);
    return true;
  }

  static void set(Class<?> c, String field, Object on, Object value) throws Exception {
    Field f = c.getDeclaredField(field);
    f.setAccessible(true);
    f.set(on, value);
  }

  public static void main(String[] args) throws Exception {
    int repeat = args.length > 0 ? Integer.parseInt(args[0]) : 1;
    if (Typeface.DEFAULT == null) loadSystemFonts();
    int tests = 0, passed = 0;
    List<String> failures = new ArrayList<>();
    long t0 = System.nanoTime();
    for (int r = 0; r < repeat; r++) {
      for (Class<?> c : CLASSES) {
        for (Method m : c.getDeclaredMethods()) {
          if (!m.getName().startsWith("test") || !Modifier.isPublic(m.getModifiers())) continue;
          tests++;
          try {
            m.invoke(c.getDeclaredConstructor().newInstance());
            passed++;
          } catch (InvocationTargetException e) {
            failures.add(c.getSimpleName() + "." + m.getName() + ": " + e.getCause());
          } catch (Throwable e) {
            failures.add(c.getSimpleName() + "." + m.getName() + ": " + e);
          }
        }
      }
    }
    double ms = (System.nanoTime() - t0) / 1e6;
    for (String f : failures) System.out.println("FAIL " + f);
    System.out.printf("suite tests=%d passed=%d failed=%d ms=%.1f%n", tests, passed, tests - passed, ms);
    System.out.flush();
    Runtime.getRuntime().halt(tests == passed ? 0 : 1);
  }
}
