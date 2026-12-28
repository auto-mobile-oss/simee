// A screen that makes PendingIntents of every kind, sends them, and asks who made the system, a line for every answer:
// the same on a phone.
package simee.fixture.broadcasts

import android.app.Activity
import android.app.PendingIntent
import android.app.PendingIntent as P
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.widget.TextView

private const val HEARD = "simee.fixture.HEARD"
private var tell: (String) -> Unit = {}

/** Ends at once with what it was asked, one more. */
class Answering : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    setResult(RESULT_OK, Intent().putExtra("n", intent.getIntExtra("n", 0) + 1))
    finish()
  }
}

class Working : Service() {
  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    tell("service: ${intent?.getIntExtra("n", 0)} $flags $startId")
    stopSelf(startId)
    return START_NOT_STICKY
  }
}

class Asking : Activity() {
  private val said = java.util.TreeMap<Int, String>()
  private var at = 0
  private lateinit var view: TextView

  private fun say(line: String, place: Int = at++) {
    said[place] = line
    view.text = said.values.joinToString("\n")
  }

  private fun of(name: String, what: () -> Any?) = say("$name: " + try { what() } catch (e: Throwable) { e.javaClass.simpleName })

  /** A line whose answer comes later, at its place among the others. */
  private fun later(name: String, start: ((Any?) -> Unit) -> Unit) {
    val place = at++
    say("$name: nothing came", place)
    try { start { say("$name: $it", place) } } catch (e: Throwable) { say("$name: ${e.javaClass.simpleName}", place) }
  }

  private fun heard(n: Int) = Intent(HEARD).setPackage(packageName).putExtra("n", n)

  private fun broadcast(request: Int, n: Int, flags: Int) = P.getBroadcast(this, request, heard(n), flags)

  private fun told(p: PendingIntent) = listOf(p.creatorPackage == packageName, p.creatorUid == applicationInfo.uid, p.isActivity, p.isBroadcast, p.isService, p.isForegroundService, p.isImmutable)

  /** What a broadcast of [p] brings, and what its sender hears. */
  private fun sent(name: String, p: PendingIntent, more: Intent? = null) = later(name) { answer ->
    var got: Any? = "none"
    val receiver = object : BroadcastReceiver() {
      override fun onReceive(c: Context, i: Intent) {
        got = "${i.getIntExtra("n", 0)} ${i.getStringExtra("more")} $resultCode"
        setResultCode(7)
      }
    }
    registerReceiver(receiver, IntentFilter(HEARD), RECEIVER_NOT_EXPORTED)
    val done = object : P.OnFinished {
      override fun onSendFinished(same: PendingIntent, intent: Intent, code: Int, data: String?, extras: Bundle?) {
        answer("$got, ${same == p} ${intent.action == HEARD} $code")
        unregisterReceiver(receiver)
      }
    }
    p.send(this, 5, more, done, Handler(Looper.getMainLooper()))
  }

  private fun kept() {
    of("none yet") { broadcast(1, 1, P.FLAG_NO_CREATE or P.FLAG_IMMUTABLE) }
    val one = broadcast(1, 1, P.FLAG_IMMUTABLE)
    of("a broadcast") { told(one) }
    of("an activity") { told(P.getActivity(this, 1, Intent(this, Answering::class.java), P.FLAG_MUTABLE)) }
    of("a service") { told(P.getService(this, 1, Intent(this, Working::class.java), P.FLAG_IMMUTABLE)) }
    of("a foreground service") { told(P.getForegroundService(this, 1, Intent(this, Working::class.java), P.FLAG_IMMUTABLE)) }
    of("the same") { listOf(broadcast(1, 2, P.FLAG_IMMUTABLE) == one, broadcast(1, 2, P.FLAG_IMMUTABLE or P.FLAG_NO_CREATE) == one, broadcast(2, 1, P.FLAG_IMMUTABLE) == one, broadcast(1, 1, P.FLAG_MUTABLE) == one) }
    of("parceled") { Bundle().apply { putParcelable("p", one) }.let { b -> android.os.Parcel.obtain().run { writeBundle(b); setDataPosition(0); readBundle(javaClass.classLoader)!!.getParcelable("p", P::class.java) } } == one }
    of("neither") { broadcast(3, 1, 0) }
    of("open to all") { P.getBroadcast(this, 3, Intent(HEARD), P.FLAG_MUTABLE) }
    later("canceled") { answer ->
      val old = broadcast(4, 1, P.FLAG_IMMUTABLE)
      val new = broadcast(4, 2, P.FLAG_IMMUTABLE or P.FLAG_CANCEL_CURRENT)
      val ended = try { old.send(); "sent" } catch (e: P.CanceledException) { "canceled" }
      new.cancel()
      answer("${old == new} $ended ${broadcast(4, 1, P.FLAG_IMMUTABLE or P.FLAG_NO_CREATE)}")
    }
  }

  private fun sends() {
    sent("as made", broadcast(10, 1, P.FLAG_IMMUTABLE), Intent().putExtra("more", "x"))
    sent("filled in", broadcast(11, 1, P.FLAG_MUTABLE), Intent().putExtra("more", "x"))
    broadcast(12, 1, P.FLAG_IMMUTABLE)
    sent("changed", broadcast(12, 2, P.FLAG_IMMUTABLE or P.FLAG_UPDATE_CURRENT))
    broadcast(13, 1, P.FLAG_IMMUTABLE)
    sent("not changed", broadcast(13, 2, P.FLAG_IMMUTABLE))
    val once = broadcast(14, 1, P.FLAG_IMMUTABLE or P.FLAG_ONE_SHOT)
    sent("once", once)
    of("and no more") { once.send() }
    later("a service started") { answer ->
      tell = { answer(it) }
      P.getService(this, 2, Intent(this, Working::class.java).putExtra("n", 3), P.FLAG_IMMUTABLE).send()
    }
    results = at
    at += 2
    say("own result: nothing came", results)
    say("an activity's: nothing came", results + 1)
    createPendingResult(21, Intent().putExtra("n", 1), 0).send(this, 9, Intent().putExtra("more", "y"))
    startIntentSenderForResult(P.getActivity(this, 3, Intent(this, Answering::class.java).putExtra("n", 1), P.FLAG_IMMUTABLE).intentSender, 22, null, 0, 0, 0)
  }

  private var results = 0

  @Deprecated("the plain way")
  override fun onActivityResult(request: Int, code: Int, data: Intent?) {
    if (request == 21) say("own result: $code ${data?.getIntExtra("n", 0)} ${data?.getStringExtra("more")}", results)
    if (request == 22) say("an activity's: $code ${data?.getIntExtra("n", 0)}", results + 1)
  }

  @Suppress("DEPRECATION")
  private fun system() {
    val all = packageManager.getPackageInfo("android", PackageManager.GET_SIGNATURES or PackageManager.GET_PERMISSIONS)
    of("the system") { listOf(all.versionName, all.longVersionCode, all.sharedUserId, all.packageName) }
    of("its signers") { all.signatures!!.size to packageManager.hasSigningCertificate("android", all.signatures!![0].toByteArray(), PackageManager.CERT_INPUT_RAW_X509) }
    of("its permissions") { all.permissions!!.any { it.name == "android.permission.MEDIA_CONTENT_CONTROL" } }
    of("its app") { packageManager.getApplicationInfo("android", 0).run { listOf(uid, processName, flags and 1, targetSdkVersion, minSdkVersion, enabled, className) } }
    of("its uid") { packageManager.getPackageUid("android", 0) }
    of("signed alike") { listOf(packageManager.checkSignatures("android", packageName), packageManager.checkSignatures("android", "android"), packageManager.checkSignatures(packageName, "nobody.has.this")) }
    of("nobody") { packageManager.getPackageInfo("nobody.has.this", 0) }
    of("nobody's uid") { packageManager.getPackageUid("nobody.has.this", 0) }
  }

  /** What libraries go by to know where they are. */
  @android.annotation.SuppressLint("HardwareIds")
  private fun phone() {
    of("kernel") { listOf(System.getProperty("os.name"), System.getProperty("os.arch"), android.system.Os.uname().sysname, System.getProperty("java.vm.name")) }
    of("number") { android.provider.Settings.Secure.getString(contentResolver, android.provider.Settings.Secure.ANDROID_ID).matches(Regex("[0-9a-f]{15,16}")) }
    of("storage") {
      val manager = getSystemService(android.os.storage.StorageManager::class.java)
      val at = manager.getUuidForPath(cacheDir)
      listOf(at == android.os.storage.StorageManager.UUID_DEFAULT, manager.getAllocatableBytes(at) > 0)
    }
    of("a pipe with a name") {
      val at = java.io.File(cacheDir, "pipe").apply { delete() }
      android.system.Os.mkfifo(at.path, 384)
      android.system.OsConstants.S_ISFIFO(android.system.Os.stat(at.path).st_mode)
    }
    of("features") {
      val f = packageManager.systemAvailableFeatures.mapNotNull { it.name }
      listOf("touchscreen", "faketouch", "screen.portrait", "wifi", "wifi.direct", "audio.output").map { "android.hardware.$it" }.map { it in f && packageManager.hasSystemFeature(it) && !packageManager.hasSystemFeature(it, 9) }
    }
    of("screen on") { getSystemService(android.os.PowerManager::class.java).isInteractive }
    of("wifi") { applicationContext.getSystemService(android.net.wifi.WifiManager::class.java).run { listOf(connectionInfo.networkId, scanResults.size) } }
    of("routes") { getSystemService(android.media.MediaRouter::class.java).run { listOf(routeCount > 0, defaultRoute.isEnabled) } }
    of("services") { listOf("wifi", "wifip2p", "servicediscovery", "media_router", "tv_input", "consumer_ir").map { getSystemService(it) != null } }
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this).apply { textSize = 8f; setPadding(0, 200, 0, 0) }
    setContentView(view)
    for (part in listOf(::kept, ::sends, ::system, ::phone)) try { part() } catch (e: Throwable) { say("STOPPED: ${e.stackTraceToString()}") }
    Handler(Looper.getMainLooper()).postDelayed({ android.util.Log.i("simee.fixture", said.values.joinToString("\n")) }, 1500)
  }
}
