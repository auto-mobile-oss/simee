// Which of Android's changes in behavior an app gets, by the version it is built for.
package simee.host

import java.io.File
import org.xmlpull.v1.XmlPullParser

/**
 * The changes in behavior an app built for [target] doesn't get, sorted, as a phone's PlatformCompat hands them to each
 * process it starts. [folder] holds the image's lists, which the sandbox lets be read but not looked for: a change is off for
 * all, on from a version on, or on.
 */
fun disabledChanges(folder: File, target: Int): LongArray {
  val off = ArrayList<Long>()
  // One newer than the system counts as the system's.
  val built = minOf(target, android.os.Build.VERSION.SDK_INT)
  for (list in listOf("framework-platform", "framework-location", "icu4j-platform")) {
    val p = android.util.Xml.newPullParser()
    File(folder, "$list-compat-config.xml").inputStream().use { from ->
      p.setInput(from, null)
      while (p.next() != XmlPullParser.END_DOCUMENT) {
        if (p.eventType != XmlPullParser.START_TAG || p.name != "compat-change") continue
        fun of(name: String) = p.getAttributeValue(null, name)
        val since = of("enableSinceTargetSdk")?.toInt() ?: of("enableAfterTargetSdk")?.let { it.toInt() + 1 }
        if (of("disabled") == "true" || since != null && built < since) off += of("id").toLong()
      }
    }
  }
  return off.toLongArray().apply { sort() }
}
