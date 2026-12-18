package dev.simee.bazel.testing;

import static org.junit.platform.engine.discovery.DiscoverySelectors.selectClass;

import java.io.IOException;
import java.io.PrintWriter;
import java.io.StringWriter;
import java.net.MalformedURLException;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import org.junit.platform.engine.TestExecutionResult;
import org.junit.platform.engine.discovery.ClassSelector;
import org.junit.platform.launcher.Launcher;
import org.junit.platform.launcher.LauncherDiscoveryRequest;
import org.junit.platform.launcher.TestExecutionListener;
import org.junit.platform.launcher.TestIdentifier;
import org.junit.platform.launcher.TestPlan;
import org.junit.platform.launcher.core.LauncherDiscoveryRequestBuilder;
import org.junit.platform.launcher.core.LauncherFactory;
import org.junit.platform.launcher.listeners.SummaryGeneratingListener;
import org.junit.platform.launcher.listeners.TestExecutionSummary;

/**
 * Runs one module's unit tests in one JVM, the way Gradle's test task does, on the JUnit Platform
 * (JUnit 4 through the vintage engine, Robolectric included, and JUnit Jupiter).
 *
 * <p>The test classes are the top-level classes of the module's test jar, listed in the file the
 * system property {@code simee.test.classes} names (a runfiles path, written by
 * //bazel/android:defs.bzl); a class with no tests is skipped. Bazel's sharding splits the classes
 * by name: shard i of n runs the classes at positions i, i + n, ... of the sorted list, so each
 * shard keeps one JVM (and one Robolectric sandbox per SDK) for its classes. A {@code
 * TESTBRIDGE_TEST_ONLY} filter ({@code bazel test --test_filter=}) keeps the classes whose name
 * contains it. Results go to stdout and to Bazel's JUnit XML file. in_module_dir.sh starts it in
 * the module's directory, where Gradle runs a module's tests.
 *
 * <p>Gradle puts a module's {@code src/test/resources} on the test classpath as a directory, and
 * some tests turn a resource's URL into a {@link java.io.File}. The context class loader finds a
 * resource in that directory (below the working directory) before the copy in the test jar.
 */
public final class ShardedTestRunner {
  private ShardedTestRunner() {}

  /** Resources from a directory first, then from the parent; classes from the parent. */
  private static final class ResourcesFirst extends ClassLoader {
    private final Path dir;

    ResourcesFirst(Path dir, ClassLoader parent) {
      super(parent);
      this.dir = dir;
    }

    private URL local(String name) {
      Path p = dir.resolve(name).normalize();
      if (!p.startsWith(dir) || !Files.exists(p)) return null;
      try {
        return p.toUri().toURL();
      } catch (MalformedURLException e) {
        return null;
      }
    }

    @Override
    public URL getResource(String name) {
      URL url = local(name);
      return url != null ? url : super.getResource(name);
    }

    @Override
    public Enumeration<URL> getResources(String name) throws IOException {
      URL url = local(name);
      List<URL> all = new ArrayList<>();
      if (url != null) all.add(url);
      all.addAll(Collections.list(super.getResources(name)));
      return Collections.enumeration(all);
    }
  }

  public static void main(String[] args) throws IOException {
    Path resources = Paths.get("src/test/resources").toAbsolutePath();
    if (Files.isDirectory(resources)) {
      Thread.currentThread()
          .setContextClassLoader(new ResourcesFirst(resources, Thread.currentThread().getContextClassLoader()));
    }
    String listPath = System.getProperty("simee.test.classes");
    if (listPath == null) {
      System.err.println("simee.test.classes is not set");
      System.exit(2);
    }
    Path list = runfile(listPath);
    List<String> classes = new ArrayList<>();
    for (String line : Files.readAllLines(list, StandardCharsets.UTF_8)) {
      String name = line.trim();
      if (!name.isEmpty()) classes.add(name);
    }
    classes.sort(null);

    String filter = System.getenv("TESTBRIDGE_TEST_ONLY");
    if (filter != null && !filter.isEmpty()) {
      classes.removeIf(c -> !c.contains(filter));
    }

    int total = intEnv("TEST_TOTAL_SHARDS", 1);
    int index = intEnv("TEST_SHARD_INDEX", 0);
    String status = System.getenv("TEST_SHARD_STATUS_FILE");
    if (status != null) Files.write(Paths.get(status), new byte[0]);

    List<ClassSelector> selectors = new ArrayList<>();
    for (int i = 0; i < classes.size(); i++) {
      if (i % total == index) selectors.add(selectClass(classes.get(i)));
    }
    System.out.printf("shard %d of %d: %d test classes%n", index + 1, total, selectors.size());
    if (selectors.isEmpty()) {
      writeXml(new XmlListener(), 0);
      System.exit(0);
    }

    LauncherDiscoveryRequest request =
        LauncherDiscoveryRequestBuilder.request().selectors(selectors).build();
    Launcher launcher = LauncherFactory.create();
    SummaryGeneratingListener summary = new SummaryGeneratingListener();
    XmlListener xml = new XmlListener();
    long start = System.nanoTime();
    launcher.execute(request, summary, xml, new ProgressListener());
    long seconds = (System.nanoTime() - start) / 1_000_000_000L;

    TestExecutionSummary result = summary.getSummary();
    StringWriter failures = new StringWriter();
    result.printFailuresTo(new PrintWriter(failures), 40);
    System.out.print(failures);
    result.printTo(new PrintWriter(System.out, true));
    writeXml(xml, seconds);
    boolean failed = result.getTotalFailureCount() > 0 || result.getContainersFailedCount() > 0;
    System.exit(failed ? 1 : 0);
  }

  private static Path runfile(String rlocation) {
    Path direct = Paths.get(rlocation);
    if (direct.isAbsolute() && Files.exists(direct)) return direct;
    for (String var : new String[] {"RUNFILES_DIR", "TEST_SRCDIR", "JAVA_RUNFILES"}) {
      String dir = System.getenv(var);
      if (dir != null) {
        Path p = Paths.get(dir, rlocation);
        if (Files.exists(p)) return p;
      }
    }
    return direct;
  }

  private static int intEnv(String name, int fallback) {
    String v = System.getenv(name);
    return v == null || v.isEmpty() ? fallback : Integer.parseInt(v);
  }

  private static void writeXml(XmlListener xml, long seconds) throws IOException {
    String out = System.getenv("XML_OUTPUT_FILE");
    if (out == null) return;
    Files.writeString(Paths.get(out), xml.render(seconds), StandardCharsets.UTF_8);
  }

  /** One line per finished class, so a long shard shows progress in the test log. */
  private static final class ProgressListener implements TestExecutionListener {
    @Override
    public void executionFinished(TestIdentifier id, TestExecutionResult result) {
      if (id.getSource().map(s -> s instanceof org.junit.platform.engine.support.descriptor.ClassSource).orElse(false)) {
        System.out.printf("%s %s%n", result.getStatus(), id.getLegacyReportingName());
      }
    }
  }

  /** A JUnit XML report of the shard's test methods, for Bazel's test.xml. */
  private static final class XmlListener implements TestExecutionListener {
    private final StringBuilder cases = new StringBuilder();
    private final Map<String, Long> started = new ConcurrentHashMap<>();
    private int tests;
    private int failures;
    private int skipped;
    private TestPlan plan;

    @Override
    public void testPlanExecutionStarted(TestPlan testPlan) {
      plan = testPlan;
    }

    @Override
    public void executionStarted(TestIdentifier id) {
      started.put(id.getUniqueId(), System.nanoTime());
    }

    @Override
    public synchronized void executionSkipped(TestIdentifier id, String reason) {
      if (!id.isTest()) return;
      tests++;
      skipped++;
      cases.append(testcase(id, 0)).append("><skipped message=\"").append(esc(reason)).append("\"/></testcase>\n");
    }

    @Override
    public synchronized void executionFinished(TestIdentifier id, TestExecutionResult result) {
      boolean failedContainer = !id.isTest() && result.getStatus() != TestExecutionResult.Status.SUCCESSFUL;
      if (!id.isTest() && !failedContainer) return;
      long begin = started.getOrDefault(id.getUniqueId(), System.nanoTime());
      double secs = (System.nanoTime() - begin) / 1e9;
      tests++;
      cases.append(testcase(id, secs));
      if (result.getStatus() == TestExecutionResult.Status.SUCCESSFUL) {
        cases.append("/>\n");
        return;
      }
      failures++;
      Throwable t = result.getThrowable().orElse(null);
      StringWriter trace = new StringWriter();
      if (t != null) t.printStackTrace(new PrintWriter(trace));
      String message = t == null ? result.getStatus().toString() : String.valueOf(t.getMessage());
      cases.append("><failure message=\"").append(esc(message)).append("\">")
          .append(esc(trace.toString())).append("</failure></testcase>\n");
    }

    private String testcase(TestIdentifier id, double secs) {
      String cls = plan == null ? "" : plan.getParent(id).map(TestIdentifier::getLegacyReportingName).orElse("");
      return String.format("  <testcase classname=\"%s\" name=\"%s\" time=\"%.3f\"", esc(cls), esc(id.getLegacyReportingName()), secs);
    }

    String render(long seconds) {
      return "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n<testsuite name=\""
          + esc(System.getenv().getOrDefault("TEST_TARGET", "tests")) + "\" tests=\"" + tests
          + "\" failures=\"" + failures + "\" skipped=\"" + skipped + "\" time=\"" + seconds + "\">\n"
          + cases + "</testsuite>\n</testsuites>\n";
    }

    private static String esc(String s) {
      if (s == null) return "";
      StringBuilder b = new StringBuilder(s.length());
      for (int i = 0; i < s.length(); i++) {
        char c = s.charAt(i);
        switch (c) {
          case '<' -> b.append("&lt;");
          case '>' -> b.append("&gt;");
          case '&' -> b.append("&amp;");
          case '"' -> b.append("&quot;");
          default -> {
            if (c < 0x20 && c != '\n' && c != '\t' && c != '\r') b.append(' ');
            else b.append(c);
          }
        }
      }
      return b.toString();
    }
  }
}
