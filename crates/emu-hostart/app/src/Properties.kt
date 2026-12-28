// The manifest's <property> elements, which PackageParser passes over.
package simee.host

import android.content.pm.PackageManager
import android.content.res.AssetManager
import android.content.res.Resources
import android.content.res.XmlResourceParser
import android.util.DisplayMetrics
import android.util.TypedValue
import com.android.internal.R
import java.io.File
import org.xmlpull.v1.XmlPullParser

const val ANDROID = "http://schemas.android.com/apk/res/android"

/** An APK's own manifest, with the assets it is read from. */
fun manifest(apk: File): Pair<AssetManager, XmlResourceParser> {
  val assets = AssetManager.Builder().addApkAssets(android.content.res.ApkAssets.loadFromPath(apk.path)).build()
  return assets to assets.openXmlResourceParser(assets.findCookieForPath(apk.path), "AndroidManifest.xml")
}

/** The properties [pkg]'s APK gives itself and its components, as a package manager answers for them. */
class Properties(apk: File, private val pkg: String) {
  /** [of] is the component's class, or null for the application, and [kind] a PackageManager.PropertyLocation. */
  private class Entry(val kind: Int, val of: String?, val property: PackageManager.Property)

  private val entries = read(apk)

  val answers: Map<String, Answer> =
    mapOf(
      "queryProperty" to { a -> android.content.pm.ParceledListSlice(entries.filter { it.kind == a[1] && it.property.name == a[0] }.map { it.property }) },
      "getPropertyAsUser" to { a -> entries.find { a[1] == pkg && it.property.name == a[0] && it.of == a[2] }?.property },
    )

  private fun whole(name: String) = if (name.startsWith(".")) pkg + name else if ('.' in name) name else "$pkg.$name"

  private fun read(apk: File): List<Entry> {
    val (assets, parser) = manifest(apk)
    @Suppress("DEPRECATION") val res = Resources(assets, DisplayMetrics().apply { setToDefaults() }, null)
    val made = ArrayList<Entry>()
    parser.use { p ->
      var kind = 0
      var of: String? = null
      while (true) {
        val event = p.next()
        if (event == XmlPullParser.END_DOCUMENT) return made
        if (event != XmlPullParser.START_TAG) continue
        KINDS[p.name]?.let {
          kind = it
          of = if (p.name == "application") null else p.getAttributeValue(ANDROID, "name")?.let(::whole)
        }
        if (p.name != "property" || kind == 0) continue
        val a = res.obtainAttributes(p, R.styleable.AndroidManifestProperty)
        val name = a.getNonResourceString(R.styleable.AndroidManifestProperty_name)
        val v = a.peekValue(R.styleable.AndroidManifestProperty_resource) ?: a.peekValue(R.styleable.AndroidManifestProperty_value)
        val isId = a.hasValue(R.styleable.AndroidManifestProperty_resource)
        if (name != null && v != null) property(name, v, isId, of)?.let { made += Entry(kind, of, it) }
        a.recycle()
      }
    }
  }

  private fun property(name: String, v: TypedValue, isId: Boolean, of: String?): PackageManager.Property? =
    when {
      isId -> PackageManager.Property(name, v.resourceId, true, pkg, of)
      v.type == TypedValue.TYPE_STRING -> PackageManager.Property(name, v.string.toString(), pkg, of)
      v.type == TypedValue.TYPE_INT_BOOLEAN -> PackageManager.Property(name, v.data != 0, pkg, of)
      v.type == TypedValue.TYPE_FLOAT -> PackageManager.Property(name, v.float, pkg, of)
      v.type in TypedValue.TYPE_FIRST_INT..TypedValue.TYPE_LAST_INT -> PackageManager.Property(name, v.data, false, pkg, of)
      else -> null
    }

  private companion object {
    val KINDS =
      mapOf(
        "application" to PackageManager.TYPE_APPLICATION,
        "activity" to PackageManager.TYPE_ACTIVITY,
        "activity-alias" to PackageManager.TYPE_ACTIVITY,
        "receiver" to PackageManager.TYPE_RECEIVER,
        "service" to PackageManager.TYPE_SERVICE,
        "provider" to PackageManager.TYPE_PROVIDER,
      )
  }
}
