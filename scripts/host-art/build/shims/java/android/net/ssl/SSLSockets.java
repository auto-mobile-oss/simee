package android.net.ssl;
/** Compile-only stand-in for conscrypt's class; removed from the output. */
public final class SSLSockets {
    private SSLSockets() {}
    public static boolean isSupportedSocket(javax.net.ssl.SSLSocket s) { throw new UnsupportedOperationException(); }
    public static void setUseSessionTickets(javax.net.ssl.SSLSocket s, boolean b) { throw new UnsupportedOperationException(); }
    public static byte[] exportKeyingMaterial(javax.net.ssl.SSLSocket s, String l, byte[] c, int n) throws javax.net.ssl.SSLException { throw new UnsupportedOperationException(); }
}
