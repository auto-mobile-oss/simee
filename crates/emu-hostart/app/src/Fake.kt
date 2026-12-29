// System services in this process: any AIDL interface asked of one answers defaults, but for the answers given.
package simee.host

import android.content.pm.ParceledListSlice
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.IInterface
import android.os.LocaleList
import android.os.ServiceManager
import java.lang.reflect.Proxy

/** One call a fake answers; the arguments, in order. */
typealias Answer = (Array<out Any?>) -> Any?

/** A system service in this process: any AIDL interface asked of it answers defaults, but for [answers]. */
class Fake(private val answers: Map<String, Answer>) : Binder() {
  private val made = HashMap<String, IInterface>()

  override fun queryLocalInterface(descriptor: String): IInterface? =
    synchronized(made) {
      made.getOrPut(descriptor) {
        val c = try { Class.forName(descriptor) } catch (e: ClassNotFoundException) { return null }
        implement(c, answers)
      }
    }

  fun implement(c: Class<*>, answers: Map<String, Answer>): IInterface =
    Proxy.newProxyInstance(c.classLoader ?: Fake::class.java.classLoader, arrayOf(c)) { self, m, args ->
      val a = args ?: emptyArray<Any?>()
      when {
        m.name == "asBinder" && a.isEmpty() -> this
        m.declaringClass == Any::class.java ->
          when (m.name) {
            "equals" -> self === a[0]
            "hashCode" -> System.identityHashCode(self)
            else -> "Fake ${c.name}"
          }
        m.name in answers -> answers.getValue(m.name)(a)
        else -> {
          StoodIn.add(StoodIn.SERVICE, "${c.name}.${m.name}")
          default(m.returnType)
        }
      }
    } as IInterface

  companion object {
    /** API 36's answer for a service there isn't one of. */
    fun noService(t: Class<*>): Any? {
      val none = Class.forName("android.os.ServiceWithMetadata").getDeclaredConstructor().newInstance()
      return method(t, "serviceWithMetadata", 1).on(null, none)
    }

    fun default(t: Class<*>): Any? =
      when {
        t == Void.TYPE -> null
        t == java.lang.Boolean.TYPE -> false
        t == Integer.TYPE -> 0
        t == java.lang.Long.TYPE -> 0L
        t == java.lang.Float.TYPE -> 0f
        t == java.lang.Double.TYPE -> 0.0
        t == java.lang.Byte.TYPE -> 0.toByte()
        t == List::class.java -> ArrayList<Any?>()
        t == Map::class.java -> HashMap<Any?, Any?>()
        t == ParceledListSlice::class.java -> ParceledListSlice.emptyList<android.os.Parcelable>()
        t == Bundle::class.java -> Bundle()
        t == IBinder::class.java -> Fake(emptyMap())
        t == LocaleList::class.java -> LocaleList.getEmptyLocaleList()
        t.name.endsWith("SafeList") -> method(t, "empty", 0).on(null)
        t.name == "android.os.Service" -> noService(t)
        t.name == "android.view.inputmethod.ImeTracker\$Token" ->
          t.declaredConstructors.first { it.parameterCount == 2 }.apply { isAccessible = true }.newInstance(Binder(), "host")
        t.isArray -> java.lang.reflect.Array.newInstance(t.componentType, 0)
        IInterface::class.java.isAssignableFrom(t) && t.isInterface -> Fake(emptyMap()).let { it.implement(t, emptyMap()) }
        else -> null
      }
  }
}

/** ServiceManager's cache, holding a fake for every name but the ones an app can do without. */
class FakeServices : HashMap<String, IBinder>() {
  /** Set once the app is known: reading its manifest asks services already. */
  var answers: Map<String, Map<String, Answer>> = emptyMap()
    set(value) {
      field = value
      clear()
    }

  /**
   * Content capture is off on a phone whose maker gave it no service to send what is on the screen to, and the
   * framework then finds none. The watchlist only takes notes of the names an app looks up. The rest are a TV's, a tablet
   * maker's and a remote control's, whose managers an Android phone has none of.
   */
  private val absent =
    setOf("content_capture", "network_watchlist", "tv_input", "tv_ad", "tv_interactive_app", "media_quality", "consumer_ir", "persistent_data_block")

  override fun get(key: String): IBinder? = if (key in absent) null else super.get(key) ?: Fake(answers[key].orEmpty()).also { put(key, it) }
}
