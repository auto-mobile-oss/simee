import static org.junit.Assert.assertEquals;

import android.content.Context;
import android.net.Uri;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

/** Step 2: the smallest real Robolectric test. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 30, manifest = Config.NONE)
public class SmokeTest {
  @Test
  public void uri() {
    assertEquals("a.example", Uri.parse("https://a.example/p").getHost());
  }

  @Test
  public void context() {
    Context c = RuntimeEnvironment.getApplication();
    c.getSharedPreferences("p", 0).edit().putInt("n", 7).commit();
    assertEquals(7, c.getSharedPreferences("p", 0).getInt("n", 0));
    assertEquals("org.robolectric.default", c.getPackageName());
  }
}
