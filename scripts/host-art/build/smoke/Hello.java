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
    // libcore's own zone data, java.time's rules and ICU's, each from the time zone files.
    java.util.TimeZone ny = java.util.TimeZone.getTimeZone("America/New_York");
    String zones = ny.getOffset(1766620800000L) / 3600000 + " " + java.time.ZonedDateTime.of(2026, 7, 1, 12, 0, 0, 0, java.time.ZoneId.of("Europe/Paris"))
        + " " + ny.getDisplayName(false, java.util.TimeZone.LONG, java.util.Locale.US);
    System.out.println("time zones " + (zones.equals("-5 2026-07-01T12:00+02:00[Europe/Paris] Eastern Standard Time") ? "ok" : "WRONG: " + zones));
    // A freed large object's memory is handed out again, and must be zero by then
    // (patches/art.large-object-zero.patch).
    int stale = 0;
    for (int i = 0; i < 40; i++) {
      byte[][] big = new byte[20][];
      for (int j = 0; j < big.length; j++) {
        big[j] = new byte[20000 + 4096 * j];
        for (byte b : big[j]) if (b != 0) stale++;
        java.util.Arrays.fill(big[j], (byte) 0xff);
      }
      big = null;
      System.gc();
    }
    System.out.println("large arrays " + (stale == 0 ? "ok" : "WRONG: " + stale + " bytes not zero"));
    // The security providers: conscrypt's native code for the digest and the random numbers,
    // Bouncy Castle for the key store Android defaults to.
    String sha = String.format("%064x", new java.math.BigInteger(1, java.security.MessageDigest.getInstance("SHA-256").digest(text)));
    java.security.KeyStore keys = java.security.KeyStore.getInstance(java.security.KeyStore.getDefaultType());
    keys.load(null);
    boolean random = !java.util.UUID.randomUUID().equals(java.util.UUID.randomUUID());
    java.nio.file.Files.delete(java.nio.file.Files.createTempDirectory("smoke"));
    System.out.println("security " + (sha.equals("c41293fa608bc1dd0134c73bbb4c97aaf2ef43b3c4ad582fd33423b646f6617f") && random && keys.size() == 0 ? "ok" : "WRONG: " + sha + " " + random));
    // A timed wait is a futex with a timeout, which macOS has under another name (shims/darwin).
    Object lock = new Object();
    t0 = System.nanoTime();
    synchronized (lock) { lock.wait(300); }
    long ms = (System.nanoTime() - t0) / 1000000;
    System.out.println("wait " + (ms >= 299 ? "ok" : "WRONG: 300 ms took " + ms));
  }
}
