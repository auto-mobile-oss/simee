package android.system.virtualmachine;

/**
 * A stand-in for the framework class of the same name, which lives in the com.android.virt APEX's
 * framework-virtualization.jar: the system image the framework is read from has no such APEX in
 * its system partition, and SystemServiceRegistry's static initializer calls this class
 * unconditionally, so without it every app fails there. It registers no service wrappers: no app
 * on host ART has a virtual machine manager.
 */
public final class VirtualizationFrameworkInitializer {
  private VirtualizationFrameworkInitializer() {}

  public static void registerServiceWrappers() {}
}
