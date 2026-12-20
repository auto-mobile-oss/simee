package dev.simee.hostart;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

/**
 * Reflection over the framework's hidden members. The runner compiles against a class-file copy
 * of the framework (hidden API included), but a package-private member of a boot class is
 * out of reach from the runner's class loader, so those go through here. Host ART enforces no
 * hidden API policy.
 */
final class Reflect {
  private Reflect() {}

  static Field field(Class<?> c, String name) {
    for (Class<?> k = c; k != null; k = k.getSuperclass()) {
      try {
        Field f = k.getDeclaredField(name);
        f.setAccessible(true);
        return f;
      } catch (NoSuchFieldException e) {
        // Keep looking in the superclass.
      }
    }
    throw new IllegalStateException("no field " + c.getName() + "." + name);
  }

  static Object get(Object o, String name) {
    try {
      return field(o.getClass(), name).get(o);
    } catch (IllegalAccessException e) {
      throw new IllegalStateException(e);
    }
  }

  static Object getStatic(Class<?> c, String name) {
    try {
      return field(c, name).get(null);
    } catch (IllegalAccessException e) {
      throw new IllegalStateException(e);
    }
  }

  static void set(Object o, String name, Object v) {
    try {
      field(o.getClass(), name).set(o, v);
    } catch (IllegalAccessException e) {
      throw new IllegalStateException(e);
    }
  }

  static void setStatic(Class<?> c, String name, Object v) {
    try {
      field(c, name).set(null, v);
    } catch (IllegalAccessException e) {
      throw new IllegalStateException(e);
    }
  }

  static Method method(Class<?> c, String name, int argc) {
    for (Class<?> k = c; k != null; k = k.getSuperclass()) {
      for (Method m : k.getDeclaredMethods()) {
        if (m.getName().equals(name) && m.getParameterTypes().length == argc) {
          m.setAccessible(true);
          return m;
        }
      }
    }
    throw new IllegalStateException("no method " + c.getName() + "." + name + "/" + argc);
  }

  static Object call(Object o, String name, Object... args) {
    return invoke(method(o.getClass(), name, args.length), o, args);
  }

  static Object callStatic(Class<?> c, String name, Object... args) {
    return invoke(method(c, name, args.length), null, args);
  }

  static Object invoke(Method m, Object o, Object... args) {
    try {
      return m.invoke(o, args);
    } catch (InvocationTargetException e) {
      Throwable t = e.getCause();
      if (t instanceof RuntimeException) throw (RuntimeException) t;
      if (t instanceof Error) throw (Error) t;
      throw new IllegalStateException(t);
    } catch (IllegalAccessException e) {
      throw new IllegalStateException(e);
    }
  }

  static Object construct(Class<?> c, Object... args) {
    for (Constructor<?> k : c.getDeclaredConstructors()) {
      if (k.getParameterTypes().length == args.length) {
        try {
          k.setAccessible(true);
          return k.newInstance(args);
        } catch (InvocationTargetException e) {
          Throwable t = e.getCause();
          if (t instanceof RuntimeException) throw (RuntimeException) t;
          throw new IllegalStateException(t);
        } catch (ReflectiveOperationException e) {
          throw new IllegalStateException(e);
        }
      }
    }
    throw new IllegalStateException("no constructor " + c.getName() + "/" + args.length);
  }

  static Class<?> cls(String name) {
    try {
      return Class.forName(name);
    } catch (ClassNotFoundException e) {
      throw new IllegalStateException(e);
    }
  }
}
