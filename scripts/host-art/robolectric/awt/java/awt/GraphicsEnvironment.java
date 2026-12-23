package java.awt;

import java.awt.image.BufferedImage;

/** Stands in for AWT's GraphicsEnvironment: always headless, and draws only by copying images. */
public class GraphicsEnvironment {
  public static boolean isHeadless() {
    return true;
  }

  public static GraphicsEnvironment getLocalGraphicsEnvironment() {
    return new GraphicsEnvironment();
  }

  public Graphics2D createGraphics(BufferedImage i) {
    return new CopyGraphics(i);
  }
}
