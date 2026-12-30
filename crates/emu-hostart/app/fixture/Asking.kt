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

/** Counts how often it is drawn, and how often that is with its layout still to come. */
class Drawn(context: Context) : android.view.View(context) {
  var times = 0
  var early = 0

  override fun onDraw(canvas: android.graphics.Canvas) {
    times++
    if (isLayoutRequested) early++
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
    of("installed by") { packageManager.getInstallSourceInfo(packageName).run { listOf(installingPackageName, initiatingPackageName, originatingPackageName) } }
    of("its services") { packageManager.queryIntentServices(Intent("simee.fixture.WORK").setPackage(packageName), 0).map { it.serviceInfo.name.substringAfterLast('.') } }
    of("touch") { getSystemService(android.app.ActivityManager::class.java).deviceConfigurationInfo.reqTouchScreen }
    of("exact alarms") { getSystemService(android.app.AlarmManager::class.java).canScheduleExactAlarms() }
    of("playback session") { getSystemService(android.media.metrics.MediaMetricsManager::class.java).createPlaybackSession().sessionId.stringId.length }
    of("switched off") {
      val off = ComponentName(this, "$packageName.Off")
      val asked = Intent("simee.fixture.OFF").setPackage(packageName)
      fun now() = listOf(packageManager.getComponentEnabledSetting(off), packageManager.queryIntentActivities(asked, 0).size, asked.resolveActivity(packageManager) != null)
      val before = now()
      packageManager.setComponentEnabledSetting(off, PackageManager.COMPONENT_ENABLED_STATE_ENABLED, PackageManager.DONT_KILL_APP)
      val on = now()
      packageManager.setComponentEnabledSetting(off, PackageManager.COMPONENT_ENABLED_STATE_DEFAULT, PackageManager.DONT_KILL_APP)
      before + on + now()
    }
    of("all files") { listOf(android.os.Environment.isExternalStorageManager(), android.provider.Settings.canDrawOverlays(this)) }
    of("operations") {
      val o = getSystemService(android.app.AppOpsManager::class.java)
      listOf("camera", "record_audio", "get_usage_stats", "vibrate", "picture_in_picture").map { o.unsafeCheckOpNoThrow("android:$it", applicationInfo.uid, packageName) }
    }
    of("fonts") {
      val list = java.io.File("/system/etc/fonts.xml")
      val named = Regex("<font [^>]*>\\s*(Roboto[\\w-]*\\.ttf)").find(list.readText())!!.groupValues[1]
      val font = java.io.File("/system/fonts/$named")
      listOf(named, font.exists(), font.length() > 100_000, android.graphics.Typeface.createFromFile(font) != null, java.io.File("/system/fonts/none.ttf").exists())
    }
    of("pixels") {
      val red = android.graphics.Bitmap.createBitmap(2, 1, android.graphics.Bitmap.Config.ARGB_8888).apply { setPixel(0, 0, 0xffff0000.toInt()); setPixel(1, 0, 0xff0000ff.toInt()) }
      val bytes = listOf(java.nio.ByteBuffer.allocateDirect(8), java.nio.ByteBuffer.allocate(8)).map { b ->
        red.copyPixelsToBuffer(b)
        val left = b.remaining()
        b.rewind()
        val back = android.graphics.Bitmap.createBitmap(2, 1, android.graphics.Bitmap.Config.ARGB_8888).apply { copyPixelsFromBuffer(b) }
        listOf(left, b.get(0), b.get(2), b.get(4), b.get(6), back.sameAs(red))
      }
      bytes
    }
    of("pixels from the middle") {
      val config = android.graphics.Bitmap.Config.ARGB_8888
      val red = android.graphics.Bitmap.createBitmap(1, 1, config).apply { setPixel(0, 0, 0xffff0000.toInt()) }
      val bytes = java.nio.ByteBuffer.allocate(16).apply { position(4) }
      red.copyPixelsToBuffer(bytes)
      val part = (java.nio.ByteBuffer.allocate(16).position(4) as java.nio.ByteBuffer).slice()
      red.copyPixelsToBuffer(part)
      val ints = java.nio.IntBuffer.allocate(4).apply { position(1) }
      red.copyPixelsToBuffer(ints)
      val direct = java.nio.ByteBuffer.allocateDirect(16).order(java.nio.ByteOrder.nativeOrder()).asIntBuffer().apply { position(1) }
      red.copyPixelsToBuffer(direct)
      val small = android.graphics.Bitmap.createBitmap(1, 1, android.graphics.Bitmap.Config.RGB_565).apply { setPixel(0, 0, 0xffff0000.toInt()) }
      val shorts = java.nio.ShortBuffer.allocate(2)
      small.copyPixelsToBuffer(shorts)
      listOf(bytes.array().toList(), bytes.position(), part.array().toList().subList(0, 9), ints.array().toList(), ints.position(), direct.get(0), direct.get(1), direct.get(2), shorts.get(0))
    }
    of("kinds of file") {
      val all = android.webkit.MimeTypeMap.getSingleton()
      listOf("text/plain", "image/jpeg", "audio/mpeg").map(all::getExtensionFromMimeType) + listOf("webp", "apk").map(all::getMimeTypeFromExtension)
    }
    of("web agent") { System.getProperty("http.agent")!!.matches(Regex("Dalvik/\\S+ \\(Linux; U; Android .+\\)")) }
    of("countries") { getSystemService(android.telephony.TelephonyManager::class.java).let { listOf(it.networkCountryIso, it.simCountryIso) } }
    of("services") { listOf("wifi", "wifip2p", "servicediscovery", "media_router", "tv_input", "consumer_ir").map { getSystemService(it) != null } }
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this).apply { textSize = 8f; setPadding(0, 200, 0, 0) }
    val drawn = Drawn(this)
    setContentView(android.widget.FrameLayout(this).apply { addView(view); addView(drawn, 50, 50) })
    for (part in listOf(::kept, ::sends, ::system, ::phone)) try { part() } catch (e: Throwable) { say("STOPPED: ${e.stackTraceToString()}") }
    later("drawn") { answer ->
      fun again(n: Int) {
        if (n == 0) return answer("${drawn.times > 1} ${drawn.early}")
        drawn.requestLayout()
        drawn.invalidate()
        drawn.postDelayed({ again(n - 1) }, 50)
      }
      again(10)
    }
    Handler(Looper.getMainLooper()).postDelayed({ android.util.Log.i("simee.fixture", said.values.joinToString("\n")) }, 1500)
  }
}
