// Broadcasts an app sends itself and a native library of its own, and what came of each as the lines of its one screen.
package simee.fixture.broadcasts

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioManager
import android.os.BatteryManager
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.TextView

private const val AT = "simee.fixture"

/** Adds its name to the result of an ordered broadcast. */
private fun BroadcastReceiver.pass(name: String) = setResult(resultCode + 1, "$resultData $name", null)

/** The manifest's receiver, between the two registered ones by its priority. */
class Named : BroadcastReceiver() {
  override fun onReceive(c: Context, i: Intent) = pass("named")
}

/** In libfixture.so, which crates/emu-elfload's tests make. */
object Own {
  /** With an underscore, which a symbol's name writes as "_1": the two of "__1" don't begin a signature. */
  @JvmStatic external fun _answer(): Int
}

class Main : Activity() {
  private lateinit var lines: LinearLayout

  private fun show(line: String) = lines.addView(TextView(this).apply { text = line })

  private fun on(action: String, priority: Int = 0, sender: String? = null, then: BroadcastReceiver.(Intent) -> Unit) {
    val r = object : BroadcastReceiver() {
      override fun onReceive(c: Context, i: Intent) = then(i)
    }
    val filter = IntentFilter("$AT.$action").also { it.priority = priority }
    registerReceiver(r, filter, sender, null, RECEIVER_NOT_EXPORTED)
  }

  private fun own(action: String) = Intent("$AT.$action").setPackage(packageName)

  /** Sent in order, from code 1 and "start"; the line is what comes back. */
  private fun ordered(action: String) {
    val last = object : BroadcastReceiver() {
      override fun onReceive(c: Context, i: Intent) = show("$action: $resultCode $resultData")
    }
    sendOrderedBroadcast(own(action), null, last, null, 1, "start", null)
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    lines = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, 300, 0, 0) }
    setContentView(lines)

    on("ORDERED", 1) { pass("low") }
    on("ORDERED", 9) { pass("high") }
    ordered("ORDERED")

    on("ABORTED", 1) { pass("low") }
    on("ABORTED", 9) { pass("high"); abortBroadcast() }
    ordered("ABORTED")

    ordered("NOBODY")

    // The receiver has the one permission and not the other, and so has the sender.
    on("HELD", sender = "android.permission.INTERNET") { show("HELD: received") }
    sendBroadcast(own("HELD"), "android.permission.INTERNET")
    on("LACKED") { show("LACKED: received") }
    sendBroadcast(own("LACKED"), "android.permission.CAMERA")
    on("GUARDED", sender = "android.permission.CAMERA") { show("GUARDED: received") }
    sendBroadcast(own("GUARDED"))

    @Suppress("DEPRECATION") fun sticky(now: String) = when (now) {
      "sent" -> sendStickyBroadcast(Intent("$AT.STICKY").putExtra("is", "kept"))
      else -> removeStickyBroadcast(Intent("$AT.STICKY"))
    }
    fun kept() = registerReceiver(null, IntentFilter("$AT.STICKY"), RECEIVER_NOT_EXPORTED)?.getStringExtra("is")
    sticky("sent")
    show("STICKY: ${kept()}")
    on("STICKY") { show("STICKY: received ${it.getStringExtra("is")}, sticky $isInitialStickyBroadcast") }
    sticky("removed")
    show("STICKY: ${kept()} once removed")

    // The system's own: the battery's level is answered, and the ringer mode isn't, which the run has to say.
    show("BATTERY: ${registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)}")
    val answer = try { System.loadLibrary("fixture"); Own._answer() } catch (e: UnsatisfiedLinkError) { "not loaded" }
    show("LIBRARY: $answer")
    show("RINGER: ${registerReceiver(null, IntentFilter(AudioManager.RINGER_MODE_CHANGED_ACTION))?.action}")
  }
}
