package java.io;

/**
 * Android's FileDescriptor with its descriptor field under the JDK's name. Robolectric's native
 * library asks for FileDescriptor.fd and aborts without it; prep.py points that lookup here, and the
 * field id it gets fits a real FileDescriptor because the fields are the same in kind and number.
 */
public final class FileDescriptox {
  private boolean append;
  private int fd;
  private long ownerId;
  private Object releaseLock;

  public FileDescriptox() {}
}
