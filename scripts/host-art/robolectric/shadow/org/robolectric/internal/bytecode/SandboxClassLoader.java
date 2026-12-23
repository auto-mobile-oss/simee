package org.robolectric.internal.bytecode;

import dalvik.system.BaseDexClassLoader;
import dalvik.system.PathClassLoader;
import java.io.IOException;
import java.lang.reflect.Array;
import java.lang.reflect.Field;
import java.net.URL;
import java.net.URLClassLoader;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.concurrent.ConcurrentHashMap;
import javax.inject.Inject;
import org.robolectric.internal.ClassTracker;

/**
 * Robolectric's sandbox loader for ART. The same choice of what the sandbox loads for itself
 * (InstrumentationConfiguration.shouldAcquire), but the classes come already instrumented from
 * dex: the SDK's jar (its classes dexed beside its resources), then the app's class path.
 */
public class SandboxClassLoader extends URLClassLoader implements ClassTracker {
  private final InstrumentationConfiguration config;
  private final ResourceProvider resourceProvider;
  private final Dex dex;

  @Inject
  public SandboxClassLoader(InstrumentationConfiguration config, ResourceProvider resourceProvider, ClassInstrumentor unused) {
    this(Thread.currentThread().getContextClassLoader(), config, resourceProvider, unused);
  }

  public SandboxClassLoader(ClassLoader parent, InstrumentationConfiguration config, ResourceProvider resourceProvider, ClassInstrumentor unused) {
    super(new URL[0], parent);
    this.config = config;
    this.resourceProvider = resourceProvider;
    StringBuilder path = new StringBuilder();
    if (resourceProvider instanceof URLClassLoader) {
      for (URL u : ((URLClassLoader) resourceProvider).getURLs()) path.append(u.getPath()).append(':');
    }
    String all = path + System.getProperty("java.class.path");
    boolean oat = Boolean.getBoolean("simee.oat");
    this.dex = new Dex(oat ? "" : all, parent);
    if (oat) dex.take(all.split(":"));
  }

  /**
   * The configuration's choice, and for a class D8 made of a lambda, its outer class's: on the JVM
   * a lambda's class lives in the loader of the class that holds it.
   */
  private boolean acquire(String name) {
    if (config.shouldAcquire(name)) return true;
    int d = name.indexOf('$');
    return d > 0 && InstrumentationConfiguration.CLASSES_TO_ALWAYS_ACQUIRE.contains(name.substring(0, d));
  }

  private final class Dex extends PathClassLoader implements ClassTracker {
    // ClassLoader.getClassLoadingLock, which Android has none of.
    private final ConcurrentHashMap<String, Object> locks = new ConcurrentHashMap<>();

    Dex(String path, ClassLoader parent) {
      super(path, parent);
    }

    /**
     * ART only takes compiled code for a file that one of its own loader classes opens, so each is
     * opened by a plain PathClassLoader that never loads anything and its element moved here.
     */
    void take(String[] files) {
      try {
        Field list = BaseDexClassLoader.class.getDeclaredField("pathList");
        list.setAccessible(true);
        Field elements = list.getType().getDeclaredField("dexElements");
        elements.setAccessible(true);
        ArrayList<Object> all = new ArrayList<>();
        for (String f : files) {
          if (!f.isEmpty()) Collections.addAll(all, (Object[]) elements.get(list.get(new PathClassLoader(f, null))));
        }
        elements.set(list.get(this), all.toArray((Object[]) Array.newInstance(elements.getType().getComponentType(), 0)));
      } catch (ReflectiveOperationException e) {
        throw new AssertionError(e);
      }
    }

    @Override
    protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
      synchronized (locks.computeIfAbsent(name, k -> new Object())) {
        Class<?> c = findLoadedClass(name);
        if (c != null) return c;
        return acquire(name) ? findClass(name) : getParent().loadClass(name);
      }
    }

    @Override
    public boolean isClassLoaded(String name) {
      return name != null && findLoadedClass(name) != null;
    }

    @Override
    public URL getResource(String name) {
      return SandboxClassLoader.this.getResource(name);
    }

    @Override
    public Enumeration<URL> getResources(String name) throws IOException {
      return SandboxClassLoader.this.getResources(name);
    }
  }

  @Override
  protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
    return dex.loadClass(name, resolve);
  }

  @Override
  public Class<?> loadClass(String name) throws ClassNotFoundException {
    return dex.loadClass(name, false);
  }

  @Override
  public boolean isClassLoaded(String name) {
    return dex.isClassLoaded(name);
  }

  @Override
  public URL getResource(String name) {
    if (config.shouldAcquireResource(name)) return resourceProvider.getResource(name);
    URL u = getParent().getResource(name);
    return u != null ? u : resourceProvider.getResource(name);
  }

  @Override
  public Enumeration<URL> getResources(String name) throws IOException {
    return getParent().getResources(name);
  }
}
