package fixture;

import java.io.File;
import java.nio.file.Files;
import org.junit.Test;

/** Host ART only: tests that end their own process with a signal, which must read as a crash. */
public class CrashCase {
  /** SIGABRT, as the runtime's own abort path raises it. */
  @Test
  public void aborts() throws Exception {
    signal("ABRT");
  }

  /** SIGKILL: no handler can answer it. */
  @Test
  public void killed() throws Exception {
    signal("KILL");
  }

  private static void signal(String name) throws Exception {
    // /proc/self/stat's first field is this process's pid.
    String pid = new String(Files.readAllBytes(new File("/proc/self/stat").toPath())).split(" ")[0];
    new ProcessBuilder("kill", "-" + name, pid).inheritIO().start().waitFor();
    Thread.sleep(10_000);
  }
}
