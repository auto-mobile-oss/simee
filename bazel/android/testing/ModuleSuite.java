package dev.simee.bazel.testing;

import java.io.IOException;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.junit.runners.Suite;
import org.junit.runners.model.InitializationError;
import org.junit.runners.model.RunnerBuilder;

/**
 * Every JUnit 4 test class of an Android module, as one suite for Bazel's test runner (which an
 * android_local_test must use): sharding, --test_filter and the XML report come from it.
 *
 * <p>The candidates are the top-level classes of the module's test jar, listed in the file the
 * system property {@code simee.test.classes} names (a runfiles path, written by
 * //bazel/android:defs.bzl). A class is a test, as Gradle's scan decides, when it is public, not
 * abstract, and has {@code @RunWith} or a {@code @Test} method of its own or inherited.
 */
@RunWith(ModuleSuite.Runner.class)
public final class ModuleSuite {
  public ModuleSuite() {}

  /** The runner {@code @RunWith(ModuleSuite.Runner.class)} names. */
  public static final class Runner extends Suite {
    public Runner(Class<?> klass, RunnerBuilder builder) throws InitializationError {
      super(builder, klass, testClasses());
    }
  }

  private static Class<?>[] testClasses() throws InitializationError {
    String listPath = System.getProperty("simee.test.classes");
    if (listPath == null) throw new InitializationError("simee.test.classes is not set");
    List<String> names;
    try {
      names = Files.readAllLines(runfile(listPath), StandardCharsets.UTF_8);
    } catch (IOException e) {
      throw new InitializationError(e);
    }
    ClassLoader loader = Thread.currentThread().getContextClassLoader();
    List<Class<?>> classes = new ArrayList<>();
    for (String name : names) {
      name = name.trim();
      if (name.isEmpty()) continue;
      Class<?> c;
      try {
        c = Class.forName(name, false, loader);
      } catch (ClassNotFoundException | LinkageError e) {
        continue;
      }
      if (isTest(c)) classes.add(c);
    }
    return classes.toArray(new Class<?>[0]);
  }

  private static boolean isTest(Class<?> c) {
    int mods = c.getModifiers();
    if (!Modifier.isPublic(mods) || Modifier.isAbstract(mods) || c.isInterface()) return false;
    if (c.isAnnotationPresent(RunWith.class)) return true;
    for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) {
      try {
        for (Method m : k.getDeclaredMethods()) {
          if (m.isAnnotationPresent(Test.class)) return true;
        }
      } catch (LinkageError e) {
        return false;
      }
    }
    return false;
  }

  private static Path runfile(String rlocation) {
    for (String var : new String[] {"RUNFILES_DIR", "TEST_SRCDIR", "JAVA_RUNFILES"}) {
      String dir = System.getenv(var);
      if (dir != null) {
        Path p = Paths.get(dir, rlocation);
        if (Files.exists(p)) return p;
      }
    }
    return Paths.get(rlocation);
  }
}
