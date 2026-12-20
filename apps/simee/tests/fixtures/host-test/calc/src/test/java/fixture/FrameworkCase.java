package fixture;

import static org.junit.Assert.assertEquals;

import android.graphics.Bitmap;
import android.net.Uri;
import android.os.Bundle;
import android.os.Parcel;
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
}
