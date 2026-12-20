// The JUnit runner `host_test` runs on host ART (crates/emu-hostart, docs/research/host-art.md).
// One process runs the selected tests and appends one JSON object per line to a results file; the
// host reads the file, not stdout (a test's own output goes there). A line is flushed as it is
// written, so a test that calls System.exit, hangs or crashes the runtime leaves the last
// "started" line without a "finished" one, and a run that ends with no "done" line never ended.
//
//   SimeeRunner --results FILE [--native-lib LIB] [--props FILE] [--fonts DIR]
//               [--list] [--scan PATH]... [--select CLASS[#METHOD]]... [--select-file FILE]
//               [--filter PATTERN]
//
// --scan         a jar, APK or dex whose classes are candidates (every one of them, nested and
//                synthetic classes left out); engines decide which hold tests
// --select       one class, or one method of it, instead of scanning
// --select-file  --select, one per line, from a file (a shard of a run's classes)
// --filter       `Class`, `Class#method` or `pkg.*`: `*` matches any run of characters; a test
//                runs when its class matches the part before `#` and its method the part after
// --list         only write a {"event":"class","name":C} line per candidate class, run nothing
// --native-lib   System.load a host libandroid_runtime first (the framework's natives), then
//                --props: set the system properties of a build.prop, and --fonts: load the system
//                fonts of a directory (font_fallback.xml and the font files), as a device does at
//                boot; with a native lib the main Looper is prepared on the runner's thread
//
// Jupiter (and any other JUnit Platform engine on the classpath) runs through the platform
// launcher. JUnit 4 classes run through JUnitCore when no vintage engine is present. Compiled
// against junit 4.13 and the platform 1.x launcher API; neither is bundled (the test classpath
// brings them), and a class the runner can't load is reported as an error of that class.
//
// Records (all strings JSON-escaped, `stack` cut to 8 KiB):
//   {"event":"started","class":C,"test":T}
//   {"event":"finished","class":C,"test":T,"status":S,"ms":N[,"stack":...]}
//   {"event":"done","tests":N,"engines":[...]}
// S is ok, failure (an assertion), error (any other throwable), ignored or assumption_failure,
// the names of `am instrument`'s status codes 0, -2, -1, -3 and -4.
import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.IOException;
import java.io.OutputStream;
import java.io.PrintWriter;
import java.io.StringWriter;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import org.junit.platform.engine.TestExecutionResult;
import org.junit.platform.engine.discovery.DiscoverySelectors;
import org.junit.platform.engine.support.descriptor.ClassSource;
import org.junit.platform.engine.support.descriptor.MethodSource;
import org.junit.platform.launcher.Launcher;
import org.junit.platform.launcher.LauncherDiscoveryRequest;
import org.junit.platform.launcher.PostDiscoveryFilter;
import org.junit.platform.launcher.TestExecutionListener;
import org.junit.platform.launcher.TestIdentifier;
import org.junit.platform.launcher.TestPlan;
import org.junit.platform.launcher.core.LauncherDiscoveryRequestBuilder;
import org.junit.platform.launcher.core.LauncherFactory;
import org.junit.runner.Description;
import org.junit.runner.JUnitCore;
import org.junit.runner.Request;
import org.junit.runner.Runner;
import org.junit.runner.manipulation.Filter;
import org.junit.runner.manipulation.Filterable;
import org.junit.runner.manipulation.NoTestsRemainException;
import org.junit.runner.notification.Failure;
import org.junit.runner.notification.RunListener;

public final class SimeeRunner {
  private static final int STACK_MAX = 8192;

  private static OutputStream out;
  private static int tests;

  public static void main(String[] args) throws Exception {
    String results = null;
    String filter = null;
    String nativeLib = null;
    String props = null;
    String fonts = null;
    boolean list = false;
    List<String> scan = new ArrayList<>();
    List<String> select = new ArrayList<>();
    for (int i = 0; i < args.length; i++) {
      switch (args[i]) {
        case "--results": results = args[++i]; break;
        case "--scan": scan.add(args[++i]); break;
        case "--select": select.add(args[++i]); break;
        case "--select-file": select.addAll(lines(args[++i])); break;
        case "--filter": filter = args[++i]; break;
        case "--list": list = true; break;
        case "--native-lib": nativeLib = args[++i]; break;
        case "--props": props = args[++i]; break;
        case "--fonts": fonts = args[++i]; break;
        default: throw new IllegalArgumentException("unknown argument " + args[i]);
      }
    }
    if (results == null) throw new IllegalArgumentException("--results is required");
    out = new FileOutputStream(results, true);
    if (list) {
      Set<String> names = new LinkedHashSet<>();
      for (String path : scan) names.addAll(classNames(path));
      for (String n : names) write("{\"event\":\"class\",\"name\":" + quote(n) + "}");
      write("{\"event\":\"done\",\"engines\":[]}");
      out.close();
      Runtime.getRuntime().halt(0);
    }
    if (nativeLib != null) {
      try {
        System.load(nativeLib);
        if (props != null) setProperties(props);
        if (fonts != null) loadFonts(fonts);
        prepareMainLooper();
      } catch (Throwable t) {
        // Without the framework's natives every test that touches it would fail on its own, and
        // say less: say it once, as a class-level error, and stop.
        started("<framework>", "<setup>");
        finished("<framework>", "<setup>", "error", 0, t);
        write("{\"event\":\"done\",\"engines\":[]}");
        out.close();
        Runtime.getRuntime().halt(0);
      }
    }

    String classPart = null;
    String methodPart = null;
    if (filter != null) {
      int hash = filter.indexOf('#');
      classPart = hash < 0 ? filter : filter.substring(0, hash);
      methodPart = hash < 0 ? null : filter.substring(hash + 1);
    }

    // The classes to run, and the method glob that was named for a class (or null: all of it).
    List<String> selected = new ArrayList<>();
    final Map<String, String> methods = new HashMap<>();
    for (String s : select) {
      int hash = s.indexOf('#');
      String cls = hash < 0 ? s : s.substring(0, hash);
      selected.add(cls);
      if (hash >= 0) methods.put(cls, s.substring(hash + 1));
    }
    if (select.isEmpty()) {
      Set<String> names = new LinkedHashSet<>();
      for (String path : scan) names.addAll(classNames(path));
      for (String n : names) {
        if (!n.equals("SimeeRunner") && (classPart == null || glob(classPart, n))) selected.add(n);
      }
    }
    final String methodGlob = methodPart;

    boolean vintage = present("org.junit.vintage.engine.VintageTestEngine");
    List<Class<?>> platform = new ArrayList<>();
    List<Class<?>> junit4 = new ArrayList<>();
    for (String name : selected) {
      Class<?> c;
      try {
        c = Class.forName(name, false, SimeeRunner.class.getClassLoader());
      } catch (Throwable t) {
        // A class of the test dex the classpath can't link (a mocking library's agent, a missing
        // dependency): its tests don't run, and it says so.
        if (!select.isEmpty() || isTestLike(name)) {
          started(name, "<class>");
          finished(name, "<class>", "error", 0, t);
        }
        continue;
      }
      if (!vintage && isJUnit4(c)) junit4.add(c);
      else platform.add(c);
    }

    List<String> engines = new ArrayList<>();
    for (Class<?> c : junit4) runJUnit4(c, methods.containsKey(c.getName()) ? methods.get(c.getName()) : methodGlob);
    if (!junit4.isEmpty()) engines.add("junit4");
    if (!platform.isEmpty()) {
      engines.add("platform");
      runPlatform(platform, methods, methodGlob);
    }

    StringBuilder e = new StringBuilder();
    for (String n : engines) {
      if (e.length() > 0) e.append(',');
      e.append(quote(n));
    }
    write("{\"event\":\"done\",\"tests\":" + tests + ",\"engines\":[" + e + "]}");
    out.close();
    // Not System.exit: it runs shutdown hooks a test may have left, and a non-daemon thread a
    // test started would keep the process alive past its results.
    Runtime.getRuntime().halt(0);
  }

  private static List<String> lines(String path) throws IOException {
    List<String> l = new ArrayList<>();
    try (BufferedReader r = new BufferedReader(new FileReader(path))) {
      for (String s; (s = r.readLine()) != null; ) if (!s.trim().isEmpty()) l.add(s.trim());
    }
    return l;
  }

  /** Sets each key=value of a build.prop through SystemProperties (the native runtime keeps them). */
  private static void setProperties(String path) throws Exception {
    Method set = Class.forName("android.os.SystemProperties").getMethod("set", String.class, String.class);
    Map<String, String> m = new LinkedHashMap<>();
    for (String l : lines(path)) {
      int eq = l.indexOf('=');
      if (l.startsWith("#") || eq <= 0) continue;
      m.put(l.substring(0, eq).trim(), l.substring(eq + 1).trim());
    }
    // ro.system.product.* also fill in ro.product.*, which a device reads from vendor.
    for (Map.Entry<String, String> e : new ArrayList<>(m.entrySet())) {
      if (e.getKey().startsWith("ro.system.product.")) {
        String k = "ro.product." + e.getKey().substring("ro.system.product.".length());
        if (!m.containsKey(k)) m.put(k, e.getValue());
      }
    }
    for (Map.Entry<String, String> e : m.entrySet()) {
      try {
        set.invoke(null, e.getKey(), e.getValue());
      } catch (InvocationTargetException ex) {
        // A ro.* property is set once; the native runtime presets a few.
      }
    }
  }

  /** Typeface.loadPreinstalledSystemFontMap with the directories as arguments (hidden APIs, by reflection). */
  @SuppressWarnings("unchecked")
  private static void loadFonts(String dir) throws Exception {
    Class<?> sf = Class.forName("android.graphics.fonts.SystemFonts");
    Class<?> tf = Class.forName("android.graphics.Typeface");
    Class<?> fc = Class.forName("android.text.FontConfig");
    Method internal = sf.getDeclaredMethod("getSystemFontConfigInternal", String.class, String.class,
        String.class, String.class, Map.class, long.class, int.class);
    internal.setAccessible(true);
    String d = dir.endsWith("/") ? dir : dir + "/";
    Object config = internal.invoke(null, d + "font_fallback.xml", d, d + "no-oem.xml", d, new HashMap<String, File>(), 0L, 0);
    Map<String, ?> fallback = (Map<String, ?>) sf.getMethod("buildSystemFallback", fc).invoke(null, config);
    Map<String, ?> faces = (Map<String, ?>) sf.getMethod("buildSystemTypefaces", fc, Map.class).invoke(null, config, fallback);
    tf.getMethod("initSystemDefaultTypefaces", Map.class, List.class, Map.class)
        .invoke(null, fallback, fc.getMethod("getAliases").invoke(config), faces);
    tf.getMethod("setSystemFontMap", Map.class).invoke(null, faces);
  }

  /** A main Looper on this thread, which tests (a Handler on Looper.getMainLooper()) expect. */
  private static void prepareMainLooper() throws Exception {
    Class<?> looper = Class.forName("android.os.Looper");
    if (looper.getMethod("getMainLooper").invoke(null) == null) looper.getMethod("prepareMainLooper").invoke(null);
  }

  private static void runPlatform(List<Class<?>> classes, final Map<String, String> methods, final String methodGlob) {
    LauncherDiscoveryRequestBuilder b = LauncherDiscoveryRequestBuilder.request();
    for (Class<?> c : classes) b.selectors(DiscoverySelectors.selectClass(c));
    if (methodGlob != null || !methods.isEmpty()) {
      b.filters(
          (PostDiscoveryFilter)
              d -> {
                if (!d.getSource().isPresent() || !(d.getSource().get() instanceof MethodSource)) {
                  return org.junit.platform.engine.FilterResult.included("a container");
                }
                MethodSource src = (MethodSource) d.getSource().get();
                String g = methods.containsKey(src.getClassName()) ? methods.get(src.getClassName()) : methodGlob;
                return g == null || glob(g, src.getMethodName())
                    ? org.junit.platform.engine.FilterResult.included("method")
                    : org.junit.platform.engine.FilterResult.excluded("method filter");
              });
    }
    LauncherDiscoveryRequest request = b.build();
    Launcher launcher = LauncherFactory.create();
    TestPlan plan = launcher.discover(request);
    launcher.execute(
        plan,
        new TestExecutionListener() {
          private final java.util.Map<String, Long> begun = new java.util.HashMap<>();

          private String classOf(TestIdentifier id) {
            if (id.getSource().isPresent()) {
              Object s = id.getSource().get();
              if (s instanceof MethodSource) return ((MethodSource) s).getClassName();
              if (s instanceof ClassSource) return ((ClassSource) s).getClassName();
            }
            return id.getParentId().isPresent() ? id.getParentId().get() : "<unknown>";
          }

          private String nameOf(TestIdentifier id) {
            if (id.getSource().isPresent() && id.getSource().get() instanceof MethodSource) {
              MethodSource m = (MethodSource) id.getSource().get();
              String legacy = id.getLegacyReportingName();
              return legacy != null && legacy.startsWith(m.getMethodName()) ? legacy : m.getMethodName();
            }
            return id.getDisplayName();
          }

          @Override
          public void executionSkipped(TestIdentifier id, String reason) {
            if (!id.isTest()) return;
            started(classOf(id), nameOf(id));
            finished(classOf(id), nameOf(id), "ignored", 0, reason);
          }

          @Override
          public void executionStarted(TestIdentifier id) {
            if (!id.isTest()) return;
            begun.put(id.getUniqueId(), System.nanoTime());
            started(classOf(id), nameOf(id));
          }

          @Override
          public void executionFinished(TestIdentifier id, TestExecutionResult r) {
            boolean failed = r.getStatus() != TestExecutionResult.Status.SUCCESSFUL;
            if (!id.isTest() && !failed) return;
            // A container that failed (a @BeforeAll, a class that doesn't initialize) has no
            // test of its own to carry that: record it as an error of the container.
            Long t0 = begun.remove(id.getUniqueId());
            long ms = t0 == null ? 0 : (System.nanoTime() - t0) / 1_000_000;
            if (!id.isTest()) started(classOf(id), nameOf(id));
            String status = "ok";
            Throwable t = r.getThrowable().orElse(null);
            if (r.getStatus() == TestExecutionResult.Status.ABORTED) status = "assumption_failure";
            else if (r.getStatus() == TestExecutionResult.Status.FAILED) status = t instanceof AssertionError ? "failure" : "error";
            finished(classOf(id), nameOf(id), status, ms, t);
          }
        });
  }

  private static void runJUnit4(Class<?> c, final String methodGlob) {
    Runner runner = Request.aClass(c).getRunner();
    if (methodGlob != null && runner instanceof Filterable) {
      try {
        ((Filterable) runner).filter(new Filter() {
          @Override
          public boolean shouldRun(Description d) {
            return d.getMethodName() == null || glob(methodGlob, d.getMethodName());
          }

          @Override
          public String describe() {
            return "method " + methodGlob;
          }
        });
      } catch (NoTestsRemainException e) {
        return; // the glob matched none of this class's methods
      }
    }
    final java.util.Map<String, Long> begun = new java.util.HashMap<>();
    final java.util.Set<String> failedKeys = new java.util.HashSet<>();
    JUnitCore core = new JUnitCore();
    core.addListener(
        new RunListener() {
          private String key(Description d) {
            return d.getClassName() + "#" + d.getMethodName();
          }

          @Override
          public void testStarted(Description d) {
            begun.put(key(d), System.nanoTime());
            started(d.getClassName(), d.getMethodName());
          }

          @Override
          public void testFailure(Failure f) {
            Description d = f.getDescription();
            Throwable t = f.getException();
            String status = t instanceof AssertionError ? "failure" : "error";
            if (d.getMethodName() == null) {
              // A class-level failure (@BeforeClass, initialization): no test started.
              started(d.getClassName(), "<class>");
              finished(d.getClassName(), "<class>", "error", 0, t);
              return;
            }
            failedKeys.add(key(d));
            finished(d.getClassName(), d.getMethodName(), status, since(begun.get(key(d))), t);
          }

          @Override
          public void testAssumptionFailure(Failure f) {
            Description d = f.getDescription();
            failedKeys.add(key(d));
            finished(d.getClassName(), d.getMethodName(), "assumption_failure", since(begun.get(key(d))), f.getException());
          }

          @Override
          public void testIgnored(Description d) {
            started(d.getClassName(), d.getMethodName());
            failedKeys.add(key(d));
            finished(d.getClassName(), d.getMethodName(), "ignored", 0, (Throwable) null);
          }

          @Override
          public void testFinished(Description d) {
            if (!failedKeys.contains(key(d))) {
              finished(d.getClassName(), d.getMethodName(), "ok", since(begun.get(key(d))), (Throwable) null);
            }
          }
        });
    core.run(runner);
  }

  private static long since(Long t0) {
    return t0 == null ? 0 : (System.nanoTime() - t0) / 1_000_000;
  }

  private static boolean present(String name) {
    try {
      Class.forName(name, false, SimeeRunner.class.getClassLoader());
      return true;
    } catch (Throwable t) {
      return false;
    }
  }

  /** Whether JUnit 4 would run this class: an @Test method or a @RunWith. */
  private static boolean isJUnit4(Class<?> c) {
    try {
      Class<?> test = Class.forName("org.junit.Test", false, SimeeRunner.class.getClassLoader());
      Class<?> runWith = Class.forName("org.junit.runner.RunWith", false, SimeeRunner.class.getClassLoader());
      @SuppressWarnings("unchecked")
      Class<? extends java.lang.annotation.Annotation> t = (Class<? extends java.lang.annotation.Annotation>) test;
      @SuppressWarnings("unchecked")
      Class<? extends java.lang.annotation.Annotation> r = (Class<? extends java.lang.annotation.Annotation>) runWith;
      if (c.isAnnotationPresent(r)) return true;
      for (Method m : c.getMethods()) if (m.isAnnotationPresent(t)) return true;
    } catch (Throwable ignored) {
      // JUnit 4 isn't on the classpath, or the class doesn't link: the platform path reports it.
    }
    return false;
  }

  private static boolean isTestLike(String name) {
    String simple = name.substring(name.lastIndexOf('.') + 1);
    return simple.endsWith("Test") || simple.endsWith("Tests") || simple.startsWith("Test");
  }

  /** The class names a jar, APK or dex holds, nested and synthetic classes left out. */
  private static List<String> classNames(String path) throws IOException {
    List<String> names = new ArrayList<>();
    if (path.endsWith(".dex") || isZipWithDex(path)) {
      try {
        Class<?> dexFile = Class.forName("dalvik.system.DexFile");
        Object df = dexFile.getConstructor(String.class).newInstance(path);
        @SuppressWarnings("unchecked")
        Enumeration<String> e = (Enumeration<String>) dexFile.getMethod("entries").invoke(df);
        while (e.hasMoreElements()) {
          String n = e.nextElement();
          if (n.indexOf('$') < 0) names.add(n);
        }
        return names;
      } catch (ReflectiveOperationException e) {
        throw new IOException(path + ": reading its classes: " + e, e);
      }
    }
    try (ZipFile z = new ZipFile(new File(path))) {
      for (Enumeration<? extends ZipEntry> e = z.entries(); e.hasMoreElements(); ) {
        String n = e.nextElement().getName();
        if (n.endsWith(".class") && n.indexOf('$') < 0 && !n.startsWith("META-INF/")) {
          names.add(n.substring(0, n.length() - 6).replace('/', '.'));
        }
      }
    }
    return names;
  }

  private static boolean isZipWithDex(String path) throws IOException {
    try (ZipFile z = new ZipFile(new File(path))) {
      return z.getEntry("classes.dex") != null;
    } catch (IOException e) {
      return false;
    }
  }

  /** `*` matches any run of characters (dots included); everything else matches itself. */
  static boolean glob(String pattern, String s) {
    int p = 0, i = 0, star = -1, mark = 0;
    while (i < s.length()) {
      if (p < pattern.length() && pattern.charAt(p) == '*') {
        star = p++;
        mark = i;
      } else if (p < pattern.length() && pattern.charAt(p) == s.charAt(i)) {
        p++;
        i++;
      } else if (star >= 0) {
        p = star + 1;
        i = ++mark;
      } else {
        return false;
      }
    }
    while (p < pattern.length() && pattern.charAt(p) == '*') p++;
    return p == pattern.length();
  }

  private static void started(String cls, String test) {
    write("{\"event\":\"started\",\"class\":" + quote(cls) + ",\"test\":" + quote(test) + "}");
  }

  private static void finished(String cls, String test, String status, long ms, Throwable t) {
    finished(cls, test, status, ms, t == null ? null : stack(t));
  }

  private static void finished(String cls, String test, String status, long ms, String detail) {
    tests++;
    StringBuilder s = new StringBuilder();
    s.append("{\"event\":\"finished\",\"class\":").append(quote(cls));
    s.append(",\"test\":").append(quote(test));
    s.append(",\"status\":").append(quote(status)).append(",\"ms\":").append(ms);
    if (detail != null) s.append(",\"stack\":").append(quote(detail.length() > STACK_MAX ? detail.substring(0, STACK_MAX) : detail));
    write(s.append('}').toString());
  }

  private static String stack(Throwable t) {
    StringWriter w = new StringWriter();
    t.printStackTrace(new PrintWriter(w));
    return w.toString();
  }

  private static synchronized void write(String line) {
    try {
      out.write((line + "\n").getBytes(StandardCharsets.UTF_8));
      out.flush();
    } catch (IOException e) {
      // The results file is gone: the host will see a run with no "done".
      Runtime.getRuntime().halt(70);
    }
  }

  private static String quote(String s) {
    StringBuilder b = new StringBuilder("\"");
    for (int i = 0; i < s.length(); i++) {
      char c = s.charAt(i);
      switch (c) {
        case '"': b.append("\\\""); break;
        case '\\': b.append("\\\\"); break;
        case '\n': b.append("\\n"); break;
        case '\r': b.append("\\r"); break;
        case '\t': b.append("\\t"); break;
        default:
          if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
          else b.append(c);
      }
    }
    return b.append('"').toString();
  }
}
