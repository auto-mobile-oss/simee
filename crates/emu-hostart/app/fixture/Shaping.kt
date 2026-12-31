// A screen that says what comes of its network as it goes and comes back (`network offline` and `online`, simee#6177): the
// callbacks, what the phone says, connections held open by java.net, java.nio and the app's own library (network.c), and
// new ones by each.
package simee.fixture.broadcasts

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.channels.DatagramChannel
import java.nio.channels.SocketChannel

class Shaping : Activity() {
  /** Connects the library's own socket, which it keeps. */
  private external fun hold(port: Int): String

  /** What comes of the library's held socket within a second. */
  private external fun rest(): String

  /** A new connection, datagram and lookup of the library's. */
  private external fun asked(port: Int): String

  private val net by lazy { getSystemService(ConnectivityManager::class.java) }
  private val port by lazy { assets.open("port").bufferedReader().readText().trim().toInt() }
  private val here by lazy { InetAddress.getByName("127.0.0.1") }
  private lateinit var shown: TextView
  private var socket: Socket? = null
  private var channel: SocketChannel? = null

  private fun say(line: String) = Handler(Looper.getMainLooper()).post { shown.append("\n$line") }

  private fun of(ask: () -> Any?): String = runCatching { ask().toString() }.getOrElse { e -> e.javaClass.simpleName }

  /** Off the main thread, which waits for it. */
  private fun aside(work: () -> Unit) = Thread(work).run { start(); join() }

  private fun open() = aside {
    say("held java " + of { Socket().also { it.connect(InetSocketAddress(here, port), 3000); it.soTimeout = 3000; it.getOutputStream().write("java\n".toByteArray()); socket = it }.getInputStream().bufferedReader().readLine() })
    say("held nio " + of {
      val c = SocketChannel.open(InetSocketAddress(here, port))
      channel = c
      c.write(ByteBuffer.wrap("nio\n".toByteArray()))
      val back = ByteBuffer.allocate(64)
      c.read(back)
      String(back.array(), 0, back.position()).trim()
    })
    say("held lib " + of { hold(port) })
  }

  private fun rests() = aside {
    say("rest java " + of { socket!!.apply { soTimeout = 1000 }.getInputStream().read() })
    say("rest nio " + of {
      val c = channel!!
      c.configureBlocking(false)
      val until = System.nanoTime() + 1_000_000_000
      var read = 0
      while (read == 0 && System.nanoTime() < until) read = c.read(ByteBuffer.allocate(8)).also { if (it == 0) Thread.sleep(10) }
      read
    })
    say("rest lib " + of { rest() })
  }

  private fun ask() = aside {
    say("ask java " + of { Socket().use { it.connect(InetSocketAddress(here, port), 3000); it.getOutputStream().write("a\n".toByteArray()); it.getInputStream().bufferedReader().readLine() } })
    say("ask nio " + of { SocketChannel.open(InetSocketAddress(here, port)).use { "connected" } })
    say("ask udp " + of { DatagramSocket().use { it.send(DatagramPacket(ByteArray(1), 1, here, port)); "sent" } })
    say("ask nio udp " + of { DatagramChannel.open().use { it.send(ByteBuffer.allocate(1), InetSocketAddress(here, port)) } })
    say("ask name " + of { InetAddress.getByName("api.simee.invalid").hostAddress })
    say("ask lib " + of { asked(port) })
  }

  @Suppress("DEPRECATION")
  private fun state() {
    val active = net.activeNetwork
    say("state active ${active != null}, info ${net.activeNetworkInfo?.isConnected}, validated ${net.getNetworkCapabilities(active)?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)}, flight ${Settings.Global.getInt(contentResolver, Settings.Global.AIRPLANE_MODE_ON, -1)}, sticky gone ${registerReceiver(null, IntentFilter(ConnectivityManager.CONNECTIVITY_ACTION))?.getBooleanExtra(ConnectivityManager.EXTRA_NO_CONNECTIVITY, false)}")
  }

  private fun button(name: String, does: () -> Unit) =
    Button(this).apply {
      isAllCaps = false
      text = name
      setOnClickListener(object : View.OnClickListener { override fun onClick(v: View?) = does() })
    }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    System.loadLibrary("network")
    shown = TextView(this).apply { text = "SHAPING" }
    setContentView(LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, 200, 0, 0)
      addView(button("State") { state() })
      addView(button("Open") { open() })
      addView(button("Rest") { rests() })
      addView(button("Ask") { ask() })
      addView(shown)
    })
    net.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
      override fun onAvailable(network: Network) { say("callback available") }
      override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) { say("callback validated ${c.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)}") }
      override fun onLost(network: Network) { say("callback lost") }
    })
    registerReceiver(
      object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) { say("broadcast flight ${intent.getBooleanExtra("state", false)}") }
      },
      IntentFilter(Intent.ACTION_AIRPLANE_MODE_CHANGED),
      Context.RECEIVER_NOT_EXPORTED,
    )
  }
}
