package org.robolectric.util.reflector;

import java.lang.annotation.Annotation;
import java.lang.invoke.MethodHandles;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** Robolectric's Reflector over java.lang.reflect.Proxy: ART can't define the classes the original writes with ASM. */
public class Reflector {
  private static final Map<Class<?>, Type> TYPES = new ConcurrentHashMap<>();

  public static <T> T reflector(Class<T> iClass) {
    return reflector(iClass, null);
  }

  public static <T> T reflector(Class<T> iClass, Object target) {
    Type t = TYPES.get(iClass);
    if (t == null) TYPES.put(iClass, t = new Type(iClass));
    if (target == null && t.forNull != null) return iClass.cast(t.forNull);
    Object p = t.proxy(target);
    if (target == null) t.forNull = p;
    return iClass.cast(p);
  }

  private interface Call {
    Object call(Object target, Object[] args) throws Throwable;
  }

  private static final class Type {
    final Class<?> iClass;
    final Class<?> target;
    final boolean direct;
    final Constructor<?> ctor;
    final Map<Method, Call> calls = new ConcurrentHashMap<>();
    volatile Object forNull;

    Type(Class<?> iClass) {
      this.iClass = iClass;
      ForType f = iClass.getAnnotation(ForType.class);
      if (f == null) throw new IllegalArgumentException("no @ForType annotation found for " + iClass);
      Class<?> t = f.value();
      if (t.equals(void.class)) {
        if (f.className().isEmpty()) throw new IllegalArgumentException("no value or className given for @ForType for " + iClass);
        try {
          t = Class.forName(f.className(), false, iClass.getClassLoader());
        } catch (ClassNotFoundException e) {
          throw new IllegalArgumentException("failed to resolve @ForType class for " + iClass, e);
        }
      }
      target = t;
      direct = f.direct();
      try {
        ctor = Proxy.getProxyClass(iClass.getClassLoader(), iClass).getConstructor(InvocationHandler.class);
        ctor.setAccessible(true);
      } catch (ReflectiveOperationException e) {
        throw new IllegalStateException(e);
      }
    }

    Object proxy(final Object on) {
      try {
        return ctor.newInstance((InvocationHandler) (p, m, a) -> {
          Call c = calls.get(m);
          if (c == null) calls.put(m, c = m.isDefault() || m.getDeclaringClass() == Object.class ? plain(p, m) : call(m));
          return c.call(m.isDefault() || m.getDeclaringClass() == Object.class ? p : on, a == null ? new Object[0] : a);
        });
      } catch (ReflectiveOperationException e) {
        throw new IllegalStateException(e);
      }
    }

    private Call plain(Object p, Method m) throws ReflectiveOperationException {
      if (m.getDeclaringClass() == Object.class) {
        return (t, a) -> {
          switch (m.getName()) {
            case "hashCode": return System.identityHashCode(t);
            case "equals": return t == a[0];
            default: return iClass.getName() + "$$Reflector@" + Integer.toHexString(System.identityHashCode(t));
          }
        };
      }
      java.lang.invoke.MethodHandle h =
          MethodHandles.privateLookupIn(m.getDeclaringClass(), MethodHandles.lookup()).unreflectSpecial(m, m.getDeclaringClass());
      return (t, a) -> h.bindTo(t).invokeWithArguments(a);
    }

    private Call call(Method m) throws ReflectiveOperationException {
      boolean isStatic = m.isAnnotationPresent(Static.class);
      Accessor accessor = m.getAnnotation(Accessor.class);
      if (accessor != null) {
        Field f = target.getDeclaredField(accessor.value());
        f.setAccessible(true);
        if (m.getName().startsWith("get")) return (t, a) -> f.get(isStatic ? null : t);
        return (t, a) -> {
          f.set(isStatic ? null : t, a[0]);
          return null;
        };
      }
      Class<?>[] types = m.getParameterTypes();
      Annotation[][] notes = m.getParameterAnnotations();
      for (int i = 0; i < types.length; i++) {
        for (Annotation n : notes[i]) {
          if (n instanceof WithType) {
            try {
              types[i] = Class.forName(((WithType) n).value(), true, iClass.getClassLoader());
            } catch (ClassNotFoundException e) {
              // As the original: the declared type stands.
            }
          }
        }
      }
      if (m.isAnnotationPresent(org.robolectric.util.reflector.Constructor.class)) {
        Constructor<?> c = target.getDeclaredConstructor(types);
        c.setAccessible(true);
        return (t, a) -> {
          try {
            return c.newInstance(a);
          } catch (InvocationTargetException e) {
            throw e.getCause();
          }
        };
      }
      String name = m.getName();
      Direct d = m.getAnnotation(Direct.class);
      if (d != null || direct) {
        name = d == null || d.format() == Direct.DirectFormat.DEFAULT
            ? "$$robo$$" + target.getName().replace('.', '_').replace('$', '_') + "$" + name
            : "$$robo$$" + name + "$nativeBinding";
      }
      Method r = target.getDeclaredMethod(name, types);
      r.setAccessible(true);
      return (t, a) -> {
        try {
          return r.invoke(isStatic ? null : t, a);
        } catch (InvocationTargetException e) {
          throw e.getCause();
        }
      };
    }
  }
}
