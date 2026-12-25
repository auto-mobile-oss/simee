// What SimeeRunner.java compiles against, not in the dex: ART's own class is used (libcore, Android 15).
package libcore.io;

public interface Os {
  static Os getDefault() {
    throw new UnsupportedOperationException();
  }

  static boolean compareAndSetDefault(Os expect, Os update) {
    throw new UnsupportedOperationException();
  }
}
