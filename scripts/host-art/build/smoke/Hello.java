public class Hello {
  int field;

  int method() {
    return field;
  }

  static int recurse(int n) {
    return recurse(n + 1) + 1;
  }

  static long cpu() throws Exception {
    return (Long) Class.forName("dalvik.system.VMDebug").getMethod("threadCpuTimeNanos").invoke(null);
  }

  public static void main(String[] a) throws Exception {
    if (a.length > 0 && a[0].equals("dump")) {  // SIGQUIT to itself: ART writes every thread's stack
      Class<?> os = Class.forName("android.system.Os");
      os.getMethod("kill", int.class, int.class).invoke(null, os.getMethod("getpid").invoke(null), 3);
      Thread.sleep(1000);
      return;
    }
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
    // Apache XML: an identity transform, whose output needs the serializer's property files, and XPath.
    java.io.StringWriter xml = new java.io.StringWriter();
    org.w3c.dom.Document doc = javax.xml.parsers.DocumentBuilderFactory.newInstance().newDocumentBuilder()
        .parse(new java.io.ByteArrayInputStream("<a><b c='1'>x &amp; y</b></a>".getBytes("UTF-8")));
    javax.xml.transform.TransformerFactory.newInstance().newTransformer().transform(
        new javax.xml.transform.dom.DOMSource(doc), new javax.xml.transform.stream.StreamResult(xml));
    String c = javax.xml.xpath.XPathFactory.newInstance().newXPath().evaluate("/a/b/@c", doc);
    System.out.println("xml " + (xml.toString().endsWith("<a><b c=\"1\">x &amp; y</b></a>") && c.equals("1") ? "ok" : "WRONG: " + xml + " " + c));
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
    // Flags and errno values go to the C library as numbers, which macOS has its own of (java.py).
    java.nio.file.Path file = java.nio.file.Files.createTempDirectory("smoke").resolve("new");
    java.nio.file.Files.newByteChannel(file, java.nio.file.StandardOpenOption.CREATE_NEW, java.nio.file.StandardOpenOption.WRITE).close();
    java.nio.file.Files.delete(file);
    java.nio.file.Files.delete(file.getParent());
    String read = "";
    try (java.net.ServerSocket server = new java.net.ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"));
        java.net.Socket client = new java.net.Socket("127.0.0.1", server.getLocalPort());
        java.net.Socket peer = server.accept()) {
      peer.getOutputStream().write(7);
      client.setSoTimeout(100);
      read += client.getInputStream().read();
      client.getInputStream().read();
    } catch (java.net.SocketTimeoutException e) {
      read += " then a timeout";
    }
    System.out.println("files and sockets " + (read.equals("7 then a timeout") ? "ok" : "WRONG: " + read));
    // nterp finds null references and the end of the stack by faulting on them.
    String faults = "";
    try {
      faults += ((Hello) null).field;
    } catch (NullPointerException e) {
      faults += "null field ";
    }
    try {
      faults += ((Hello) null).method();
    } catch (NullPointerException e) {
      faults += "null call ";
    }
    try {
      faults += recurse(0);
    } catch (StackOverflowError e) {
      faults += "stack";
    }
    System.out.println("faults " + (faults.equals("null field null call stack") ? "ok" : "WRONG: " + faults));
    // A method handle's receiver is a reference in the callee's frame too.
    java.lang.invoke.MethodHandle hash = java.lang.invoke.MethodHandles.lookup().findVirtual(Object.class, "hashCode", java.lang.invoke.MethodType.methodType(int.class));
    int code = 0;
    try {
      code = (int) hash.invokeExact((Object) "abc");
    } catch (Throwable t) {
      System.out.println(t);
    }
    System.out.println("method handles " + (code == "abc".hashCode() ? "ok" : "WRONG: " + code));
    // A thread's CPU time grows with work and not with sleep.
    long c0 = cpu();
    t0 = System.nanoTime();
    long x = 1;
    while (System.nanoTime() - t0 < 50_000_000) x = x * 31 + t0;
    long c1 = cpu();
    Thread.sleep(200);
    long c2 = cpu();
    System.out.println("cpu time " + (c1 > c0 && c2 - c1 < 100_000_000 && x != 0 ? "ok" : "WRONG: " + (c1 - c0) + " ns busy, " + (c2 - c1) + " asleep"));
    // A timed wait is a futex with a timeout, which macOS has under another name (shims/darwin).
    Object lock = new Object();
    t0 = System.nanoTime();
    synchronized (lock) { lock.wait(300); }
    long ms = (System.nanoTime() - t0) / 1000000;
    System.out.println("wait " + (ms >= 299 ? "ok" : "WRONG: 300 ms took " + ms));
  }
}
