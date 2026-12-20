package dev.simee.hostart;

import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentSkipListMap;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * In-process stand-ins for the system's Binder services. A fake is a java.lang.reflect.Proxy over
 * the service's AIDL interface, wrapped in a local Binder whose queryLocalInterface returns it, so
 * the framework's `Stub.asInterface(binder)` hands the app the fake itself and no transaction
 * happens. A method with no answer logs its service and name once and throws
 * {@link Unanswered}: the run fails by name instead of continuing on an invented value. A method
 * listed with {@link Service#ignore} returns its type's zero value; those are counted too, and
 * the counts are written with the run's report.
 */
final class Fakes {
  private Fakes() {}

  /** What a fake does for one method; args are the call's arguments (null for none). */
  interface Answer {
    Object call(Object[] args) throws Throwable;
  }

  /** A call nothing answers. */
  static final class Unanswered extends UnsupportedOperationException {
    Unanswered(String msg) {
      super(msg);
    }
  }

  /** "Service.method" to the number of calls, answered or not. */
  static final Map<String, AtomicInteger> CALLS = new ConcurrentSkipListMap<>();

  /** "Service.method" to the number of times the default of an ignored method was returned. */
  static final Map<String, AtomicInteger> DEFAULTED = new ConcurrentSkipListMap<>();

  private static final Map<String, Boolean> REPORTED = new ConcurrentHashMap<>();

  static final class FakeBinder extends Binder {
    final String descriptor;
    IInterface iface;

    FakeBinder(String descriptor) {
      this.descriptor = descriptor;
    }

    @Override
    public IInterface queryLocalInterface(String d) {
      return descriptor.equals(d) ? iface : null;
    }

    @Override
    public String getInterfaceDescriptor() {
      return descriptor;
    }
  }

  static final class Service implements InvocationHandler {
    final String name;
    final Class<?> iface;
    final FakeBinder binder;
    final Object proxy;
    private final Map<String, Answer> answers = new ConcurrentHashMap<>();
    private final Map<String, Boolean> ignored = new ConcurrentHashMap<>();

    Service(String name, String ifaceName) {
      this.name = name;
      this.iface = Reflect.cls(ifaceName);
      this.binder = new FakeBinder(ifaceName);
      this.proxy = Proxy.newProxyInstance(iface.getClassLoader(), new Class<?>[] {iface}, this);
      this.binder.iface = (IInterface) proxy;
    }

    Service answer(String method, Answer a) {
      answers.put(method, a);
      return this;
    }

    /** Methods whose answer is "nothing": void, false, 0 or null by return type. */
    Service ignore(String... methods) {
      for (String m : methods) ignored.put(m, true);
      return this;
    }

    @Override
    public Object invoke(Object p, Method m, Object[] args) throws Throwable {
      String method = m.getName();
      if (m.getDeclaringClass() == Object.class) {
        switch (method) {
          case "hashCode": return System.identityHashCode(p);
          case "equals": return p == args[0];
          default: return "fake " + name;
        }
      }
      if (method.equals("asBinder")) return binder;
      String key = name + "." + method;
      CALLS.computeIfAbsent(key, k -> new AtomicInteger()).incrementAndGet();
      Answer a = answers.get(method);
      if (a != null) {
        try {
          return a.call(args);
        } catch (Throwable t) {
          throw t;
        }
      }
      if (ignored.containsKey(method)) {
        DEFAULTED.computeIfAbsent(key, k -> new AtomicInteger()).incrementAndGet();
        return zero(m.getReturnType());
      }
      if (REPORTED.put(key, true) == null) {
        Log.i("UNANSWERED " + key + " (" + m.getReturnType().getSimpleName() + ") args=" + summary(args));
      }
      throw new Unanswered("host-art: fake " + name + " has no answer for " + method);
    }
  }

  static String summary(Object[] args) {
    if (args == null) return "[]";
    StringBuilder sb = new StringBuilder("[");
    for (int i = 0; i < args.length; i++) {
      if (i > 0) sb.append(", ");
      String s;
      try {
        s = String.valueOf(args[i]);
      } catch (Throwable t) {
        s = "<" + t.getClass().getSimpleName() + ">";
      }
      sb.append(s.length() > 60 ? s.substring(0, 60) + "..." : s);
    }
    return sb.append(']').toString();
  }

  static Object zero(Class<?> t) {
    if (t == void.class || !t.isPrimitive()) return null;
    if (t == boolean.class) return false;
    if (t == byte.class) return (byte) 0;
    if (t == short.class) return (short) 0;
    if (t == char.class) return (char) 0;
    if (t == int.class) return 0;
    if (t == long.class) return 0L;
    if (t == float.class) return 0f;
    return 0d;
  }

  /** A new fake for `name` (the ServiceManager name) over the AIDL interface `ifaceName`. */
  static Service service(String name, String ifaceName) {
    return new Service(name, ifaceName);
  }

  static IBinder binderOf(Service s) {
    return s.binder;
  }
}
