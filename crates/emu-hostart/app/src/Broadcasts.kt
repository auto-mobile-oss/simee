// The app's own broadcasts.
package simee.host

import android.app.IApplicationThread
import android.content.ComponentName
import android.content.IIntentReceiver
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ActivityInfo
import android.content.res.CompatibilityInfo
import android.os.BatteryManager
import android.os.Bundle

/**
 * What the app broadcasts, to its own receivers, as an ActivityManager hands it out: an ordered one to one receiver
 * after the other, each with the result of the one before, and the last result to the sender. [state] is the state a
 * delivery says the process is in.
 */
class Broadcasts(private val app: App, private val permissions: Permissions, private val state: Int, private val process: () -> IApplicationThread) {
  /** One the app registered; [permission] is what a sender has to hold. */
  private class Listener(val receiver: IIntentReceiver, val filter: IntentFilter, val permission: String?)

  /** Where one goes: a registered receiver or one in the manifest. */
  private class Target(val priority: Int, val open: Listener?, val named: ActivityInfo?)

  private class Ordered(val intent: Intent, val left: ArrayDeque<Target>, val then: IIntentReceiver?, var code: Int, var data: String?, var extras: Bundle?)

  private val listening = ArrayList<Listener>()

  /** The sticky ones, with their type. */
  private val kept = ArrayList<Pair<Intent, String?>>()

  /** The battery as the stock emulator has it: full, on a charger, and it stays so. */
  private val battery =
    Intent(Intent.ACTION_BATTERY_CHANGED)
      .addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY or Intent.FLAG_RECEIVER_REPLACE_PENDING)
      .putExtra(BatteryManager.EXTRA_STATUS, BatteryManager.BATTERY_STATUS_CHARGING)
      .putExtra(BatteryManager.EXTRA_HEALTH, BatteryManager.BATTERY_HEALTH_GOOD)
      .putExtra(BatteryManager.EXTRA_PRESENT, true)
      .putExtra(BatteryManager.EXTRA_LEVEL, 100)
      .putExtra(BatteryManager.EXTRA_SCALE, 100)
      .putExtra(BatteryManager.EXTRA_BATTERY_LOW, false)
      .putExtra(BatteryManager.EXTRA_PLUGGED, BatteryManager.BATTERY_PLUGGED_AC)
      .putExtra(BatteryManager.EXTRA_VOLTAGE, 5000)
      .putExtra(BatteryManager.EXTRA_TEMPERATURE, 250)
      .putExtra(BatteryManager.EXTRA_TECHNOLOGY, "Li-ion")

  /** The ordered ones; the first is with a receiver. */
  private val waiting = ArrayDeque<Ordered>()

  private fun has(permission: String?) = permission == null || permissions.check(permission) == 0

  private fun meets(filter: IntentFilter, intent: Intent, type: String?) =
    filter.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0

  private fun give(to: IIntentReceiver, intent: Intent, code: Int, data: String?, extras: Bundle?, ordered: Boolean, sticky: Boolean) =
    process().scheduleRegisteredReceiver(to, Intent(intent), code, data, extras, ordered, sticky, !ordered, 0, state, -1, null)

  private fun give(to: Target, intent: Intent, code: Int, data: String?, extras: Bundle?, ordered: Boolean) {
    if (to.open != null) return give(to.open.receiver, intent, code, data, extras, ordered, false)
    val info = to.named!!
    process().scheduleReceiver(
      Intent(intent).setComponent(ComponentName(app.name, info.name)), info, CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO,
      code, data, extras, ordered, !ordered, 0, state, -1, null,
    )
  }

  /** The highest priority first, and of two alike the registered one. A receiver gets it once, however many of its filters meet it. */
  private fun targets(intent: Intent, type: String?): List<Target> {
    val here = intent.component == null && (intent.`package` == null || intent.`package` == app.name)
    val open = listening.filter { here && meets(it.filter, intent, type) && has(it.permission) }.map { Target(it.filter.priority, it, null) }
    val named = if (intent.flags and Intent.FLAG_RECEIVER_REGISTERED_ONLY != 0) emptyList() else app.receivers(intent, type).map { (r, priority) -> Target(priority, null, r) }
    // Any, said outright: the type the two have in common otherwise includes an interface only the compiler's framework has.
    return (open + named).sortedByDescending { it.priority }.distinctBy<Target, Any> { if (it.open != null) it.open.receiver.asBinder() as Any else it.named as Any }
  }

  /** The next receiver of the first ordered one, and of the one after it once its sender has the result. */
  private fun next() {
    while (true) {
      val b = waiting.firstOrNull() ?: return
      while (true) {
        val to = b.left.removeFirstOrNull() ?: break
        // It may have been unregistered since.
        if (to.open == null || to.open in listening) return give(to, b.intent, b.code, b.data, b.extras, true)
      }
      waiting.removeFirst()
      b.then?.let { give(it, b.intent, b.code, b.data, b.extras, false, false) }
    }
  }

  @Synchronized
  private fun finished(code: Int, data: String?, extras: Bundle?, abort: Boolean) {
    val b = waiting.firstOrNull() ?: return
    b.code = code
    b.data = data
    b.extras = extras
    if (abort && b.intent.flags and Intent.FLAG_RECEIVER_NO_ABORT == 0) b.left.clear()
    next()
  }

  private fun mayKeep(what: String) {
    if (!has(STICKY)) throw SecurityException("Permission Denial: $what from pid=${android.os.Process.myPid()}, uid=${app.info.uid} requires $STICKY")
  }

  /** The arguments are broadcastIntentWithFeature's. */
  private fun send(a: Array<out Any?>): Int {
    fun names(i: Int) = (a[i] as Array<*>?).orEmpty().map { it as String? }
    return send(Intent(a[2] as Intent), a[3] as String?, a[4] as IIntentReceiver?, a[5] as Int, names(8), a[13] as Boolean, a[6] as String?, (a[7] as Bundle?)?.let(::Bundle), names(9), names(10), a[14] as Boolean)
  }

  /** [then] gets the result; it reaches who holds all that is [required], none of [without], and isn't of an app in [notTo]. */
  @Synchronized
  fun send(
    intent: Intent, type: String?, then: IIntentReceiver?, code: Int, required: List<String?>, ordered: Boolean, data: String? = null,
    extras: Bundle? = null, without: List<String?> = emptyList(), notTo: List<String?> = emptyList(), sticky: Boolean = false,
  ): Int {
    if (sticky) {
      mayKeep("broadcastIntent() requesting a sticky broadcast")
      // ActivityManager.BROADCAST_STICKY_CANT_HAVE_PERMISSION: it goes nowhere.
      if (required.isNotEmpty()) return -1
      if (intent.component != null) throw SecurityException("Sticky broadcasts can't target a specific component")
      kept.removeAll { it.first.filterEquals(intent) }
      kept += Intent(intent) to type
    }
    // This app is the receiver too: it gets what it may, and nothing that leaves it out.
    val may = required.all(::has) && without.none { it != null && has(it) } && app.name !in notTo
    val to = if (may) targets(intent, type) else emptyList()
    // The app only learns of a receiver from an answer it asked for: with none, its own comes back as it was.
    if (to.isEmpty()) StoodIn.add(StoodIn.OUTSIDE, "a broadcast ${if (then == null) "nothing here receives" else "nothing here answers"}: ${intent.action}")
    if (ordered) {
      waiting += Ordered(intent, ArrayDeque(to), then, code, data, extras)
      if (waiting.size == 1) next()
    } else {
      for (t in to) give(t, intent, code, data, extras, false)
      then?.let { give(it, intent, code, data, extras, false, false) }
    }
    return 0
  }

  /** One of the system's own, to who registered for it here. */
  @Synchronized
  fun announce(intent: Intent) {
    for (to in listening.filter { meets(it.filter, intent, null) }) give(to.receiver, intent, 0, null, null, false, false)
  }

  /** The sticky ones it is for reach the receiver at once, and the first is the answer. */
  @Synchronized
  private fun register(receiver: IIntentReceiver?, filter: IntentFilter, permission: String?): Intent? {
    if (receiver != null) listening += Listener(receiver, filter, permission)
    val now = (kept + (battery to null) + (if (WiFi.on) WiFi.broadcasts else emptyList()).map { it to null }).filter { (intent, type) -> meets(filter, intent, type) }.map { it.first }
    for (action in SYSTEM_KEEPS) if (filter.hasAction(action) && now.none { it.action == action }) StoodIn.add(StoodIn.OUTSIDE, "a broadcast the system keeps: $action")
    if (receiver != null) for (intent in now) give(receiver, intent, 0, null, null, false, true)
    return now.firstOrNull()?.let(::Intent)
  }

  val answers: Map<String, Answer> =
    mapOf(
      "registerReceiverWithFeature" to { a -> register(a[4] as IIntentReceiver?, a[5] as IntentFilter, a[6] as String?) },
      "unregisterReceiver" to { a -> synchronized(this) { listening.removeAll { it.receiver.asBinder() === (a[0] as IIntentReceiver).asBinder() } }; null },
      "broadcastIntentWithFeature" to { a -> send(a) },
      "finishReceiver" to { a -> finished(a[1] as Int, a[2] as String?, a[3] as Bundle?, a[4] as Boolean); null },
      "unbroadcastIntent" to { a ->
        synchronized(this) {
          mayKeep("unbroadcastIntent()")
          kept.removeAll { it.first.filterEquals(a[1] as Intent) }
        }
        null
      },
    )

  private companion object {
    const val STICKY = "android.permission.BROADCAST_STICKY"

    /**
     * Sticky broadcasts of the system that a phone has from its start on, even in flight mode, beside the battery's:
     * whoever registers for one is answered at once, and here never. Any other that doesn't come is news that there was none of.
     */
    val SYSTEM_KEEPS =
      listOf(
        "android.media.ACTION_SCO_AUDIO_STATE_UPDATED",
        "android.media.RINGER_MODE_CHANGED",
        "android.net.wifi.WIFI_STATE_CHANGED",
        "android.hardware.usb.action.USB_STATE",
      )
  }
}
