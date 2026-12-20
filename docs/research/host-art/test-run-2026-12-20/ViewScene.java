import android.content.Context;
import android.content.ContextWrapper;
import android.content.res.AssetManager;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.util.DisplayMetrics;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * Real views (LinearLayout, TextView, View with a GradientDrawable) on a minimal Context: a
 * ContextWrapper with no base whose Resources sit on an empty AssetManager. Each step of
 * the attempt prints what it reached, so a failure names the first missing piece.
 */
public class ViewScene {
  static void step(String s) {
    System.out.println("VIEWS step: " + s);
    System.out.flush();
  }

  static class MiniContext extends ContextWrapper {
    final Resources res;

    MiniContext(Resources r) {
      super(null);
      res = r;
    }

    @Override public Resources getResources() { return res; }
    @Override public Resources.Theme getTheme() { return res.newTheme(); }
    @Override public Context getApplicationContext() { return this; }
    @Override public String getPackageName() { return "probe"; }
    @Override public android.os.Looper getMainLooper() { return android.os.Looper.getMainLooper(); }
    @Override public int checkCallingOrSelfPermission(String p) { return 0; }
    @Override public Object getSystemService(String n) { return null; }
    @Override public android.content.pm.ApplicationInfo getApplicationInfo() {
      android.content.pm.ApplicationInfo ai = new android.content.pm.ApplicationInfo();
      ai.targetSdkVersion = 36;
      ai.packageName = "probe";
      return ai;
    }
    @Override public ClassLoader getClassLoader() { return ViewScene.class.getClassLoader(); }
  }

  /** An interface whose every method answers null, 0 or false: a service with nothing to say. */
  static Object stub(Class<?> iface) {
    return java.lang.reflect.Proxy.newProxyInstance(iface.getClassLoader(), new Class<?>[] {iface},
        (p, m, a) -> {
          Class<?> r = m.getReturnType();
          if (r == boolean.class) return false;
          if (r == int.class) return 0;
          if (r == long.class) return 0L;
          if (r == float.class) return 0f;
          return null;
        });
  }

  /** A full measure and layout of the tree, for DrawProbe to time on its own. */
  static Runnable relayout;

  static DrawProbe.Scene make(int w, int h) {
    try {
      String shim = System.getenv("SHIM_LIB"); // shim.c, built by hand: android.os.Trace no-ops
      if (shim != null) {
        step("load " + shim);
        System.load(shim);
      }
      step("main Looper");
      android.os.Looper.prepareMainLooper();
      step("AssetManager");
      String fr = System.getenv("FRAMEWORK_RES"); // the image's framework-res.apk
      android.content.res.ApkAssets apk = android.content.res.ApkAssets.loadFromPath(fr, 1 /* PROPERTY_SYSTEM */);
      // Builder.build() and the no-argument constructor both load the fixed device path
      // /system/framework/framework-res.apk, which a host doesn't have: use the private
      // constructor the system instance uses, then set the apk by hand.
      java.lang.reflect.Constructor<AssetManager> ctor = AssetManager.class.getDeclaredConstructor(boolean.class);
      ctor.setAccessible(true);
      java.lang.reflect.Field set = AssetManager.class.getDeclaredField("sSystemApkAssetsSet");
      set.setAccessible(true); // null until the device path loads; setApkAssets reads it
      if (set.get(null) == null) set.set(null, new android.util.ArraySet<android.content.res.ApkAssets>());
      AssetManager am = ctor.newInstance(true);
      am.setApkAssets(new android.content.res.ApkAssets[] {apk}, false);
      DisplayMetrics dm = new DisplayMetrics();
      dm.widthPixels = w;
      dm.heightPixels = h;
      dm.density = 2.625f;
      dm.densityDpi = 420;
      dm.scaledDensity = 2.625f;
      dm.xdpi = dm.ydpi = 420;
      step("Resources");
      Resources r = new Resources(am, dm, new Configuration());
      Context ctx = new MiniContext(r);
      // View's constructor asks ViewConfiguration.get(context), which asks the window manager
      // service over the binder (no ServiceManager native here); the cache keeps one per density.
      step("ViewConfiguration cache");
      java.lang.reflect.Field sc = android.view.ViewConfiguration.class.getDeclaredField("sConfigurations");
      sc.setAccessible(true);
      @SuppressWarnings("unchecked")
      android.util.SparseArray<android.view.ViewConfiguration> cache =
          (android.util.SparseArray<android.view.ViewConfiguration>) sc.get(null);
      cache.put((int) (100.0f * dm.density), new android.view.ViewConfiguration());
      // AccessibilityManager.getInstance reads a static, otherwise asks the binder: preload it
      // with an instance that has no service behind it.
      step("AccessibilityManager instance");
      Class<?> am2 = android.view.accessibility.AccessibilityManager.class;
      java.lang.reflect.Constructor<?> best = null;
      for (java.lang.reflect.Constructor<?> k : am2.getDeclaredConstructors()) {
        System.out.println("VIEWS   AccessibilityManager ctor " + k);
        if (k.getParameterCount() == 3) best = k; // (Context, IAccessibilityManager, int userId)
      }
      best.setAccessible(true);
      Object[] args = new Object[best.getParameterCount()];
      Class<?>[] pt = best.getParameterTypes();
      for (int i = 0; i < pt.length; i++) {
        if (pt[i] == Context.class) args[i] = ctx;
        else if (pt[i].isInterface()) args[i] = stub(pt[i]);
        else if (pt[i] == boolean.class) args[i] = Boolean.TRUE;
        else if (pt[i] == int.class) args[i] = 0;
      }
      java.lang.reflect.Field si = am2.getDeclaredField("sInstance");
      si.setAccessible(true);
      si.set(null, best.newInstance(args));
      step("LinearLayout");
      LinearLayout root = new LinearLayout(ctx);
      root.setOrientation(LinearLayout.VERTICAL);
      step("TextView (the title)");
      TextView title = new TextView(ctx);
      title.setText("Settings");
      title.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, 88);
      title.setTextColor(0xFF202124);
      title.setPadding(60, 90, 60, 40);
      root.addView(title, new LinearLayout.LayoutParams(-1, -2));
      for (int i = 0; i < DrawProbe.ROWS; i++) {
        LinearLayout row = new LinearLayout(ctx);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(60, 40, 60, 40);
        View icon = new View(ctx);
        GradientDrawable g = new GradientDrawable();
        g.setColor(Color.rgb(48 + i * 8, 96 + i * 6, 192 - i * 4));
        g.setCornerRadius(36);
        icon.setBackground(g);
        row.addView(icon, new LinearLayout.LayoutParams(120, 120));
        LinearLayout col = new LinearLayout(ctx);
        col.setOrientation(LinearLayout.VERTICAL);
        TextView t = new TextView(ctx);
        t.setText(DrawProbe.NAMES[i]);
        t.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, 48);
        t.setTextColor(0xFF202124);
        TextView s = new TextView(ctx);
        s.setText(DrawProbe.SUBS[i]);
        s.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, 38);
        s.setTextColor(0xFF5F6368);
        col.addView(t, new LinearLayout.LayoutParams(-2, -2));
        col.addView(s, new LinearLayout.LayoutParams(-2, -2));
        LinearLayout.LayoutParams cp = new LinearLayout.LayoutParams(0, -2, 1f);
        cp.leftMargin = 50;
        row.addView(col, cp);
        root.addView(row, new LinearLayout.LayoutParams(-1, DrawProbe.ROW_H));
      }
      step("measure");
      root.measure(View.MeasureSpec.makeMeasureSpec(w, View.MeasureSpec.EXACTLY),
          View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED));
      step("layout");
      root.layout(0, 0, w, root.getMeasuredHeight());
      relayout = () -> {
        root.forceLayout();
        for (int i = 0; i < root.getChildCount(); i++) root.getChildAt(i).forceLayout();
        root.measure(View.MeasureSpec.makeMeasureSpec(w, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED));
        root.layout(0, 0, w, root.getMeasuredHeight());
      };
      step("first draw");
      return (c, off) -> {
        long t0 = System.nanoTime();
        // A scroll changes no layout, so a scrolled frame is draw only; relayout is timed apart.
        long t1 = System.nanoTime();
        c.drawColor(Color.WHITE);
        c.save();
        c.translate(0, -off);
        root.draw(c);
        c.restore();
        return new long[] {t1 - t0, System.nanoTime() - t1};
      };
    } catch (Throwable t) {
      step("FAILED: " + t);
      t.printStackTrace(System.out);
      throw new RuntimeException(t);
    }
  }
}
