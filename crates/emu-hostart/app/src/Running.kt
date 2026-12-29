// The app's own services.
package simee.host

import android.app.ActivityThread
import android.app.ActivityManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.ParceledListSlice
import android.content.res.CompatibilityInfo
import android.os.Binder
import android.os.IBinder

/**
 * The app's own services, as an ActivityManager runs them, all in the app's one process: also one that its manifest puts
 * in another, unless that throws as it is made there, as a browser's do. Then it is as if that process had died: whoever
 * binds to it is never connected.
 */
class Running(private val app: App, private val stack: Stack, private val permissions: Permissions) {
  private class Service(val info: android.content.pm.ServiceInfo) {
    val token = Binder()
    var started = false
    var last = 0
    var bound = false
    var binder: IBinder? = null
    val clients = ArrayList<android.app.IServiceConnection>()
  }

  private val services = LinkedHashMap<String, Service>()
  private val process: android.app.IApplicationThread get() = method(ActivityThread::class.java, "getApplicationThread", 0).on(stack.thread) as android.app.IApplicationThread
  private val asIs = android.content.res.CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO

  /** One foreground process state for everything: nothing here is ever in the background. */
  private val state = android.app.ActivityManager.PROCESS_STATE_TOP

  private fun created(intent: Intent): Service? {
    val info = app.service(intent) ?: return null
    return services.getOrPut(info.name) {
      Service(info).also { if (info.processName == app.info.processName) process.scheduleCreateService(it.token, info, asIs, state) else apart(it) }
    }
  }

  /** What scheduleCreateService does, for a service of another process. */
  private fun apart(s: Service) {
    val data = Class.forName("android.app.ActivityThread\$CreateServiceData").getDeclaredConstructor().apply { isAccessible = true }.newInstance()
    data.set("token", s.token)
    data.set("info", s.info)
    android.os.Handler(android.os.Looper.getMainLooper()).post {
      try {
        method(ActivityThread::class.java, "handleCreateService", 1).on(stack.thread, data)
      } catch (t: Throwable) {
        val why = generateSequence(t) { it.cause }.last()
        StoodIn.add(StoodIn.OUTSIDE, "the app's process ${s.info.processName}: ${s.info.name} doesn't start in this one ($why)")
      }
    }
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

  val broadcasts = Broadcasts(app, permissions, state) { process }

  /** Starts a service of the app's; null of another's, which is said. */
  fun startOwn(intent: Intent): ComponentName? = start(intent) ?: run { outside(intent); null }

  private fun outside(intent: Intent) = StoodIn.add(StoodIn.OUTSIDE, "another app's service: ${intent.component?.flattenToShortString() ?: intent.action}")

  val answers: Map<String, Answer> =
    mapOf<String, Answer>(
      "startService" to { a -> startOwn(a[1] as Intent) },
      "stopService" to { a -> if (stop(app.service(a[1] as Intent)?.let { services[it.name] }, -1)) 1 else 0 },
      "stopServiceToken" to { a -> stop(services.values.find { it.token === a[1] }, a[2] as Int) },
      "bindServiceInstance" to { a -> bind(a[2] as Intent, a[4] as android.app.IServiceConnection).also { if (it == 0) outside(a[2] as Intent) } },
      "unbindService" to { a -> unbind(a[0]) },
      "publishService" to { a -> publish(a[0], a[2] as IBinder?) },
    ) + broadcasts.answers
}
