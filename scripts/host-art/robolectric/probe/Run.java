import org.junit.runner.Description;
import org.junit.runner.JUnitCore;
import org.junit.runner.notification.Failure;
import org.junit.runner.notification.RunListener;

/** Runs classes on the JVM or on ART: a line as each test ends, then each failure's innermost cause. */
public class Run {
  public static void main(String[] names) throws Exception {
    Class<?>[] c = new Class<?>[names.length];
    for (int i = 0; i < c.length; i++) c[i] = Class.forName(names[i], false, Run.class.getClassLoader());
    JUnitCore core = new JUnitCore();
    int[] n = new int[2];
    core.addListener(
        new RunListener() {
          @Override
          public void testFinished(Description d) {
            n[0]++;
            System.out.println("\nFINISHED " + d);
          }

          @Override
          public void testFailure(Failure f) {
            n[1]++;
            Throwable t = f.getException();
            while (t.getCause() != null) t = t.getCause();
            System.out.println("\nFAILED " + f.getDescription() + "\n  " + t);
            int k = 0;
            for (StackTraceElement e : t.getStackTrace()) {
              if (!e.getClassName().startsWith("java.lang.invoke.") && k++ < 14) System.out.println("    at " + e);
            }
          }
        });
    core.run(c);
    System.out.println("RAN " + n[0] + " failed " + n[1]);
    System.exit(0);
  }
}
