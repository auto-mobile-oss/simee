// The JUnit runner `host_test` runs on host ART (crates/emu-hostart, docs/research/host-art.md).
// One process runs the selected tests and appends one JSON object per line to a results file; the
// host reads the file, not stdout (a test's own output goes there). A line is flushed as it is
// written, so a test that calls System.exit, hangs or crashes the runtime leaves the last
// "started" line without a "finished" one, and a run that ends with no "done" line never ended.
//
//   SimeeRunner --results FILE [--native-lib LIB]... [--props FILE] [--fonts DIR]
//               [--list] [--scan PATH]... [--select CLASS[#METHOD]]... [--select-file FILE]
//               [--filter PATTERN] | [--main CLASS ARG...]
//
// --scan         a jar, APK or dex whose classes are candidates: every one but abstract, anonymous,
//                local and inner (non-static nested) classes; engines decide which hold tests
// --select       one class, or one method of it, instead of scanning
// --select-file  --select, one per line, from a file (a shard of a run's classes)
// --filter       `Class`, `Class#method` or `pkg.*`: `*` matches any run of characters; a test
//                runs when its class matches the part before `#` and its method the part after
// --list         only write a {"event":"class","name":C} line per candidate class, run nothing
// --native-lib   System.load a host libandroid_runtime first (the framework's natives), and any
//                further one after it (natives the first lacks), then
//                --props: set the system properties of a build.prop, and --fonts: load the system
//                fonts of a directory (font_fallback.xml and the font files), as a device does at
//                boot; with a native lib the main Looper is prepared on the runner's thread
//
// --main         run no tests: with the framework ready, call CLASS's main with FILE and the ARGs
//                (`host_app`'s program, app/src/HostApp.kt)
//
// Jupiter (and any other JUnit Platform engine on the classpath) runs through the platform
// launcher. JUnit 4 and JUnit 3 classes run through JUnitCore when no vintage engine is present.
// Compiled against junit 4.13 and the platform 1.x launcher API; neither is bundled (the test
// classpath brings them). A class the runner can't load or read, one that needs Robolectric and
// a Jupiter class with no launcher to run it are each reported as an error of that class.
//
// Records (all strings JSON-escaped, `stack` cut to 8 KiB). Each class that holds tests is named
// before the first test runs and again when it is over, so the host can tell a class the process
// died before from one with nothing in it:
//   {"event":"class","name":C}
//   {"event":"class_done","name":C}
//   {"event":"started","class":C,"test":T}
//   {"event":"finished","class":C,"test":T,"status":S,"ms":N[,"stack":...]}
//   {"event":"done","tests":N,"engines":[...]}
// Names are the source's. In the dex a character a dex name can't hold, as in Kotlin's `a, b`, is U+F000
// plus that character (prepare/test-dex.py, HostArtDexer.kt): names read from a class are turned back
// before they are compared with an argument or written, and an argument's class name is turned
// into the dex's to load it.
// S is ok, failure (an assertion), error (any other throwable), ignored or assumption_failure,
// the names of `am instrument`'s status codes 0, -2, -1, -3 and -4.
import android.system.StructAddrinfo;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.IOException;
import java.io.OutputStream;
import java.io.PrintWriter;
import java.io.StringWriter;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Properties;
import java.util.Set;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import libcore.io.ForwardingOs;
import libcore.io.Os;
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
  /** What a dex has in place of a character no name of its own can hold: this plus the character. */
  private static final int CODED = 0xF000;

  private static OutputStream out;
  private static int tests;

  public static void main(String[] args) throws Exception {
    // For a program that says where its start's time went (app/src/Spans.kt).
    System.setProperty("simee.began", Long.toString(System.nanoTime()));
    String results = null;
    String filter = null;
    List<String> nativeLibs = new ArrayList<>();
    String props = null;
    String fonts = null;
    String fontTable = null;
    String fontTableTo = null;
    String program = null;
    String[] rest = null;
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
        case "--native-lib": nativeLibs.add(args[++i]); break;
        case "--props": props = args[++i]; break;
        case "--fonts": fonts = args[++i]; break;
        case "--font-table": fontTable = args[++i]; break;
        case "--write-font-table": fontTableTo = args[++i]; break;
        case "--main":
          program = args[++i];
          rest = Arrays.copyOfRange(args, i + 1, args.length);
          i = args.length;
          break;
        default: throw new IllegalArgumentException("unknown argument " + args[i]);
      }
    }
    if (results == null) throw new IllegalArgumentException("--results is required");
    out = new FileOutputStream(results, true);
    String classPart = null;
    String methodPart = null;
    if (filter != null) {
      int hash = filter.indexOf('#');
      classPart = hash < 0 ? filter : filter.substring(0, hash);
      methodPart = hash < 0 ? null : filter.substring(hash + 1);
    }
    if (list) {
      for (String n : candidates(scan, classPart)) event("class", n);
      write("{\"event\":\"done\",\"engines\":[]}");
      out.close();
      Runtime.getRuntime().halt(0);
    }
    DeviceHosts.install();
    if (!nativeLibs.isEmpty()) {
      try {
        loadNative(nativeLibs.get(0), props);
        for (String lib : nativeLibs.subList(1, nativeLibs.size())) System.load(lib);
        if (fontTable != null) {
          readFonts(fontTable);
        } else if (fonts != null) {
          Map<String, ?> faces = loadFonts(fonts);
          if (fontTableTo != null) writeFonts(faces, fontTableTo);
        }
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

    if (program != null) {
      // Another program in place of the tests, with the framework ready: it writes the results itself.
      List<String> given = new ArrayList<>(Arrays.asList(rest));
      given.add(0, results);
      Class.forName(program).getMethod("main", String[].class).invoke(null, (Object) given.toArray(new String[0]));
      Runtime.getRuntime().halt(0);
    }

    // The classes to run, and the method glob that was named for a class (or null: all of it).
    List<String> selected = new ArrayList<>();
    final Map<String, String> methods = new HashMap<>();
    for (String s : select) {
      int hash = s.indexOf('#');
      if (hash >= 0 && present(coded(s, false))) hash = -1; // a class with a # in its name
      String cls = hash < 0 ? s : s.substring(0, hash);
      selected.add(cls);
      if (hash >= 0) methods.put(cls, s.substring(hash + 1));
    }
    if (select.isEmpty()) selected.addAll(candidates(scan, classPart));
    final String methodGlob = methodPart;
    // Said before any of them is looked at: a process that dies while it reads them names them all.
    for (String s : selected) event("selected", s);

    boolean vintage = present("org.junit.vintage.engine.VintageTestEngine");
    boolean launcher = present("org.junit.platform.launcher.core.LauncherFactory");
    boolean engine = launcher && present("org.junit.jupiter.engine.JupiterTestEngine");
    Set<String> all = new LinkedHashSet<>();
    for (String path : scan) all.addAll(classNames(path));
    List<Class<?>> platform = new ArrayList<>();
    Map<Class<?>, Runner> junit4 = new LinkedHashMap<>();
    for (String name : selected) {
      // A class of the test dex the classpath can't link (a missing dependency) or that can't run
      // here: its tests don't run, and it says so.
      try {
        Class<?> c = load(name);
        // A class nested in one that isn't there (D8 refused it) loads, and then breaks whoever asks.
        c.getEnclosingClass();
        String why = robolectric(c);
        if (why != null) {
          classError(name, why);
          continue;
        }
        boolean four = !vintage && isJUnit4(c);
        boolean jupiter = isJupiter(c, all);
        if (jupiter) unreadableNested(c);
        if (four) {
          Runner r = junit4Runner(c, methods.containsKey(name) ? methods.get(name) : methodGlob);
          if (r != null) junit4.put(c, r);
        }
        // A class can hold both kinds: each engine runs its own.
        if (launcher && (jupiter || !four)) {
          platform.add(c);
        }
        if (jupiter && !engine) {
          classError(name, "a JUnit Jupiter class needs junit-platform-launcher and junit-jupiter-engine on the test classpath");
        }
      } catch (Throwable t) {
        classError(name, stack(t));
      }
    }

    PlatformRun platformRun = platform.isEmpty() ? null : discover(platform, methods, methodGlob);
    Set<String> onPlatform = platformRun == null ? new LinkedHashSet<>() : platformRun.classes();
    Set<String> holding = new LinkedHashSet<>();
    for (Class<?> c : junit4.keySet()) holding.add(original(c.getName()));
    holding.addAll(onPlatform);
    for (String c : holding) event("class", c);
    write("{\"event\":\"announced\"}");
    List<String> engines = new ArrayList<>();
    for (Map.Entry<Class<?>, Runner> c : junit4.entrySet()) {
      String name = original(c.getKey().getName());
      runJUnit4(c.getValue(), methods.containsKey(name) ? methods.get(name) : methodGlob);
      // The platform's engines say it when its other tests are to come.
      if (!onPlatform.contains(name)) event("class_done", name);
    }
    if (!junit4.isEmpty()) engines.add("junit4");
    if (platformRun != null) {
      engines.add("platform");
      platformRun.execute();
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

  /**
   * The system properties while the native library loads: its JNI_OnLoad registers SystemProperties,
   * asks System.getProperty for "graphics_native_classes", and only then works out
   * ro.product.cpu.abilist from ro.system.product.cpu.abilist64, once. Set any later, the list stays
   * empty and android.os.Build's initializer indexes it (#4720). So the answer to that question is a
   * Properties that first sets the build.prop.
   */
  private static final class Seed extends Properties {
    private final String path;
    private boolean done;
    Exception error;

    Seed(Properties real, String path) {
      super(real);
      this.path = path;
    }

    boolean done() { return done; }

    @Override public String getProperty(String key, String def) {
      if (!done && key.equals("graphics_native_classes")) {
        done = true;
        try {
          setProperties(path);
        } catch (Exception e) {
          error = e; // rethrown by loadNative: the caller here is native code
        }
      }
      return super.getProperty(key, def);
    }
  }

  /**
   * "localhost" as a device's /system/etc/hosts has it, 127.0.0.1 alone. The host's own file often
   * lists ::1 too, and its getaddrinfo answers that first: a test server on "localhost" then
   * listens where nothing that dials 127.0.0.1 finds it.
   */
  private static final class DeviceHosts extends ForwardingOs {
    private DeviceHosts(Os os) {
      super(os);
    }

    static void install() {
      Os os = Os.getDefault();
      if (!Os.compareAndSetDefault(os, new DeviceHosts(os))) throw new IllegalStateException("libcore's Os changed");
    }

    @Override
    public InetAddress[] android_getaddrinfo(String node, StructAddrinfo hints, int netId) throws android.system.GaiException {
      if (!"localhost".equalsIgnoreCase(node)) return super.android_getaddrinfo(node, hints, netId);
      try {
        return new InetAddress[] {InetAddress.getByAddress(node, new byte[] {127, 0, 0, 1})};
      } catch (java.net.UnknownHostException e) {
        throw new AssertionError(e); // four bytes are an address
      }
    }
  }

  /** System.load, with the build.prop at props (if any) set on the way. */
  private static void loadNative(String lib, String props) throws Exception {
    if (props == null) {
      System.load(lib);
      return;
    }
    Field f = System.class.getDeclaredField("props"); // System.setProperties would copy the Seed
    f.setAccessible(true);
    Properties real = (Properties) f.get(null);
    Seed seed = new Seed(real, props);
    f.set(null, seed);
    try {
      System.load(lib);
    } finally {
      f.set(null, real);
    }
    if (seed.error != null) throw seed.error;
    if (!seed.done()) setProperties(props);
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

  /** Typeface.loadPreinstalledSystemFontMap with the directories as arguments (hidden APIs, by reflection). Gives the faces by name. */
  @SuppressWarnings("unchecked")
  private static Map<String, ?> loadFonts(String dir) throws Exception {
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
    setFonts(faces);
    return faces;
  }

  /** The table readFonts maps: the faces' native halves point into it for as long as the process runs. */
  private static MappedByteBuffer fontTable;

  /**
   * The system's fonts from a table that writeFonts made, as an app's process on a phone gets them from
   * system_server. It takes 0.1 ms; to build them takes over 20 (#5729).
   */
  private static void readFonts(String path) throws Exception {
    try (FileInputStream in = new FileInputStream(path)) {
      fontTable = in.getChannel().map(FileChannel.MapMode.READ_ONLY, 0, in.getChannel().size());
    }
    Map<String, Object> faces = new LinkedHashMap<>();
    Class.forName("android.graphics.Typeface").getMethod("deserializeFontMap", ByteBuffer.class, Map.class).invoke(null, fontTable, faces);
    if (faces.isEmpty()) throw new IOException(path + " has no fonts");
    setFonts(faces);
  }

  /** Typeface.serializeFontMap into a file: it writes to a SharedMemory, which a host has none of. */
  private static void writeFonts(Map<String, ?> faces, String path) throws Exception {
    Class<?> tf = Class.forName("android.graphics.Typeface");
    Method write = tf.getDeclaredMethod("nativeWriteTypefaces", ByteBuffer.class, int.class, long[].class);
    Method string = tf.getDeclaredMethod("writeString", ByteArrayOutputStream.class, String.class);
    write.setAccessible(true);
    string.setAccessible(true);
    Field handle = tf.getField("native_instance");
    long[] natives = new long[faces.size()];
    ByteArrayOutputStream names = new ByteArrayOutputStream();
    int n = 0;
    for (Map.Entry<String, ?> e : faces.entrySet()) {
      natives[n++] = handle.getLong(e.getValue());
      string.invoke(null, names, e.getKey());
    }
    int size = (Integer) write.invoke(null, null, Integer.BYTES, natives);
    ByteBuffer b = ByteBuffer.allocateDirect(Integer.BYTES + size + names.size());
    b.putInt(size);
    if ((Integer) write.invoke(null, b, Integer.BYTES, natives) != size) throw new IOException("the font table changed its size");
    b.position(Integer.BYTES + size);
    b.put(names.toByteArray());
    b.flip();
    try (FileOutputStream to = new FileOutputStream(path)) {
      while (b.hasRemaining()) to.getChannel().write(b);
    }
  }

  private static void setFonts(Map<String, ?> faces) throws Exception {
    Class<?> tf = Class.forName("android.graphics.Typeface");
    // setSystemFontMap writes Typeface's static finals (DEFAULT, ...) through JNI. ART 16, the Mac's
    // runtime, aborts on that unless the process targets API 36 or earlier, and a host runtime has no
    // target. Only for this call: with a target, ART also verifies dex files in the background and
    // leaves a .vdex beside them.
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
    listFonts(tf, faces);
  }

  /**
   * Fills what SystemFonts.getAvailableFonts() lists, as Typeface does for an app that gets its fonts from
   * system_server. Without it the list is empty.
   */
  private static void listFonts(Class<?> tf, Map<String, ?> faces) throws Exception {
    try {
      Method add = tf.getDeclaredMethod("nativeAddFontCollections", long.class);
      add.setAccessible(true);
      Field handle = tf.getField("native_instance");
      for (Object face : faces.values()) add.invoke(null, handle.getLong(face));
    } catch (NoSuchMethodException e) {
      // A framework that lists them in another way.
    } catch (InvocationTargetException e) {
      if (!(e.getCause() instanceof UnsatisfiedLinkError)) throw e;
    }
  }

  /** A main Looper on this thread, which tests (a Handler on Looper.getMainLooper()) expect. */
  private static void prepareMainLooper() throws Exception {
    Class<?> looper = Class.forName("android.os.Looper");
    if (looper.getMethod("getMainLooper").invoke(null) == null) looper.getMethod("prepareMainLooper").invoke(null);
  }

  /**
   * Discovery of all the classes at once. One class an engine can't read fails it for every class, so
   * then each is tried alone: those that fail are reported and the rest run. Null when none is left.
   */
  private static PlatformRun discover(List<Class<?>> classes, Map<String, String> methods, String methodGlob) {
    try {
      return new PlatformRun(classes, methods, methodGlob);
    } catch (Throwable all) {
      List<Class<?>> readable = new ArrayList<>();
      for (Class<?> c : classes) {
        try {
          new PlatformRun(java.util.Collections.<Class<?>>singletonList(c), methods, methodGlob);
          readable.add(c);
        } catch (Throwable t) {
          classError(c.getName(), stack(t));
        }
      }
      return readable.isEmpty() ? null : new PlatformRun(readable, methods, methodGlob);
    }
  }

  /** The classes the platform's engines run: discovered first, so what will run is known before it does. */
  private static final class PlatformRun implements TestExecutionListener {
    private final Launcher launcher;
    private final TestPlan plan;
    private final Map<String, Long> begun = new java.util.concurrent.ConcurrentHashMap<>();

    PlatformRun(List<Class<?>> classes, final Map<String, String> methods, final String methodGlob) {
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
                  String cls = original(src.getClassName());
                  String g = methods.containsKey(cls) ? methods.get(cls) : methodGlob;
                  return g == null || glob(g, original(src.getMethodName()))
                      ? org.junit.platform.engine.FilterResult.included("method")
                      : org.junit.platform.engine.FilterResult.excluded("method filter");
                });
      }
      LauncherDiscoveryRequest request = b.build();
      launcher = LauncherFactory.create();
      plan = launcher.discover(request);
    }

    /** The class a top-level container of an engine stands for, or null for anything else. */
    private String topClass(TestIdentifier id) {
      if (!id.isContainer() || !id.getSource().isPresent() || !(id.getSource().get() instanceof ClassSource)) return null;
      TestIdentifier parent = plan.getParent(id).orElse(null);
      if (parent == null || parent.getParentId().isPresent()) return null;
      return original(((ClassSource) id.getSource().get()).getClassName());
    }

    /** The classes the engines found tests in. */
    Set<String> classes() {
      Set<String> found = new LinkedHashSet<>();
      for (TestIdentifier engine : plan.getRoots()) {
        for (TestIdentifier id : plan.getChildren(engine)) {
          String c = topClass(id);
          if (c != null) found.add(c);
        }
      }
      return found;
    }

    void execute() {
      launcher.execute(plan, this);
    }

    private String classOf(TestIdentifier id) {
      // A dynamic test may have no source of its own: its class is its nearest parent's.
      for (TestIdentifier at = id; at != null; at = plan.getParent(at).orElse(null)) {
        Object s = at.getSource().orElse(null);
        if (s instanceof MethodSource) return original(((MethodSource) s).getClassName());
        if (s instanceof ClassSource) return original(((ClassSource) s).getClassName());
      }
      return "<unknown>";
    }

    /** A test's display name, as Gradle's reports name it (`adds()`, `[1] 2`). */
    private String nameOf(TestIdentifier id) {
      Object s = id.getSource().orElse(null);
      if (!id.isTest() && s instanceof ClassSource) return "<class>";
      String name = id.getDisplayName();
      if (!(s instanceof MethodSource)) return name;
      // Only one made of a changed name is turned back: another's text may hold such a character itself.
      String from = ((MethodSource) s).getClassName() + ((MethodSource) s).getMethodName();
      return original(from).equals(from) ? name : original(name);
    }

    @Override
    public void executionSkipped(TestIdentifier id, String reason) {
      // A skipped container (a @Disabled class or template) says nothing about the tests in it.
      Set<TestIdentifier> children = plan.getChildren(id);
      if (id.isTest() || children.isEmpty()) {
        started(classOf(id), nameOf(id));
        finished(classOf(id), nameOf(id), "ignored", 0, reason);
      } else {
        for (TestIdentifier c : children) executionSkipped(c, reason);
      }
      over(id);
    }

    @Override
    public void executionStarted(TestIdentifier id) {
      if (!id.isTest()) return;
      begun.put(id.getUniqueId(), System.nanoTime());
      started(classOf(id), nameOf(id));
    }

    @Override
    public void executionFinished(TestIdentifier id, TestExecutionResult r) {
      // A container that didn't succeed (a @BeforeAll, a class that doesn't initialize) has no
      // test of its own to carry that: record it as one of the container's.
      if (id.isTest() || r.getStatus() != TestExecutionResult.Status.SUCCESSFUL) {
        long ms = since(begun.remove(id.getUniqueId()));
        if (!id.isTest()) started(classOf(id), nameOf(id));
        String status = "ok";
        Throwable t = r.getThrowable().orElse(null);
        if (r.getStatus() == TestExecutionResult.Status.ABORTED) status = "assumption_failure";
        else if (r.getStatus() == TestExecutionResult.Status.FAILED) status = t instanceof AssertionError ? "failure" : "error";
        finished(classOf(id), nameOf(id), status, ms, t);
      }
      over(id);
    }

    private void over(TestIdentifier id) {
      String c = topClass(id);
      if (c != null) event("class_done", c);
    }
  }

  /** JUnit's runner of a class with the method glob applied, or null when the glob matches none of it. */
  private static Runner junit4Runner(Class<?> c, final String methodGlob) {
    Runner runner = Request.aClass(c).getRunner();
    // An @Ignore'd class is one event with no method: its own runner names the tests in it.
    if (runner instanceof org.junit.internal.builders.IgnoredClassRunner) {
      return methodGlob == null || !children(c, methodGlob).isEmpty() ? runner : null;
    }
    if (methodGlob != null && runner instanceof Filterable) {
      try {
        ((Filterable) runner).filter(new Filter() {
          @Override
          public boolean shouldRun(Description d) {
            if (d.getMethodName() != null) return glob(methodGlob, name(d));
            for (Description child : d.getChildren()) if (shouldRun(child)) return true;
            return d.getChildren().isEmpty();
          }

          @Override
          public String describe() {
            return "method " + methodGlob;
          }
        });
      } catch (NoTestsRemainException e) {
        return null;
      }
    }
    return runner;
  }

  /** The test methods of an @Ignore'd class the glob matches. */
  private static List<Description> children(Class<?> c, String methodGlob) {
    List<Description> out = new ArrayList<>();
    try {
      Runner r = new org.junit.internal.builders.AllDefaultPossibilitiesBuilder(true) {
        @Override
        protected org.junit.internal.builders.IgnoredBuilder ignoredBuilder() {
          return new org.junit.internal.builders.IgnoredBuilder() {
            @Override
            public Runner runnerForClass(Class<?> testClass) {
              return null;
            }
          };
        }
      }.runnerForClass(c);
      for (Description d : r.getDescription().getChildren()) {
        if (d.getMethodName() != null && (methodGlob == null || glob(methodGlob, name(d)))) out.add(d);
      }
    } catch (Throwable t) {
      // The class is ignored and can't be read either: it is reported as one ignored entry.
    }
    return out;
  }

  private static void runJUnit4(Runner runner, final String methodGlob) {
    final Map<String, Long> begun = new java.util.concurrent.ConcurrentHashMap<>();
    final Set<String> reported = java.util.Collections.newSetFromMap(new java.util.concurrent.ConcurrentHashMap<>());
    JUnitCore core = new JUnitCore();
    core.addListener(
        new RunListener() {
          private String key(Description d) {
            return d.getClassName() + "#" + d.getMethodName();
          }

          @Override
          public void testStarted(Description d) {
            reported.remove(key(d));
            begun.put(key(d), System.nanoTime());
            started(original(d.getClassName()), name(d));
          }

          @Override
          public void testFailure(Failure f) {
            Description d = f.getDescription();
            Throwable t = f.getException();
            if (d.getMethodName() == null) {
              // A class-level failure (@BeforeClass, initialization): no test started.
              classError(d.getClassName(), stack(t));
              return;
            }
            // A test and its @After can both fail: one record, the first.
            if (!reported.add(key(d))) return;
            finished(original(d.getClassName()), name(d), t instanceof AssertionError ? "failure" : "error", since(begun.get(key(d))), t);
          }

          @Override
          public void testAssumptionFailure(Failure f) {
            Description d = f.getDescription();
            if (d.getMethodName() == null) started(original(d.getClassName()), "<class>");
            if (!reported.add(key(d))) return;
            finished(original(d.getClassName()), name(d), "assumption_failure", since(begun.get(key(d))), f.getException());
          }

          @Override
          public void testIgnored(Description d) {
            List<Description> in = java.util.Collections.singletonList(d);
            if (d.getMethodName() == null && d.getTestClass() != null) {
              List<Description> c = children(d.getTestClass(), methodGlob);
              if (!c.isEmpty()) in = c;
            }
            for (Description t : in) {
              started(original(t.getClassName()), name(t));
              finished(original(t.getClassName()), name(t), "ignored", 0, (Throwable) null);
            }
          }

          @Override
          public void testFinished(Description d) {
            if (!reported.contains(key(d))) {
              finished(original(d.getClassName()), name(d), "ok", since(begun.get(key(d))), (Throwable) null);
            }
          }
        });
    core.run(runner);
  }

  private static String name(Description d) {
    String name = d.getMethodName();
    if (name == null) return "<class>";
    int args = name.indexOf('['); // Parameterized's, whose text is the test's own
    return args < 0 ? original(name) : original(name.substring(0, args)) + name.substring(args);
  }

  private static boolean isCoded(int c, boolean spaces) {
    return c >= 0 && c < 0x20
        || c >= 0x20 && c < 0x7F && "!\"#%&'()*+,:<=>?@\\]^`{|}~".indexOf(c) >= 0
        || c >= 0x7F && c < 0xA0
        || c >= 0x200B && c < 0x2010
        || c >= 0x2028 && c < 0x202F
        || c == 0xFEFF
        || c >= 0xFFF0 && c < 0x10000
        // A dex for API 29 or lower holds no spaces either.
        || spaces && (c == ' ' || c == 0xA0 || c == 0x1680 || c >= 0x2000 && c < 0x200B || c == 0x202F || c == 0x205F || c == 0x3000);
  }

  /** The name in the dex of one in the source. */
  private static String coded(String name, boolean spaces) {
    StringBuilder b = new StringBuilder();
    for (int i = 0; i < name.length(); i++) {
      char c = name.charAt(i);
      if (isCoded(c, spaces)) b.appendCodePoint(CODED + c);
      else b.append(c);
    }
    return b.toString();
  }

  /** The name in the source of one in the dex. */
  private static String original(String name) {
    StringBuilder b = null;
    for (int i = 0, c; i < name.length(); i += Character.charCount(c)) {
      c = name.codePointAt(i);
      boolean coded = isCoded(c - CODED, true);
      if (coded && b == null) b = new StringBuilder().append(name, 0, i);
      if (b != null) b.appendCodePoint(coded ? c - CODED : c);
    }
    return b == null ? name : b.toString();
  }

  /** The class a name in the source stands for. */
  private static Class<?> load(String name) throws ClassNotFoundException {
    String coded = coded(name, false);
    try {
      return Class.forName(coded, false, SimeeRunner.class.getClassLoader());
    } catch (ClassNotFoundException e) {
      String older = coded(name, true);
      if (older.equals(coded)) throw e;
      return Class.forName(older, false, SimeeRunner.class.getClassLoader());
    }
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

  /** Whether JUnit 4 would run this class: an @Test method, a @RunWith or a JUnit 3 TestCase. */
  private static boolean isJUnit4(Class<?> c) {
    if (!present("org.junit.Test")) return false;
    if (junit.framework.TestCase.class.isAssignableFrom(c) || c.isAnnotationPresent(org.junit.runner.RunWith.class)) return true;
    // Declared, not only public: JUnit reports an @Test that isn't public as the class's error.
    for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) {
      for (Method m : k.getDeclaredMethods()) if (m.isAnnotationPresent(org.junit.Test.class)) return true;
    }
    return false;
  }

  /**
   * Whether Jupiter runs tests of this class: a method carries one of its annotations, or a @Nested
   * class does. `all` names the classes of the test files, for one whose nested classes can't be read.
   */
  private static boolean isJupiter(Class<?> c, Set<String> all) {
    for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) {
      if (hasJupiterMethod(k)) return true;
      for (Class<?> i : k.getInterfaces()) if (hasJupiterMethod(i)) return true;
      try {
        for (Class<?> n : k.getDeclaredClasses()) if (isNested(n) && isJupiter(n, all)) return true;
      } catch (LinkageError e) {
        for (String n : all) if (n.startsWith(k.getName() + "$") && holdsNested(n)) return true;
      }
    }
    return false;
  }

  private static boolean hasJupiterMethod(Class<?> c) {
    for (Method m : c.getDeclaredMethods()) {
      for (java.lang.annotation.Annotation a : m.getAnnotations()) {
        if (isJupiterAnnotation(a.annotationType(), new java.util.HashSet<>())) return true;
      }
    }
    return false;
  }

  /** One of Jupiter's annotations, or one a project composed of them. */
  private static boolean isJupiterAnnotation(Class<?> a, Set<Class<?>> seen) {
    if (a.getName().startsWith("org.junit.jupiter.")) return true;
    if (a.getName().startsWith("java.") || !seen.add(a)) return false;
    for (java.lang.annotation.Annotation m : a.getAnnotations()) if (isJupiterAnnotation(m.annotationType(), seen)) return true;
    return false;
  }

  /** Whether a class is one of Jupiter's @Nested classes. */
  private static boolean isNested(Class<?> c) {
    if (java.lang.reflect.Modifier.isStatic(c.getModifiers())) return false;
    for (java.lang.annotation.Annotation a : c.getAnnotations()) {
      if (a.annotationType().getName().equals("org.junit.jupiter.api.Nested")) return true;
    }
    return false;
  }

  /** Whether the class named is @Nested, or can't be read to tell. */
  private static boolean holdsNested(String name) {
    try {
      return isNested(Class.forName(name, false, SimeeRunner.class.getClassLoader()));
    } catch (Throwable t) {
      return !name.matches(".*\\$[0-9].*");
    }
  }

  /**
   * Reports each class of a Jupiter class whose nested classes can't be listed, since one of them isn't
   * there or doesn't load: Jupiter logs that and runs none of them, the intact ones included.
   */
  private static void unreadableNested(Class<?> c) {
    for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) {
      Class<?>[] nested;
      try {
        nested = k.getDeclaredClasses();
      } catch (LinkageError e) {
        classError(c.getName(), "none of the nested classes of " + original(k.getName()) + " ran, since one of them can't be read: " + stack(e));
        continue;
      }
      for (Class<?> n : nested) if (isNested(n)) unreadableNested(n);
    }
  }

  /** Why a class that runs under Robolectric can't run here, or null. */
  private static String robolectric(Class<?> c) {
    if (!present("org.junit.runner.RunWith")) return null;
    org.junit.runner.RunWith w = c.getAnnotation(org.junit.runner.RunWith.class);
    for (Class<?> r = w == null ? null : w.value(); r != null; r = r.getSuperclass()) {
      if (r.getName().startsWith("org.robolectric.") || r.getName().endsWith(".AndroidJUnit4")) {
        return "runs under Robolectric (" + w.value().getName() + "), which host ART doesn't support yet (issue 4692)";
      }
    }
    return null;
  }

  /** The classes of `paths` that may hold tests, by their names in the source, narrowed by a class glob. */
  private static Set<String> candidates(List<String> paths, String classGlob) throws IOException {
    Set<String> names = new LinkedHashSet<>();
    for (String path : paths) {
      for (String n : classNames(path)) {
        if (n.equals("SimeeRunner") || n.startsWith("SimeeRunner$")) continue;
        String name = original(n);
        if ((classGlob == null || glob(classGlob, name)) && mayHoldTests(n, outerSelected(classGlob, name))) names.add(name);
      }
    }
    return names;
  }

  /** Whether the glob also picks a class this one is nested in. */
  private static boolean outerSelected(String classGlob, String name) {
    if (classGlob == null) return true;
    for (int i = name.indexOf('$'); i >= 0; i = name.indexOf('$', i + 1)) {
      if (glob(classGlob, name.substring(0, i))) return true;
    }
    return false;
  }

  /**
   * Leaves out what no build tool runs: abstract, synthetic, anonymous and local classes, and inner
   * classes that aren't @Nested. A @Nested class and one an Enclosed runner runs go with their outer
   * class, so they are named only when that one isn't selected. A class that doesn't load stays, to
   * be reported.
   */
  private static boolean mayHoldTests(String name, boolean outerSelected) {
    boolean numbered = name.matches(".*\\$[0-9].*");
    try {
      Class<?> c = Class.forName(name, false, SimeeRunner.class.getClassLoader());
      if (c.isInterface() || c.isSynthetic() || java.lang.reflect.Modifier.isAbstract(c.getModifiers())) return false;
      if (name.indexOf('$') < 0) return true;
      if (c.isAnonymousClass() || c.isLocalClass()) return false;
      Class<?> outer = c.getEnclosingClass();
      if (outer == null) return !numbered;
      if (!java.lang.reflect.Modifier.isStatic(c.getModifiers())) return !outerSelected && isNested(c);
      if (!outerSelected) return true;
      if (!present("org.junit.runner.RunWith")) return true;
      org.junit.runner.RunWith w = outer.getAnnotation(org.junit.runner.RunWith.class);
      return w == null || !w.value().getName().equals("org.junit.experimental.runners.Enclosed");
    } catch (Throwable t) {
      return !numbered;
    }
  }

  /** The class names a jar, APK or dex holds. */
  private static List<String> classNames(String path) throws IOException {
    List<String> names = new ArrayList<>();
    if (path.endsWith(".dex") || isZipWithDex(path)) {
      try {
        Class<?> dexFile = Class.forName("dalvik.system.DexFile");
        Object df = dexFile.getConstructor(String.class).newInstance(path);
        @SuppressWarnings("unchecked")
        Enumeration<String> e = (Enumeration<String>) dexFile.getMethod("entries").invoke(df);
        while (e.hasMoreElements()) names.add(e.nextElement());
        return names;
      } catch (ReflectiveOperationException e) {
        throw new IOException(path + ": reading its classes: " + e, e);
      }
    }
    try (ZipFile z = new ZipFile(new File(path))) {
      for (Enumeration<? extends ZipEntry> e = z.entries(); e.hasMoreElements(); ) {
        String n = e.nextElement().getName();
        if (n.endsWith(".class") && !n.startsWith("META-INF/")) names.add(n.substring(0, n.length() - 6).replace('/', '.'));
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

  private static void event(String event, String cls) {
    write("{\"event\":" + quote(event) + ",\"name\":" + quote(cls) + "}");
  }

  /** A class none of whose tests ran, and why. */
  private static void classError(String cls, String why) {
    cls = original(cls);
    started(cls, "<class>");
    finished(cls, "<class>", "error", 0, why);
  }

  private static void started(String cls, String test) {
    write("{\"event\":\"started\",\"class\":" + quote(cls) + ",\"test\":" + quote(test) + "}");
  }

  private static void finished(String cls, String test, String status, long ms, Throwable t) {
    finished(cls, test, status, ms, t == null ? null : stack(t));
  }

  private static synchronized void finished(String cls, String test, String status, long ms, String detail) {
    tests++;
    StringBuilder s = new StringBuilder();
    s.append("{\"event\":\"finished\",\"class\":").append(quote(cls));
    s.append(",\"test\":").append(quote(test));
    s.append(",\"status\":").append(quote(status)).append(",\"ms\":").append(ms);
    if (detail != null) s.append(",\"stack\":").append(quote(detail.length() > STACK_MAX ? detail.substring(0, STACK_MAX) : detail));
    write(s.append('}').toString());
  }

  /** The stack, its frames with the source's names. A message stays as it is: its text is the test's own. */
  private static String stack(Throwable t) {
    StringWriter w = new StringWriter();
    t.printStackTrace(new PrintWriter(w));
    StringBuilder b = new StringBuilder();
    for (String line : w.toString().split("(?<=\n)")) b.append(line.trim().startsWith("at ") ? original(line) : line);
    return b.toString();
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
    if (s == null) return "\"\"";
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
