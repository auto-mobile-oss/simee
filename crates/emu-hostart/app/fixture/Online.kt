// A screen that says what the phone tells of its network, and what comes of a server on this phone whose port is typed: the
// same on an emulator with Wi-Fi, its addresses aside. An emulator has the server's TCP ports by `adb reverse`, and its
// datagrams go to the address the intent's `udp` names.
package simee.fixture.broadcasts

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Bundle
import android.provider.Settings
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import okhttp3.OkHttpClient
import okhttp3.Request

class Online : Activity() {
  /** What the app's own library has of it (network.c); only an APK with the library has this. */
  private external fun library(port: Int, udp: String): String

  /** Where datagrams go: `adb reverse` carries none, so an emulator's go to its host by that address. */
  private val udp by lazy { intent.getStringExtra("udp") ?: "127.0.0.1" }

  private fun asset(name: String) = runCatching { assets.open(name).bufferedReader().readText().trim() }.getOrNull()

  private val net by lazy { getSystemService(ConnectivityManager::class.java) }

  /** What [ask] answers, or how it fails. */
  private fun said(ask: () -> Any?): String = runCatching { ask().toString() }.getOrElse { e -> generateSequence(e) { it.cause }.joinToString(" < ") { "${it.javaClass.simpleName}: ${it.message?.replace(Regex("port [0-9]+"), "port N")?.replace(Regex("\\s+"), " ")}" } }

  private fun of(c: NetworkCapabilities?) =
    if (c == null) "none"
    else
      listOf("wifi" to c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI), "cellular" to c.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)).filter { it.second }.joinToString { it.first } +
        " " + listOf("internet" to 12, "validated" to 16, "unmetered" to 11, "no vpn" to 15, "unrestricted" to 13, "trusted" to 14, "foreground" to 19, "awake" to 21).joinToString { (n, id) -> "$n ${c.hasCapability(id)}" }

  private fun of(l: LinkProperties?) =
    if (l == null) "none"
    else "interface ${l.interfaceName}, addresses ${l.linkAddresses.isNotEmpty()}, default route ${l.routes.any { it.isDefaultRoute }}, servers ${l.dnsServers.isNotEmpty()}, proxy ${l.httpProxy}, private ${l.isPrivateDnsActive}"

  private class Heard(val listen: (String) -> Unit) : ConnectivityManager.NetworkCallback() {
    override fun onAvailable(network: Network) = listen("available")
    override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) = listen("capabilities")
    override fun onLinkPropertiesChanged(network: Network, l: LinkProperties) = listen("link")
    override fun onBlockedStatusChanged(network: Network, blocked: Boolean) = listen("blocked $blocked")
    override fun onLost(network: Network) = listen("lost")
    override fun onUnavailable() = listen("unavailable")
  }

  private fun heard(register: (ConnectivityManager.NetworkCallback) -> Unit): String {
    val all = CopyOnWriteArrayList<String>()
    val one = Heard { if (it !in all) all += it }
    return said {
      register(one)
      Thread.sleep(700)
      net.unregisterNetworkCallback(one)
      all.joinToString()
    }
  }

  @Suppress("DEPRECATION")
  /** What the PendingIntent [ask] is given is sent with. */
  private fun sent(ask: (PendingIntent) -> Unit): String {
    val got = java.util.concurrent.LinkedBlockingQueue<String>()
    val name = "simee.fixture.NETWORK"
    val receiver =
      object : BroadcastReceiver() {
        @Suppress("DEPRECATION")
        override fun onReceive(context: Context, intent: Intent) {
          val network = intent.getParcelableExtra<Network>(ConnectivityManager.EXTRA_NETWORK)
          got += "network ${network != null && network == getSystemService(ConnectivityManager::class.java).activeNetwork}, request ${intent.hasExtra(ConnectivityManager.EXTRA_NETWORK_REQUEST)}"
        }
      }
    registerReceiver(receiver, IntentFilter(name), Context.RECEIVER_NOT_EXPORTED)
    val operation = PendingIntent.getBroadcast(this, 0, Intent(name).setPackage(packageName), PendingIntent.FLAG_MUTABLE)
    try {
      ask(operation)
      return got.poll(2, java.util.concurrent.TimeUnit.SECONDS) ?: "nothing"
    } finally {
      getSystemService(ConnectivityManager::class.java).releaseNetworkRequest(operation)
      unregisterReceiver(receiver)
    }
  }

  private fun phone(): List<String> {
    val wifi = applicationContext.getSystemService(WifiManager::class.java)
    val any = NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build()
    val cellular = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_CELLULAR).build()
    val sticky = { action: String -> registerReceiver(null, IntentFilter(action)) }
    return listOf(
      "active " + said { net.activeNetwork != null },
      "all " + said { net.allNetworks.any { it == net.activeNetwork } },
      "can " + said { of(net.getNetworkCapabilities(net.activeNetwork)) },
      "link " + said { of(net.getLinkProperties(net.activeNetwork)) },
      "info " + said { net.activeNetworkInfo?.run { "$typeName, connected $isConnected, available $isAvailable, state $state/$detailedState, roaming $isRoaming, extra $extraInfo" } },
      "info of wifi " + said { net.getNetworkInfo(ConnectivityManager.TYPE_WIFI)?.isConnected },
      "metered " + said { net.isActiveNetworkMetered },
      "default active " + said { net.isDefaultNetworkActive },
      "restricted background " + said { net.restrictBackgroundStatus },
      "proxy " + said { net.defaultProxy },
      "wifi " + said { wifi.wifiState } + " " + said { wifi.isWifiEnabled },
      "wifi network " + said { wifi.connectionInfo.run { "$ssid $bssid ${supplicantState}, address ${ipAddress != 0}, speed ${linkSpeed > 0}" } },
      "flight mode " + said { Settings.Global.getInt(contentResolver, Settings.Global.AIRPLANE_MODE_ON) },
      "default callback " + heard { net.registerDefaultNetworkCallback(it) },
      "callback " + heard { net.registerNetworkCallback(any, it) },
      "requested " + heard { net.requestNetwork(any, it, 500) },
      "cellular " + heard { net.registerNetworkCallback(cellular, it) },
      "pending " + said { sent { net.requestNetwork(any, it) } },
      "pending listen " + said { sent { net.registerNetworkCallback(any, it) } },
      "changed " + said { sticky(ConnectivityManager.CONNECTIVITY_ACTION)?.run { "${getIntExtra("networkType", -1)} gone ${getBooleanExtra("noConnectivity", false)}" } },
      "wifi changed " + said { sticky(WifiManager.WIFI_STATE_CHANGED_ACTION)?.getIntExtra(WifiManager.EXTRA_WIFI_STATE, -1) },
    )
  }

  private fun server(port: Int): List<String> {
    val here = InetAddress.getByName("127.0.0.1")
    val on = net.activeNetwork
    fun asked(socket: Socket) = socket.use {
      it.soTimeout = 3000
      it.tcpNoDelay = true
      it.getOutputStream().write("tcp\n".toByteArray())
      "${it.getInputStream().bufferedReader().readLine()}, no delay ${it.tcpNoDelay}, keep alive ${it.keepAlive}, to ${it.port == port} ${it.inetAddress.hostAddress}"
    }
    return listOf(
      "tcp " + said { asked(Socket().apply { connect(InetSocketAddress(here, port), 3000) }) },
      "tcp of the network " + said { asked(on!!.socketFactory.createSocket("127.0.0.1", port)) },
      "udp " + said {
        DatagramSocket().use {
          it.soTimeout = 3000
          it.send(DatagramPacket("udp\n".toByteArray(), 4, InetAddress.getByName(udp), port))
          val back = DatagramPacket(ByteArray(64), 64)
          it.receive(back)
          "${String(back.data, 0, back.length).trim()} from ${back.port == port}, bound ${it.localPort > 0}"
        }
      },
      "refused " + said { Socket().use { it.connect(InetSocketAddress(here, 1), 3000) } },
      "refused at once " + said { Socket("127.0.0.1", 1) },
      "refused errno " + said {
        val e = runCatching { Socket().use { it.connect(InetSocketAddress(here, 1), 3000) } }.exceptionOrNull()
        val errno = generateSequence(e) { it.cause }.filterIsInstance<ErrnoException>().firstOrNull()?.errno
        "$errno, is ECONNREFUSED ${errno == OsConstants.ECONNREFUSED}"
      },
      // SOL_SOCKET and SO_KEEPALIVE by their numbers on Android, as an app that writes them out has them.
      "option " + said {
        Socket().use {
          it.bind(null)
          val before = it.keepAlive
          android.os.ParcelFileDescriptor.fromSocket(it).use { held -> Os.setsockoptInt(held.fileDescriptor, 1, 9, 1) }
          "keep alive $before, then ${it.keepAlive}, numbers ${OsConstants.SOL_SOCKET} ${OsConstants.SO_KEEPALIVE}"
        }
      },
      "too late " + said { Socket().use { it.connect(InetSocketAddress(here, port)); it.soTimeout = 200; it.getInputStream().read() } },
      "no such name " + said { InetAddress.getByName("nobody.invalid") },
      "bound " + said { net.bindProcessToNetwork(on).toString() + " " + (net.boundNetworkForProcess == on) + " " + net.bindProcessToNetwork(null) + " " + net.boundNetworkForProcess },
      "localhost " + said { InetAddress.getAllByName("localhost").any { it.isLoopbackAddress } },
      "of the network " + said { on!!.getAllByName("localhost").any { it.isLoopbackAddress } },
      "http " + said { hello("http://127.0.0.1:$port") },
      "https " + said { hello("https://localhost:$port") },
      "https of an old certificate " + said { hello("https://expired.simee.invalid:$port") },
      "https of another name " + said { hello("https://wrong.simee.invalid:$port") },
      "https of nobody trusted " + said { hello("https://127.0.0.1:$port") },
      // Names only the run's own `dns` knows: a phone has none of them.
      "named " + said { InetAddress.getAllByName("api.simee.invalid").joinToString { "${it.hostName} ${it.hostAddress}" } },
      "tcp by name " + said { asked(Socket("api.simee.invalid", port)) },
      "resolver " + said { resolved("api.simee.invalid") },
      "asked " + said { InetAddress.getByName("other.simee.invalid").hostAddress },
      "resolver asked " + said { resolved("other.simee.invalid") },
      "library " + said { System.loadLibrary("network"); library(port, udp) },
      "okhttp " + said { ok("https://localhost:$port") },
      "okhttp named " + said { ok("https://api.simee.invalid:$port") },
      "okhttp http " + said { ok("http://127.0.0.1:$port") },
      "trusts " + said {
        val all = java.security.KeyStore.getInstance("AndroidCAStore").apply { load(null) }
        val one = all.getCertificate(all.aliases().nextElement()) as java.security.cert.X509Certificate
        val trust = javax.net.ssl.TrustManagerFactory.getInstance("PKIX").apply { init(null as java.security.KeyStore?) }.trustManagers[0] as javax.net.ssl.X509TrustManager
        // Android has a check without a name refused where some names have rules of their own.
        android.net.http.X509TrustManagerExtensions(trust).checkServerTrusted(arrayOf(one), "RSA", "simee.example")
        "many ${all.size() > 100}, all of them the system's ${all.aliases().toList().all { it.startsWith("system:") }}, the same ${trust.acceptedIssuers.size == all.size()}"
      },
    ) + certificates() + listOfNotNull(asset("public")?.let { at -> "public " + said { get(at) } })
  }

  /** What comes of each server of the run with a certificate that isn't as it should be, whose ports the APK names. */
  private fun certificates(): List<String> {
    val ports = asset("tls")?.split(" ") ?: return emptyList()
    return listOf("expired", "self-signed", "wrong name", "unpinned").zip(ports).map { (what, at) -> "tls $what " + said { hello("https://localhost:$at") } }
  }

  private fun ok(at: String): String =
    OkHttpClient().newCall(Request.Builder().url("$at/hello").build()).execute().use { "${it.code} ${it.body.string().trim()}" }

  private fun get(at: String): Int =
    (java.net.URL(at).openConnection() as java.net.HttpURLConnection).run { responseCode.also { inputStream.close() } }

  private fun resolved(name: String): String {
    val answer = java.util.concurrent.LinkedBlockingQueue<String>()
    android.net.DnsResolver.getInstance().query(null, name, android.net.DnsResolver.FLAG_EMPTY, { it.run() }, null, object : android.net.DnsResolver.Callback<List<InetAddress>> {
      override fun onAnswer(found: List<InetAddress>, rcode: Int) { answer += "rcode $rcode " + found.mapNotNull { it.hostAddress }.sorted().joinToString() }
      override fun onError(error: android.net.DnsResolver.DnsException) { answer += "error ${error.code}" }
    })
    return answer.poll(5, java.util.concurrent.TimeUnit.SECONDS) ?: "no answer"
  }

  private fun hello(at: String): String = (java.net.URL("$at/hello").openConnection() as java.net.HttpURLConnection).run { "$responseCode ${inputStream.bufferedReader().readText().trim()}" }

  private fun signIn(port: Int, text: TextView) =
    Button(this).apply {
      isAllCaps = false
      setText("Sign in")
      setOnClickListener(
        object : View.OnClickListener {
          override fun onClick(v: View?) {
            Thread {
              val said = runCatching {
                Socket("127.0.0.1", port).use {
                  it.getOutputStream().write("sign in\n".toByteArray())
                  it.getInputStream().bufferedReader().readLine()
                }
              }
              runOnUiThread { text.text = "Signed in: ${said.getOrElse { it.toString() }}" }
            }.start()
          }
        }
      )
    }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val text = TextView(this).apply { text = "ONLINE: waits" }
    val port = EditText(this).apply { hint = "port" }
    val go = Button(this).apply {
      isAllCaps = false
      setText("Go")
      setOnClickListener(
        object : View.OnClickListener {
          override fun onClick(v: View?) {
            text.text = "ONLINE: asks"
            Thread {
              val said = (phone() + server(port.text.toString().toInt())).joinToString("\n", "ONLINE:\n")
              runOnUiThread { text.text = said }
            }.start()
          }
        }
      )
    }
    setContentView(LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, 200, 0, 0)
      addView(port)
      addView(go)
      addView(text)
      // A sign-in that needs no typing, to the server whose port the APK names.
      asset("port")?.toIntOrNull()?.let { at -> addView(signIn(at, text)) }
    })
    intent.getStringExtra("port")?.let { port.setText(it); go.post { go.performClick() } }
  }
}
