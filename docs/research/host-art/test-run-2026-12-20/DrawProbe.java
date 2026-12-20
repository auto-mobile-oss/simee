import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.util.Arrays;
import java.util.zip.CRC32;
import java.util.zip.Deflater;
import java.util.zip.DeflaterOutputStream;

/**
 * CPU drawing probe: a Settings-like list (a title and 12 rows of icon-sized rounded shape,
 * title and subtitle) drawn into a 1080x2400 bitmap with the framework's Canvas and Paint
 * (CPU Skia), scrolled a few pixels a frame. One process; no vsync, compositor or GPU.
 *
 * usage: DrawProbe <mode: canvas|views> <out dir> [frames=300] [warmup=100] [step px=7]
 */
public class DrawProbe {
  static final int W = 1080, H = 2400, ROWS = 12, ROW_H = 200, TITLE_H = 260;
  static final String[] NAMES = {"Network and internet", "Connected devices", "Apps", "Notifications",
      "Battery", "Storage", "Sound and vibration", "Display", "Wallpaper and style", "Accessibility",
      "Privacy", "Location"};
  static final String[] SUBS = {"Mobile, Wi-Fi, hotspot", "Bluetooth, pairing", "Assistant, recent apps",
      "Notification history, conversations", "100%", "42% used - 33 GB free", "Volume, haptics, Do Not Disturb",
      "Dark theme, font size", "Colors, themes, icon shape", "Display size, text, interaction",
      "Permissions, account activity", "On - 3 apps have access"};

  interface Scene {
    // returns {layoutNs, drawNs}
    long[] frame(Canvas c, int offset);
  }

  /** Canvas and Paint straight: no views. */
  static Scene canvasScene() {
    Paint bg = new Paint();
    bg.setColor(Color.WHITE);
    Paint title = new Paint(Paint.ANTI_ALIAS_FLAG);
    title.setColor(0xFF202124);
    title.setTextSize(88);
    Paint name = new Paint(Paint.ANTI_ALIAS_FLAG);
    name.setColor(0xFF202124);
    name.setTextSize(48);
    Paint sub = new Paint(Paint.ANTI_ALIAS_FLAG);
    sub.setColor(0xFF5F6368);
    sub.setTextSize(38);
    Paint icon = new Paint(Paint.ANTI_ALIAS_FLAG);
    RectF r = new RectF();
    return (c, off) -> {
      long t0 = System.nanoTime();
      c.drawColor(Color.WHITE);
      c.drawText("Settings", 60, 170 - off, title);
      for (int i = 0; i < ROWS; i++) {
        int top = TITLE_H + i * ROW_H - off;
        if (top > H || top + ROW_H < 0) continue;
        icon.setColor(Color.rgb(48 + i * 8, 96 + i * 6, 192 - i * 4));
        r.set(60, top + 40, 60 + 120, top + 40 + 120);
        c.drawRoundRect(r, 36, 36, icon);
        c.drawText(NAMES[i], 230, top + 90, name);
        c.drawText(SUBS[i], 230, top + 145, sub);
      }
      return new long[] {0, System.nanoTime() - t0};
    };
  }

  public static void main(String[] a) throws Exception {
    String mode = a[0];
    File out = new File(a[1]);
    out.mkdirs();
    int frames = a.length > 2 ? Integer.parseInt(a[2]) : 300;
    int warm = a.length > 3 ? Integer.parseInt(a[3]) : 100;
    int step = a.length > 4 ? Integer.parseInt(a[4]) : 7;
    Bitmap bmp = Bitmap.createBitmap(W, H, Bitmap.Config.ARGB_8888);
    Canvas canvas = new Canvas(bmp);
    Scene scene = mode.equals("views") ? ViewScene.make(W, H) : canvasScene();
    long[] layout = new long[frames], draw = new long[frames], total = new long[frames];
    // The list is 2660 px tall in a 2400 px bitmap: 260 px of scroll. The offset bounces over
    // it, so every frame is a full screen of content (scrolling past the end would draw less).
    final int range = TITLE_H + ROWS * ROW_H - H;
    for (int f = 0; f < warm + frames; f++) {
      int pos = (f * step) % (2 * range);
      int off = pos <= range ? pos : 2 * range - pos;
      long t0 = System.nanoTime();
      long[] r = scene.frame(canvas, off);
      long t1 = System.nanoTime();
      if (f == warm) savePng(bmp, new File(out, mode + "-frame0.png"));
      if (f >= warm) {
        layout[f - warm] = r[0];
        draw[f - warm] = r[1];
        total[f - warm] = t1 - t0;
      }
    }
    savePng(bmp, new File(out, mode + "-frame-last.png"));
    String relayoutJson = "";
    if (ViewScene.relayout != null) {
      // What a frame costs when the tree changes: every view measured and laid out again.
      long[] rl = new long[frames];
      for (int f = 0; f < warm + frames; f++) {
        long t0 = System.nanoTime();
        ViewScene.relayout.run();
        if (f >= warm) rl[f - warm] = System.nanoTime() - t0;
      }
      StringBuilder rj = new StringBuilder(",");
      stats(rj, "full_measure_and_layout_ms", rl);
      relayoutJson = rj.toString();
    }
    StringBuilder j = new StringBuilder("{");
    j.append("\"mode\":\"").append(mode).append("\",\"bitmap\":\"").append(W).append("x").append(H)
        .append("\",\"warmup_frames\":").append(warm).append(",\"frames\":").append(frames)
        .append(",\"step_px\":").append(step).append(",");
    stats(j, "frame_ms", total);
    j.append(",");
    stats(j, "layout_ms", layout);
    j.append(",");
    stats(j, "draw_ms", draw);
    j.append(relayoutJson);
    j.append(",\"fit_16_7ms\":").append(count(total, 16.7e6)).append(",\"fit_8_3ms\":").append(count(total, 8.3e6))
        .append("}");
    System.out.println("RESULT " + j);
    try (FileOutputStream resultFile = new FileOutputStream(new File(out, mode + "-result.json"))) {
      resultFile.write(j.toString().getBytes());
    }
  }

  static int count(long[] ns, double limit) {
    int n = 0;
    for (long v : ns) if (v <= limit) n++;
    return n;
  }

  static void stats(StringBuilder j, String key, long[] ns) {
    long[] s = ns.clone();
    Arrays.sort(s);
    j.append(String.format("\"%s\":{\"median\":%.3f,\"p95\":%.3f,\"worst\":%.3f,\"min\":%.3f}", key,
        s[s.length / 2] / 1e6, s[(int) Math.ceil(s.length * 0.95) - 1] / 1e6, s[s.length - 1] / 1e6, s[0] / 1e6));
  }

  /** PNG by hand (java.util.zip), so the result doesn't depend on the framework's encoder. */
  static void savePng(Bitmap b, File f) throws Exception {
    int[] px = new int[W * H];
    b.getPixels(px, 0, W, 0, 0, W, H);
    byte[] raw = new byte[H * (1 + W * 3)];
    int p = 0;
    for (int y = 0; y < H; y++) {
      raw[p++] = 0;
      for (int x = 0; x < W; x++) {
        int v = px[y * W + x];
        raw[p++] = (byte) (v >> 16);
        raw[p++] = (byte) (v >> 8);
        raw[p++] = (byte) v;
      }
    }
    java.io.ByteArrayOutputStream z = new java.io.ByteArrayOutputStream();
    try (DeflaterOutputStream d = new DeflaterOutputStream(z, new Deflater(6))) {
      d.write(raw);
    }
    try (DataOutputStream o = new DataOutputStream(new FileOutputStream(f))) {
      o.write(new byte[] {(byte) 0x89, 'P', 'N', 'G', 13, 10, 26, 10});
      byte[] ihdr = new byte[13];
      java.nio.ByteBuffer.wrap(ihdr).putInt(W).putInt(H).put((byte) 8).put((byte) 2).put((byte) 0).put((byte) 0).put((byte) 0);
      chunk(o, "IHDR", ihdr);
      chunk(o, "IDAT", z.toByteArray());
      chunk(o, "IEND", new byte[0]);
    }
  }

  static void chunk(DataOutputStream o, String type, byte[] data) throws Exception {
    o.writeInt(data.length);
    byte[] t = type.getBytes("US-ASCII");
    o.write(t);
    o.write(data);
    CRC32 c = new CRC32();
    c.update(t);
    c.update(data);
    o.writeInt((int) c.getValue());
  }
}
