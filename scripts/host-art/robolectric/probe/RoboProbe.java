import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import org.robolectric.internal.bytecode.ClassHandler;
import org.robolectric.internal.bytecode.Interceptors;
import org.robolectric.internal.bytecode.InvokeDynamicSupport;
import org.robolectric.internal.bytecode.RobolectricInternals;
import org.robolectric.internal.bytecode.ShadowInvalidator;
import org.robolectric.util.ReflectionHelpers;

/** Step 1: instrumented android.* classes, no sandbox and no runner; every call site goes through the real InvokeDynamicSupport. */
public class RoboProbe {
  static int creators, finds;

  public static String shadowed(android.net.Uri u) {
    return "from-shadow";
  }

  public static void main(String[] args) throws Throwable {
    final MethodHandle shadow = args.length == 0 ? null
        : MethodHandles.lookup().findStatic(RoboProbe.class, "shadowed", MethodType.methodType(String.class, android.net.Uri.class));
    ClassHandler h = new ClassHandler() {
      public void classInitializing(Class<?> c) {
        try {
          RobolectricInternals.performStaticInitialization(c);
        } catch (ReflectiveOperationException e) {
          throw new RuntimeException(e);
        }
      }

      public MethodHandle findShadowMethodHandle(Class<?> c, String n, MethodType t, boolean s, boolean nat) {
        finds++;
        return null;
      }

      public MethodHandle getShadowCreator(Class<?> c) {
        creators++;
        return MethodHandles.dropArguments(MethodHandles.constant(Object.class, "none"), 0, c);
      }

      public Object intercept(String sig, Object o, Object[] p, Class<?> c) {
        return null;
      }

      public <T extends Throwable> T stripStackTrace(T t) {
        return t;
      }
    };
    ReflectionHelpers.setStaticField(RobolectricInternals.class, "classHandler", h);
    ShadowInvalidator inv = new ShadowInvalidator();
    ReflectionHelpers.setStaticField(RobolectricInternals.class, "shadowInvalidator", inv);
    ReflectionHelpers.setStaticField(RobolectricInternals.class, "classLoader", RoboProbe.class.getClassLoader());
    ReflectionHelpers.setStaticField(InvokeDynamicSupport.class, "INTERCEPTORS", new Interceptors(org.robolectric.interceptors.AndroidInterceptors.all()));
    long t0 = System.nanoTime();
    android.net.Uri u = android.net.Uri.parse("https://a.example/p/q?x=1#f");
    if (!"a.example".equals(u.getHost()) || !"1".equals(u.getQueryParameter("x"))) throw new AssertionError(u.toString());
    System.out.println("PROBE uri ok " + u.getHost() + " finds=" + finds + " creators=" + creators + " ms=" + (System.nanoTime() - t0) / 1e6);
    int before = finds;
    inv.invalidateClasses(java.util.Arrays.asList("android.net.Uri", "android.net.Uri$StringUri"));
    if (!"/p/q".equals(u.getPath()) || !"a.example".equals(u.getHost())) throw new AssertionError();
    System.out.println("PROBE rebind ok, new finds=" + (finds - before));
    android.graphics.Rect r = new android.graphics.Rect(1, 2, 3, 4);
    r.union(0, 0, 9, 9);
    if (r.width() != 9) throw new AssertionError(r.toString());
    System.out.println("PROBE rect ok " + r);
    t0 = System.nanoTime();
    int n = 0;
    for (int i = 0; i < 200000; i++) n += r.width();
    System.out.println("PROBE 200000 instrumented calls ms=" + (System.nanoTime() - t0) / 1e6 + " " + n);
  }
}
