// What this process answered with nothing behind it: the risk of running an app with no system is that it is told
// something worked when nothing happened, so each of these is said, once, by the step that first did it.
package simee.host

import org.json.JSONArray
import org.json.JSONObject

object StoodIn {
  /** A system service's call that got its type's default. */
  const val SERVICE = "service"

  /** A native function that did nothing. */
  const val NATIVE = "native"

  /** Something beyond the app that a phone has and this process doesn't: another app, a dialog, the network. */
  const val OUTSIDE = "outside"

  private val seen = HashSet<String>()
  private var fresh = JSONArray()

  /**
   * For a strict run: the ones that may be used (`kind name`; a name that ends in a colon is any that starts so). Any
   * other ends the run, through [end].
   */
  private var allowed: Set<String>? = null
  private lateinit var end: (JSONObject) -> Unit

  @Synchronized
  fun strict(allowed: Set<String>, end: (JSONObject) -> Unit) {
    this.allowed = allowed
    this.end = end
    for (i in 0 until fresh.length()) refuse(fresh.getJSONObject(i))
  }

  val isStrict get() = allowed != null

  private fun refuse(one: JSONObject) {
    val allowed = allowed ?: return
    val name = "${one.getString("kind")} ${one.getString("name")}"
    if (name !in allowed && "${name.substringBefore(": ")}:" !in allowed) end(one)
  }

  @Synchronized
  fun add(kind: String, name: String, from: String? = caller()) {
    if (!seen.add("$kind $name")) return
    val one = JSONObject().put("kind", kind).put("name", name).put("from", from)
    fresh.put(one)
    refuse(one)
  }

  /** The stubbed natives called since the last look. A stub only counts, so who called one isn't known. */
  fun natives() = Natives.called().forEach { add(NATIVE, it, null) }

  /** Those not taken yet. */
  @Synchronized
  fun take(): JSONArray {
    natives()
    return fresh.also { fresh = JSONArray() }
  }

  /** The app's innermost line in the call being answered; none when the framework or this program made it. */
  private fun caller(): String? {
    var left = false
    for (f in Throwable().stackTrace) {
      val name = f.className
      if (name.startsWith("simee.host.")) {
        if (left) return null else continue
      }
      if ("\$Proxy" in name || !left && name.startsWith("kotlin.")) continue
      left = true
      // The boot class path has the framework and the runtime; what it lacks is the app's.
      try {
        Class.forName(name, false, null)
      } catch (e: ClassNotFoundException) {
        return if (name == "SimeeRunner") null else f.toString()
      }
    }
    return null
  }
}
