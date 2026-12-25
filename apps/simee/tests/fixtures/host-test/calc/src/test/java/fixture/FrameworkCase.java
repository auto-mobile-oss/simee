package fixture;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;

import android.graphics.Bitmap;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Parcel;
import android.view.MotionEvent;
import org.junit.Test;

/** Host ART only, with `framework: true`: tests that touch android.* (a JVM has only stubs of it). */
public class FrameworkCase {
  @Test
  public void parsesAUri() {
    assertEquals("c", Uri.parse("https://example.com/a?b=c").getQueryParameter("b"));
  }

  @Test
  public void bundlesRoundTripThroughAParcel() {
    Bundle b = new Bundle();
    b.putString("k", "v");
    Parcel p = Parcel.obtain();
    p.writeBundle(b);
    p.setDataPosition(0);
    Bundle back = p.readBundle(getClass().getClassLoader());
    p.recycle();
    assertEquals("v", back.getString("k"));
  }

  @Test
  public void drawsAPixel() {
    Bitmap bm = Bitmap.createBitmap(4, 4, Bitmap.Config.ARGB_8888);
    bm.setPixel(1, 1, 0xff00ff00);
    assertEquals(0xff00ff00, bm.getPixel(1, 1));
  }

  /** The image's properties, there before layoutlib works out the ABI lists (#4720). */
  @Test
  public void knowsWhichAndroidItIs() {
    assertEquals(35, Build.VERSION.SDK_INT);
    assertArrayEquals(new String[] {"x86_64"}, Build.SUPPORTED_64_BIT_ABIS);
  }

  @Test
  public void readsAMotionEventsNumbers() {
    MotionEvent e = MotionEvent.obtain(10, 20, MotionEvent.ACTION_MOVE, 3.5f, 4.5f, 0);
    assertEquals(MotionEvent.ACTION_MOVE, e.getAction());
    assertEquals(3.5f, e.getX(), 0f);
    assertEquals(4.5f, e.getY(), 0f);
    assertEquals(20, e.getEventTime());
    e.recycle();
  }

  /** A property read through a handle, whose natives are other ones than a read by name. */
  @Test
  public void readsAPropertyThroughItsHandle() throws Exception {
    Class<?> props = Class.forName("android.os.SystemProperties");
    Object handle = props.getMethod("find", String.class).invoke(null, "ro.build.version.sdk");
    assertEquals(35, handle.getClass().getMethod("getInt", int.class).invoke(handle, 0));
  }
}
