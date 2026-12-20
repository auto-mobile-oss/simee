package dev.simee.hostart;

/** The runner's own log: one line per event on stderr, with the milliseconds since process start. */
final class Log {
  static final long START = System.nanoTime();

  private Log() {}

  static void i(String msg) {
    System.err.println(String.format("[%6.0f ms] host-art: %s", (System.nanoTime() - START) / 1e6, msg));
  }

  static void e(String msg, Throwable t) {
    i(msg + ": " + t);
    t.printStackTrace();
  }
}
