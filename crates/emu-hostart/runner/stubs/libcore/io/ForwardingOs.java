// What SimeeRunner.java compiles against, not in the dex: ART's own class is used (libcore, Android 15).
package libcore.io;

import android.system.GaiException;
import android.system.StructAddrinfo;
import java.net.InetAddress;

public class ForwardingOs implements Os {
  protected ForwardingOs(Os os) {}

  public InetAddress[] android_getaddrinfo(String node, StructAddrinfo hints, int netId) throws GaiException {
    throw new UnsupportedOperationException();
  }
}
