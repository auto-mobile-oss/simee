package java.awt;

import java.awt.image.BufferedImage;

/** A Graphics2D that only copies images, by nearest pixel: what Robolectric's ImageUtil draws. */
class CopyGraphics extends Graphics2D {
  private final BufferedImage to;

  CopyGraphics(BufferedImage to) {
    this.to = to;
  }

  private static int w(Image i) {
    return ((BufferedImage) i).getWidth();
  }

  private static int h(Image i) {
    return ((BufferedImage) i).getHeight();
  }

  private boolean copy(Image i, int dx1, int dy1, int dx2, int dy2, int sx1, int sy1, int sx2, int sy2) {
    BufferedImage from = (BufferedImage) i;
    for (int y = Math.max(dy1, 0); y < Math.min(dy2, to.getHeight()); y++) {
      for (int x = Math.max(dx1, 0); x < Math.min(dx2, to.getWidth()); x++) {
        int s = from.getRGB(sx1 + (int) ((long) (x - dx1) * (sx2 - sx1) / (dx2 - dx1)), sy1 + (int) ((long) (y - dy1) * (sy2 - sy1) / (dy2 - dy1)));
        int a = s >>> 24;
        if (a == 0) continue;
        if (a < 255) {
          int d = to.getRGB(x, y), da = (d >>> 24) * (255 - a) / 255, oa = a + da, p = oa << 24;
          for (int k = 0; k <= 16; k += 8) p |= (((s >> k & 255) * a + (d >> k & 255) * da) / oa) << k;
          s = p;
        }
        to.setRGB(x, y, s);
      }
    }
    return true;
  }

  @Override
  public java.awt.Graphics create() {
    throw new UnsupportedOperationException("create");
  }

  @Override
  public void translate(int a0, int a1) {
    throw new UnsupportedOperationException("translate");
  }

  @Override
  public java.awt.Color getColor() {
    throw new UnsupportedOperationException("getColor");
  }

  @Override
  public void setColor(java.awt.Color a0) {
    throw new UnsupportedOperationException("setColor");
  }

  @Override
  public void setPaintMode() {
    throw new UnsupportedOperationException("setPaintMode");
  }

  @Override
  public void setXORMode(java.awt.Color a0) {
    throw new UnsupportedOperationException("setXORMode");
  }

  @Override
  public java.awt.Font getFont() {
    throw new UnsupportedOperationException("getFont");
  }

  @Override
  public void setFont(java.awt.Font a0) {
    throw new UnsupportedOperationException("setFont");
  }

  @Override
  public java.awt.FontMetrics getFontMetrics(java.awt.Font a0) {
    throw new UnsupportedOperationException("getFontMetrics");
  }

  @Override
  public java.awt.Rectangle getClipBounds() {
    throw new UnsupportedOperationException("getClipBounds");
  }

  @Override
  public void clipRect(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("clipRect");
  }

  @Override
  public void setClip(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("setClip");
  }

  @Override
  public java.awt.Shape getClip() {
    throw new UnsupportedOperationException("getClip");
  }

  @Override
  public void setClip(java.awt.Shape a0) {
    throw new UnsupportedOperationException("setClip");
  }

  @Override
  public void copyArea(int a0, int a1, int a2, int a3, int a4, int a5) {
    throw new UnsupportedOperationException("copyArea");
  }

  @Override
  public void drawLine(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("drawLine");
  }

  @Override
  public void fillRect(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("fillRect");
  }

  @Override
  public void clearRect(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("clearRect");
  }

  @Override
  public void drawRoundRect(int a0, int a1, int a2, int a3, int a4, int a5) {
    throw new UnsupportedOperationException("drawRoundRect");
  }

  @Override
  public void fillRoundRect(int a0, int a1, int a2, int a3, int a4, int a5) {
    throw new UnsupportedOperationException("fillRoundRect");
  }

  @Override
  public void drawOval(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("drawOval");
  }

  @Override
  public void fillOval(int a0, int a1, int a2, int a3) {
    throw new UnsupportedOperationException("fillOval");
  }

  @Override
  public void drawArc(int a0, int a1, int a2, int a3, int a4, int a5) {
    throw new UnsupportedOperationException("drawArc");
  }

  @Override
  public void fillArc(int a0, int a1, int a2, int a3, int a4, int a5) {
    throw new UnsupportedOperationException("fillArc");
  }

  @Override
  public void drawPolyline(int[] a0, int[] a1, int a2) {
    throw new UnsupportedOperationException("drawPolyline");
  }

  @Override
  public void drawPolygon(int[] a0, int[] a1, int a2) {
    throw new UnsupportedOperationException("drawPolygon");
  }

  @Override
  public void fillPolygon(int[] a0, int[] a1, int a2) {
    throw new UnsupportedOperationException("fillPolygon");
  }

  @Override
  public void drawString(java.lang.String a0, int a1, int a2) {
    throw new UnsupportedOperationException("drawString");
  }

  @Override
  public void drawString(java.text.AttributedCharacterIterator a0, int a1, int a2) {
    throw new UnsupportedOperationException("drawString");
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, java.awt.image.ImageObserver a3) {
    return copy(a0, a1, a2, a1 + w(a0), a2 + h(a0), 0, 0, w(a0), h(a0));
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, int a3, int a4, java.awt.image.ImageObserver a5) {
    return copy(a0, a1, a2, a1 + a3, a2 + a4, 0, 0, w(a0), h(a0));
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, java.awt.Color a3, java.awt.image.ImageObserver a4) {
    throw new UnsupportedOperationException("drawImage");
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, int a3, int a4, java.awt.Color a5, java.awt.image.ImageObserver a6) {
    throw new UnsupportedOperationException("drawImage");
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, int a3, int a4, int a5, int a6, int a7, int a8, java.awt.image.ImageObserver a9) {
    return copy(a0, a1, a2, a3, a4, a5, a6, a7, a8);
  }

  @Override
  public boolean drawImage(java.awt.Image a0, int a1, int a2, int a3, int a4, int a5, int a6, int a7, int a8, java.awt.Color a9, java.awt.image.ImageObserver a10) {
    throw new UnsupportedOperationException("drawImage");
  }

  @Override
  public void dispose() {}

  @Override
  public void draw(java.awt.Shape a0) {
    throw new UnsupportedOperationException("draw");
  }

  @Override
  public boolean drawImage(java.awt.Image a0, java.awt.geom.AffineTransform a1, java.awt.image.ImageObserver a2) {
    throw new UnsupportedOperationException("drawImage");
  }

  @Override
  public void drawImage(java.awt.image.BufferedImage a0, java.awt.image.BufferedImageOp a1, int a2, int a3) {
    throw new UnsupportedOperationException("drawImage");
  }

  @Override
  public void drawRenderedImage(java.awt.image.RenderedImage a0, java.awt.geom.AffineTransform a1) {
    throw new UnsupportedOperationException("drawRenderedImage");
  }

  @Override
  public void drawRenderableImage(java.awt.image.renderable.RenderableImage a0, java.awt.geom.AffineTransform a1) {
    throw new UnsupportedOperationException("drawRenderableImage");
  }

  @Override
  public void drawString(java.lang.String a0, float a1, float a2) {
    throw new UnsupportedOperationException("drawString");
  }

  @Override
  public void drawString(java.text.AttributedCharacterIterator a0, float a1, float a2) {
    throw new UnsupportedOperationException("drawString");
  }

  @Override
  public void drawGlyphVector(java.awt.font.GlyphVector a0, float a1, float a2) {
    throw new UnsupportedOperationException("drawGlyphVector");
  }

  @Override
  public void fill(java.awt.Shape a0) {
    throw new UnsupportedOperationException("fill");
  }

  @Override
  public boolean hit(java.awt.Rectangle a0, java.awt.Shape a1, boolean a2) {
    throw new UnsupportedOperationException("hit");
  }

  @Override
  public java.awt.GraphicsConfiguration getDeviceConfiguration() {
    throw new UnsupportedOperationException("getDeviceConfiguration");
  }

  @Override
  public void setComposite(java.awt.Composite a0) {}

  @Override
  public void setPaint(java.awt.Paint a0) {
    throw new UnsupportedOperationException("setPaint");
  }

  @Override
  public void setStroke(java.awt.Stroke a0) {
    throw new UnsupportedOperationException("setStroke");
  }

  @Override
  public void setRenderingHint(java.awt.RenderingHints.Key a0, java.lang.Object a1) {}

  @Override
  public java.lang.Object getRenderingHint(java.awt.RenderingHints.Key a0) {
    throw new UnsupportedOperationException("getRenderingHint");
  }

  @Override
  public void setRenderingHints(java.util.Map a0) {}

  @Override
  public void addRenderingHints(java.util.Map a0) {}

  @Override
  public java.awt.RenderingHints getRenderingHints() {
    throw new UnsupportedOperationException("getRenderingHints");
  }

  @Override
  public void translate(double a0, double a1) {
    throw new UnsupportedOperationException("translate");
  }

  @Override
  public void rotate(double a0) {
    throw new UnsupportedOperationException("rotate");
  }

  @Override
  public void rotate(double a0, double a1, double a2) {
    throw new UnsupportedOperationException("rotate");
  }

  @Override
  public void scale(double a0, double a1) {
    throw new UnsupportedOperationException("scale");
  }

  @Override
  public void shear(double a0, double a1) {
    throw new UnsupportedOperationException("shear");
  }

  @Override
  public void transform(java.awt.geom.AffineTransform a0) {
    throw new UnsupportedOperationException("transform");
  }

  @Override
  public void setTransform(java.awt.geom.AffineTransform a0) {
    throw new UnsupportedOperationException("setTransform");
  }

  @Override
  public java.awt.geom.AffineTransform getTransform() {
    throw new UnsupportedOperationException("getTransform");
  }

  @Override
  public java.awt.Paint getPaint() {
    throw new UnsupportedOperationException("getPaint");
  }

  @Override
  public java.awt.Composite getComposite() {
    throw new UnsupportedOperationException("getComposite");
  }

  @Override
  public void setBackground(java.awt.Color a0) {
    throw new UnsupportedOperationException("setBackground");
  }

  @Override
  public java.awt.Color getBackground() {
    throw new UnsupportedOperationException("getBackground");
  }

  @Override
  public java.awt.Stroke getStroke() {
    throw new UnsupportedOperationException("getStroke");
  }

  @Override
  public void clip(java.awt.Shape a0) {
    throw new UnsupportedOperationException("clip");
  }

  @Override
  public java.awt.font.FontRenderContext getFontRenderContext() {
    throw new UnsupportedOperationException("getFontRenderContext");
  }
}
