public class Hello {
  public static void main(String[] a) throws Exception {
    long t0 = System.nanoTime();
    java.util.Map<String,Integer> m = new java.util.HashMap<>();
    for (int i = 0; i < 100000; i++) m.merge("k" + (i % 100), 1, Integer::sum);
    System.out.println("hello from simee-built host ART " + System.getProperty("java.vm.version") + " " + m.size() + " " + (System.nanoTime()-t0)/1000000 + " ms");
    System.out.println(String.format(java.util.Locale.FRANCE, "%,.2f", 1234567.891));
    // Deflater's native takes eleven arguments, so three go on the stack, where Apple's arm64
    // calling convention differs from every other (patches/art.darwin-stack-args.patch).
    byte[] text = "packed, packed, packed on the stack".getBytes("UTF-8"), packed = new byte[200], back = new byte[text.length];
    java.util.zip.Deflater d = new java.util.zip.Deflater();
    d.setInput(text);
    d.finish();
    int n = d.deflate(packed, 7, 150);
    java.util.zip.Inflater in = new java.util.zip.Inflater();
    in.setInput(packed, 7, n);
    int got = in.inflate(back);
    System.out.println("deflate " + (java.util.Arrays.equals(text, back) ? "round trip ok" : "WRONG: " + n + " bytes, " + got + " back"));
    // A timed wait is a futex with a timeout, which macOS has under another name (shims/darwin).
    Object lock = new Object();
    t0 = System.nanoTime();
    synchronized (lock) { lock.wait(300); }
    long ms = (System.nanoTime() - t0) / 1000000;
    System.out.println("wait " + (ms >= 299 ? "ok" : "WRONG: 300 ms took " + ms));
  }
}
