// The app's own services and broadcasts.
package simee.host

import android.app.Activity
import android.app.ActivityThread
import android.app.ActivityManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.ParceledListSlice
import android.content.res.CompatibilityInfo
import android.os.Binder
import android.os.IBinder

/** The app's own services and broadcasts, as an ActivityManager runs them, all in the app's one process. */
class Running(private val app: App, private val stack: Stack) {
  private class Service(val info: android.content.pm.ServiceInfo) {
    val token = Binder()
    var started = false
    var last = 0
    var bound = false
    var binder: IBinder? = null
    val clients = ArrayList<android.app.IServiceConnection>()
  }

  private val services = LinkedHashMap<String, Service>()
  private val listening = ArrayList<Pair<android.content.IIntentReceiver, android.content.IntentFilter>>()
  private val process: android.app.IApplicationThread get() = method(ActivityThread::class.java, "getApplicationThread", 0).on(stack.thread) as android.app.IApplicationThread
  private val asIs = android.content.res.CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO

  /** One foreground process state for everything: nothing here is ever in the background. */
  private val state = android.app.ActivityManager.PROCESS_STATE_TOP

  private fun created(intent: Intent): Service? {
    val info = app.service(intent) ?: return null
    return services.getOrPut(info.name) { Service(info).also { process.scheduleCreateService(it.token, info, asIs, state) } }
  }

  private fun name(s: Service) = ComponentName(app.name, s.info.name)

  private fun stopIfIdle(s: Service) {
    if (s.started || s.clients.isNotEmpty() || services.remove(s.info.name) == null) return
    process.scheduleStopService(s.token)
  }

  private fun client(c: Any?) = (c as android.app.IServiceConnection).asBinder()

  @Synchronized private fun start(intent: Intent): ComponentName? {
    val s = created(intent) ?: return null
    s.started = true
    process.scheduleServiceArgs(s.token, ParceledListSlice(listOf(android.app.ServiceStartArgs(false, ++s.last, 0, intent))))
    return name(s)
  }

  @Synchronized private fun bind(intent: Intent, c: android.app.IServiceConnection): Int {
    val s = created(intent) ?: return 0
    s.clients += c
    val b = s.binder
    if (b != null) c.connected(name(s), b, false)
    else if (!s.bound) process.scheduleBindService(s.token, intent, false, state, 0L).also { s.bound = true }
    return 1
  }

  @Synchronized private fun unbind(c: Any?): Boolean {
    for (s in services.values.toList()) if (s.clients.removeAll { it.asBinder() === client(c) }) stopIfIdle(s)
    return true
  }

  @Synchronized private fun publish(token: Any?, binder: IBinder?) {
    val s = services.values.find { it.token === token } ?: return
    s.binder = binder
    s.clients.forEach { it.connected(name(s), binder, false) }
  }

  @Synchronized private fun stop(s: Service?, startId: Int): Boolean {
    if (s == null || startId >= 0 && startId != s.last) return false
    s.started = false
    stopIfIdle(s)
    return true
  }

  @Synchronized private fun send(intent: Intent, type: String?, then: android.content.IIntentReceiver?, code: Int, data: String?, extras: android.os.Bundle?): Int {
    val mine = app.receivers(intent)
    val open = if (intent.component != null || intent.`package`.let { it != null && it != app.name }) emptyList() else
      listening.filter { it.second.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 }
    for ((r, _) in open) r.performReceive(Intent(intent), Activity.RESULT_OK, null, null, false, false, 0)
    for (r in mine) process.scheduleReceiver(Intent(intent).setComponent(ComponentName(app.name, r.name)), r, asIs, Activity.RESULT_OK, null, null, false, true, 0, state, app.info.uid, app.name)
    // The app only learns of a receiver from an answer it asked for: with none, its own comes back as it was.
    if (mine.isEmpty() && open.isEmpty()) StoodIn.add(StoodIn.OUTSIDE, "a broadcast ${if (then == null) "nothing here receives" else "nothing here answers"}: ${intent.action}")
    then?.performReceive(intent, code, data, extras, true, false, 0)
    return 0
  }

  private fun outside(intent: Intent) = StoodIn.add(StoodIn.OUTSIDE, "another app's service: ${intent.component?.flattenToShortString() ?: intent.action}")

  val answers: Map<String, Answer> =
    mapOf(
      "startService" to { a -> start(a[1] as Intent) ?: run { outside(a[1] as Intent); null } },
      "stopService" to { a -> if (stop(app.service(a[1] as Intent)?.let { services[it.name] }, -1)) 1 else 0 },
      "stopServiceToken" to { a -> stop(services.values.find { it.token === a[1] }, a[2] as Int) },
      "bindServiceInstance" to { a -> bind(a[2] as Intent, a[4] as android.app.IServiceConnection).also { if (it == 0) outside(a[2] as Intent) } },
      "unbindService" to { a -> unbind(a[0]) },
      "publishService" to { a -> publish(a[0], a[2] as IBinder?) },
      "registerReceiverWithFeature" to { a -> synchronized(this) { (a[4] as android.content.IIntentReceiver?)?.let { listening += it to a[5] as android.content.IntentFilter } }; null },
      "unregisterReceiver" to { a -> synchronized(this) { listening.removeAll { it.first === a[0] } }; null },
      "broadcastIntentWithFeature" to { a -> send(a[2] as Intent, a[3] as String?, a[4] as android.content.IIntentReceiver?, a[5] as Int, a[6] as String?, a[7] as android.os.Bundle?) },
    )
}
