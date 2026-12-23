package sun.awt;

import java.awt.color.ICC_Profile;

/** Stands in for AWT's AWTAccessor, of which only the profile hook is called. */
public final class AWTAccessor {
  public interface ICC_ProfileAccessor {
    sun.java2d.cmm.Profile cmmProfile(ICC_Profile profile);
  }

  public static void setICC_ProfileAccessor(ICC_ProfileAccessor a) {}
}
