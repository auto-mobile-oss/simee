// The phone on Wi-Fi: what one tells an app of its network when `host_app` is asked for one, in place of flight mode
// (Services.kt). The connections are this host's own; the network's names and numbers are a phone's.
package simee.host

import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.InetAddresses
import android.net.IpPrefix
import android.net.LinkAddress
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkInfo
import android.net.NetworkRequest
import android.net.RouteInfo
import android.net.wifi.SupplicantState
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.Parcelable
import android.system.ErrnoException
import android.system.GaiException
import android.system.OsConstants
import java.io.File
import java.io.FileDescriptor
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress

/** The host's own sockets and names, for an app with android.permission.INTERNET, as a phone's kernel has it. */
class HostNetwork(os: libcore.io.Os, data: String, private val mac: Boolean) : Files(os, data) {
  /** The descriptors whose connections going offline ended: what was read of one since is an error, and no end of a stream. */
  private fun ended(fd: FileDescriptor?, read: Int): Int {
    if (read <= 0 && fd != null && WiFi.cut.contains(fd.number)) throw ErrnoException("recvfrom", OsConstants.ECONNABORTED)
    return read
  }

  private val FileDescriptor.number get() = field(FileDescriptor::class.java, "descriptor").getInt(this)

  private fun unreachable(call: String) {
    if (WiFi.offline) throw ErrnoException(call, OsConstants.ENETUNREACH)
  }

  override fun read(fd: FileDescriptor?, buffer: java.nio.ByteBuffer?) = ended(fd, super.read(fd, buffer))

  override fun read(fd: FileDescriptor?, bytes: ByteArray?, from: Int, count: Int) = ended(fd, super.read(fd, bytes, from, count))

  override fun recvfrom(fd: FileDescriptor?, buffer: java.nio.ByteBuffer?, flags: Int, source: InetSocketAddress?) = ended(fd, super.recvfrom(fd, buffer, flags, source))

  override fun recvfrom(fd: FileDescriptor?, bytes: ByteArray?, from: Int, count: Int, flags: Int, source: InetSocketAddress?) =
    ended(fd, super.recvfrom(fd, bytes, from, count, flags, source))

  override fun sendto(fd: FileDescriptor?, bytes: ByteArray?, from: Int, count: Int, flags: Int, address: InetAddress?, port: Int): Int {
    if (address != null) unreachable("sendto")
    return super.sendto(fd, bytes, from, count, flags, address, port)
  }

  override fun sendto(fd: FileDescriptor?, buffer: java.nio.ByteBuffer?, flags: Int, address: InetAddress?, port: Int): Int {
    if (address != null) unreachable("sendto")
    return super.sendto(fd, buffer, flags, address, port)
  }

  override fun connect(fd: FileDescriptor?, address: InetAddress?, port: Int) {
    unreachable("connect")
    super.connect(fd, address, port)
  }

  override fun accept(fd: FileDescriptor?, peer: java.net.SocketAddress?): FileDescriptor = super.accept(fd, peer).also { WiFi.cut.remove(it.number) }

  override fun close(fd: FileDescriptor?) {
    if (fd != null) WiFi.cut.remove(fd.number)
    super.close(fd)
  }

  override fun socket(domain: Int, type: Int, protocol: Int): FileDescriptor {
    if ((domain == OsConstants.AF_INET || domain == OsConstants.AF_INET6) && !WiFi.may("android.permission.INTERNET")) throw ErrnoException("socket", OsConstants.EPERM)
    // The runtime gives a Mac every address as IPv6 writes it, which an IPv4 socket refuses there; the IPv6 one takes both.
    val datagram = type and 0xf == OsConstants.SOCK_DGRAM
    val made = super.socket(if (mac && datagram && domain == OsConstants.AF_INET) OsConstants.AF_INET6 else domain, type, protocol)
    WiFi.cut.remove(made.number)
    return made
  }

  /** A Mac refuses a datagram socket port 0, which Android's resolver asks for to see whether there is a route. */
  override fun connect(fd: FileDescriptor, address: java.net.SocketAddress) {
    if (address is InetSocketAddress) unreachable("connect")
    try {
      super.connect(fd, address)
    } catch (e: ErrnoException) {
      if ((e.errno != OsConstants.EINVAL && e.errno != OsConstants.EADDRNOTAVAIL) || address !is java.net.InetSocketAddress || address.port != 0) throw e
      super.connect(fd, java.net.InetSocketAddress(address.address, 9))
    }
  }

  /** A Mac says a name is unknown where Android says it has no address. */
  override fun android_getaddrinfo(node: String?, hints: android.system.StructAddrinfo?, netId: Int): Array<InetAddress> {
    val numeric = hints != null && hints.ai_flags and OsConstants.AI_NUMERICHOST != 0
    // As in flight mode (Services.kt's Offline): an address in numbers and this phone itself, and no other name.
    if (WiFi.offline && !numeric) {
      if (node == null || node == "localhost") return arrayOf(InetAddress.getLoopbackAddress())
      throw GaiException("android_getaddrinfo", OsConstants.EAI_NODATA)
    }
    val listed = if (node != null && !numeric && Natives.hasLoader) Natives.dnsAddresses(node) else null
    if (listed != null) {
      val family = hints?.ai_family ?: OsConstants.AF_UNSPEC
      val found =
        listed.split(' ').filter { it.isNotEmpty() }.map { InetAddress.getByAddress(node, InetAddresses.parseNumericAddress(it).address) }
          .filter { family == OsConstants.AF_UNSPEC || (family == OsConstants.AF_INET) == (it is Inet4Address) }
      if (found.isEmpty()) throw GaiException("android_getaddrinfo", OsConstants.EAI_NODATA)
      return found.toTypedArray()
    }
    return try {
      super.android_getaddrinfo(node, hints, netId)
    } catch (e: GaiException) {
      throw if (e.error == OsConstants.EAI_NONAME) GaiException("android_getaddrinfo", OsConstants.EAI_NODATA) else e
    }
  }

  /** Java's sockets are IPv6 ones. Of one with an IPv4 address a Mac says ::1.2.3.4 once its connection failed, and Android 1.2.3.4. */
  override fun getsockname(fd: FileDescriptor?): java.net.SocketAddress {
    val at = super.getsockname(fd)
    val bytes = (at as? InetSocketAddress)?.address?.address ?: return at
    val old = bytes.size == 16 && bytes.take(12).all { it.toInt() == 0 } && (bytes[12].toInt() != 0 || bytes[13].toInt() != 0)
    return if (old) InetSocketAddress(InetAddress.getByAddress(bytes.copyOfRange(12, 16)), at.port) else at
  }
}

object WiFi {
  /** Whether the run has a network. */
  var on = false
  lateinit var permissions: Permissions
  /** The run's own servers of names, in place of the host's. */
  var servers = emptyList<String>()

  /** The network is gone for now, as in flight mode (`network offline`, simee#6177). */
  @Volatile var offline = false
    private set

  /** The descriptors whose connections going offline ended, until each is closed or made anew. */
  val cut: MutableSet<Int> = java.util.concurrent.ConcurrentHashMap.newKeySet()

  /** Sends one of the system's broadcasts to who registered for it, once there are services to. */
  var announce: (Intent) -> Unit = {}

  /** One who asked for a network or for news of one and hasn't released it. */
  private class Asked(val to: Messenger, val request: NetworkRequest, val matches: Boolean) {
    var told = false
    var unavailable: Runnable? = null
  }

  private val asked = LinkedHashMap<NetworkRequest, Asked>()

  /** java.nio's connections and datagrams don't go through libcore's Os: their natives get the check too. */
  fun wrapNio() {
    val net = Class.forName("sun.nio.ch.Net")
    val datagrams = Class.forName("sun.nio.ch.DatagramChannelImpl")
    fun function(of: Class<*>, name: String) =
      Natives.entry(Natives.declared(of, name).let { checkNotNull(it) { "${of.name}.$name isn't there" } }.toLong())
    val connect = function(net, "connect0(ZLjava/io/FileDescriptor;Ljava/net/InetAddress;I)I")
    val send = function(datagrams, "send0(ZLjava/io/FileDescriptor;JILjava/net/InetAddress;I)I")
    check(Natives.flightNio(net, connect, datagrams, send)) { "java.nio's natives were not replaced" }
  }

  /** Takes the network away or gives it back, and tells everyone who would hear it on a phone. */
  @Synchronized
  fun turn(off: Boolean) {
    if (off == offline) return
    offline = off
    // A network that comes back is another one.
    if (!off) network = numbered(network.get("netId") as Int + 1)
    Natives.flightSockets(off)
    if (Natives.hasLoader) Natives.flightMode(off)
    InetAddress::class.java.getMethod("clearDnsCache").invoke(null)
    if (off) {
      for (fd in Natives.cutSockets()) cut.add(fd)
      for (a in asked.values) if (a.told) {
        a.told = false
        tell(a.to, constant("CALLBACK_LOST"), a.request, network)
      }
    } else {
      for (a in asked.values) if (a.matches) available(a)
      for ((operation, send) in synchronized(pending) { pending.filterKeys { it !in sent }.toList() }) sender.post(send).also { sent += operation }
    }
    announce(Intent(Intent.ACTION_AIRPLANE_MODE_CHANGED).putExtra("state", off))
    broadcasts.forEach(announce)
  }

  private fun available(a: Asked) {
    a.unavailable?.let(Handler(Looper.getMainLooper())::removeCallbacks)
    a.told = true
    tell(a.to, constant("CALLBACK_AVAILABLE"), a.request, network, capabilities(), link())
  }

  /** Trusts the certificates in [folder], a phone's own, which both who checks one for an app and the store it can list them of read. */
  fun trust(folder: File) {
    val system = Class.forName("android.security.net.config.SystemCertificateSource")
    field(Class.forName("android.security.net.config.DirectoryCertificateSource"), "mDir").set(method(system, "getInstance", 0).on(null), folder)
    field(Class.forName("com.android.org.conscrypt.TrustedCertificateStore\$PreloadHolder"), "defaultCaCertsSystemDir").set(null, folder)
  }

  fun may(permission: String) = permissions.check(permission) == PackageManager.PERMISSION_GRANTED

  private fun needs(permission: String) {
    if (!may(permission)) throw SecurityException("ConnectivityService: Neither user ${android.os.Process.myUid()} nor current process has $permission.")
  }

  private const val INTERFACE = "wlan0"
  private fun numbered(id: Int) = Network::class.java.getDeclaredConstructor(Integer.TYPE).apply { isAccessible = true }.newInstance(id)

  @Volatile var network: Network = numbered(100)
    private set

  /** This host's address on its own network, which it is asked for by a socket that sends nothing. */
  private val address: Inet4Address by lazy {
    val os = libcore.io.Libcore.os
    val found = runCatching {
      val fd = os.socket(OsConstants.AF_INET, OsConstants.SOCK_DGRAM, 0)
      try {
        os.connect(fd, InetAddresses.parseNumericAddress("192.0.2.1"), 9)
        (os.getsockname(fd) as InetSocketAddress).address
      } finally {
        os.close(fd)
      }
    }
    (found.getOrNull() ?: InetAddresses.parseNumericAddress("127.0.0.1")) as Inet4Address
  }

  private fun link() =
    LinkProperties().apply {
      setInterfaceName(INTERFACE)
      addLinkAddress(LinkAddress::class.java.getDeclaredConstructor(InetAddress::class.java, Integer.TYPE).apply { isAccessible = true }.newInstance(address, 24))
      addRoute(RouteInfo(IpPrefix(InetAddresses.parseNumericAddress("0.0.0.0"), 0), null, INTERFACE, RouteInfo.RTN_UNICAST))
      if (servers.isNotEmpty()) {
        for (s in servers) addDnsServer(InetAddresses.parseNumericAddress(s))
        return@apply
      }
      // Those the host asks itself.
      val lines = runCatching { File("/etc/resolv.conf").readLines() }.getOrDefault(emptyList())
      for (l in lines) if (l.startsWith("nameserver ")) runCatching { addDnsServer(InetAddresses.parseNumericAddress(l.substring(11).trim())) }
    }

  private fun capabilities() =
    NetworkCapabilities().apply {
      addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
      for (c in
        intArrayOf(
          NetworkCapabilities.NET_CAPABILITY_INTERNET, NetworkCapabilities.NET_CAPABILITY_VALIDATED, NetworkCapabilities.NET_CAPABILITY_NOT_METERED,
          NetworkCapabilities.NET_CAPABILITY_NOT_RESTRICTED, NetworkCapabilities.NET_CAPABILITY_TRUSTED, NetworkCapabilities.NET_CAPABILITY_NOT_VPN,
          NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING, NetworkCapabilities.NET_CAPABILITY_FOREGROUND, NetworkCapabilities.NET_CAPABILITY_NOT_CONGESTED,
          NetworkCapabilities.NET_CAPABILITY_NOT_SUSPENDED, NetworkCapabilities.NET_CAPABILITY_NOT_VCN_MANAGED,
        )) addCapability(c)
    }

  @Suppress("DEPRECATION")
  private fun info(type: Int): NetworkInfo? =
    when (type) {
      ConnectivityManager.TYPE_WIFI ->
        NetworkInfo(type, 0, "WIFI", "").apply {
          setDetailedState(if (offline) NetworkInfo.DetailedState.DISCONNECTED else NetworkInfo.DetailedState.CONNECTED, null, "")
          method(NetworkInfo::class.java, "setIsAvailable", 1).on(this, !offline)
        }
      ConnectivityManager.TYPE_MOBILE -> NetworkInfo(type, 0, "MOBILE", "")
      else -> null
    }

  private fun tell(to: Messenger, what: Int, request: NetworkRequest, vararg more: Parcelable) {
    val message = Message.obtain(null, what)
    message.data = Bundle().apply { for (p in listOf(request, *more)) putParcelable(p.javaClass.simpleName, p) }
    to.send(message)
  }

  private fun constant(name: String) = field(ConnectivityManager::class.java, name).getInt(null)

  /** Who asks for a network, or for news of one, has it at once when it is this one; else, when it said so, hears after a while that there is none. */
  @Synchronized
  private fun ask(a: Array<out Any?>, wanted: NetworkCapabilities?, type: Any, timeout: Int): NetworkRequest {
    val request = request(wanted ?: capabilities(), type)
    val messenger = a.firstNotNullOfOrNull { it as? Messenger } ?: return request
    val matches = wanted == null || method(NetworkCapabilities::class.java, "satisfiedByNetworkCapabilities", 1).on(wanted, capabilities()) as Boolean
    val one = Asked(messenger, request, matches)
    asked[request] = one
    if (matches && !offline) available(one)
    else if (timeout > 0) {
      one.unavailable = Runnable { synchronized(this) { if (!one.told && asked.remove(request) != null) tell(messenger, constant("CALLBACK_UNAVAIL"), request) } }
      Handler(Looper.getMainLooper()).postDelayed(one.unavailable!!, timeout.toLong())
    }
    return request
  }

  /** The PendingIntents waiting to be sent, which releasing one takes back. */
  private val pending = HashMap<PendingIntent, Runnable>()

  /** Those of [pending] that were sent. */
  private val sent = java.util.Collections.newSetFromMap(java.util.WeakHashMap<PendingIntent, Boolean>())

  /** Where they are sent from: a phone's is another process, so the app's threads don't hold it up. */
  private val sender by lazy { Handler(HandlerThread("ConnectivityService").apply { start() }.looper) }

  /** Sends [operation] the network and the request, as soon as the call is over: the one network is there, when it is what was [wanted]. */
  private fun sendWhenThere(wanted: NetworkCapabilities, operation: PendingIntent, type: Any): NetworkRequest {
    val request = request(wanted, type)
    release(operation)
    if (method(NetworkCapabilities::class.java, "satisfiedByNetworkCapabilities", 1).on(wanted, capabilities()) as Boolean) {
      val send = Runnable {
        val news = Intent().putExtra(ConnectivityManager.EXTRA_NETWORK, network).putExtra(ConnectivityManager.EXTRA_NETWORK_REQUEST, request)
        runCatching { operation.send(android.app.ActivityThread.currentApplication(), 0, news) }
      }
      synchronized(pending) { pending[operation] = send }
      if (!offline) sender.post(send).also { sent += operation }
    }
    return request
  }

  private fun release(operation: PendingIntent) {
    synchronized(pending) { pending.remove(operation).also { sent -= operation } }?.let { sender.removeCallbacks(it) }
  }

  private val types: Array<out Any> by lazy { Class.forName("android.net.NetworkRequest\$Type").enumConstants!! }

  private fun typed(name: String) = types.first { it.toString() == name }

  private fun state(answer: () -> Any?): Answer = { _ -> needs("android.permission.ACCESS_NETWORK_STATE"); answer() }

  /** What differs while the network is gone, as the flight mode of a run without one answers (Services.kt). */
  private val gone: Map<String, Answer> =
    mapOf(
      "getActiveNetwork" to state { null },
      "getAllNetworks" to state { arrayOf<Network>() },
      "getNetworkForType" to state { null },
      "getActiveNetworkInfo" to state { null },
      "getNetworkInfoForUid" to state { null },
      "getNetworkCapabilities" to state { null },
      "getLinkProperties" to state { null },
      "getActiveLinkProperties" to state { null },
      "isActiveNetworkMetered" to state { true },
      "isDefaultNetworkActive" to { _ -> false },
    )

  val connectivity: Map<String, Answer> by lazy { there.mapValues { (name, answer) -> { a: Array<out Any?> -> ((if (offline) gone[name] else null) ?: answer)(a) } } }

  private val there: Map<String, Answer> =
    mapOf(
      "getActiveNetwork" to state { network },
      "getAllNetworks" to state { arrayOf(network) },
      "getNetworkForType" to { a -> needs("android.permission.ACCESS_NETWORK_STATE"); network.takeIf { a[0] == 1 } },
      "getActiveNetworkInfo" to state { info(1) },
      "getAllNetworkInfo" to state { arrayOf(info(0), info(1)) },
      "getNetworkInfo" to { a -> needs("android.permission.ACCESS_NETWORK_STATE"); info(a[0] as Int) },
      "getNetworkInfoForUid" to { a -> needs("android.permission.ACCESS_NETWORK_STATE"); info(1).takeIf { a[0] == network } },
      "getNetworkCapabilities" to { a -> needs("android.permission.ACCESS_NETWORK_STATE"); capabilities().takeIf { a[0] == network } },
      "getLinkProperties" to { a -> needs("android.permission.ACCESS_NETWORK_STATE"); link().takeIf { a[0] == network } },
      "getActiveLinkProperties" to state { link() },
      "isActiveNetworkMetered" to state { false },
      "isDefaultNetworkActive" to { _ -> true },
      "isNetworkSupported" to { a -> a[0] == 0 || a[0] == 1 },
      "getRestrictBackgroundStatusByCaller" to state { ConnectivityManager.RESTRICT_BACKGROUND_STATUS_DISABLED },
      "getMultipathPreference" to state { 7 },
      "getProxyForNetwork" to { _ -> null },
      "getGlobalProxy" to { _ -> null },
      "getDefaultRequest" to { _ -> request(NetworkCapabilities().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET), typed("REQUEST")) },
      "requestNetwork" to { a ->
        val type = types[a[2] as Int]
        needs(if (type == typed("REQUEST")) "android.permission.CHANGE_NETWORK_STATE" else "android.permission.ACCESS_NETWORK_STATE")
        ask(a, a[1] as NetworkCapabilities?, type, a[4] as Int)
      },
      "listenForNetwork" to { a ->
        needs("android.permission.ACCESS_NETWORK_STATE")
        ask(a, a[0] as NetworkCapabilities, typed("LISTEN"), 0)
      },
      "releaseNetworkRequest" to { a ->
        synchronized(this) { asked.remove(a[0] as NetworkRequest)?.unavailable?.let(Handler(Looper.getMainLooper())::removeCallbacks) }
        null
      },
      "pendingRequestForNetwork" to { a ->
        needs("android.permission.CHANGE_NETWORK_STATE")
        sendWhenThere(a[0] as NetworkCapabilities, a[1] as PendingIntent, typed("REQUEST"))
      },
      "pendingListenForNetwork" to { a ->
        needs("android.permission.ACCESS_NETWORK_STATE")
        sendWhenThere(a[0] as NetworkCapabilities, a[1] as PendingIntent, typed("LISTEN"))
        null
      },
      "releasePendingNetworkRequest" to { a -> release(a[0] as PendingIntent) },
    )

  val wifi: Map<String, Answer> =
    mapOf(
      "getWifiEnabledState" to { _ -> if (offline) WifiManager.WIFI_STATE_DISABLED else WifiManager.WIFI_STATE_ENABLED },
      "getVerboseLoggingLevel" to { _ -> WifiManager.VERBOSE_LOGGING_LEVEL_DISABLED },
      // Which one it is, only those hear that may know where the phone is.
      "getConnectionInfo" to { _ ->
        WifiInfo::class.java.getDeclaredConstructor().apply { isAccessible = true }.newInstance().apply {
          if (offline) return@apply
          method(WifiInfo::class.java, "setBSSID", 1).on(this, "02:00:00:00:00:00")
          WifiInfo::class.java.getDeclaredMethod("setSupplicantState", SupplicantState::class.java).apply { isAccessible = true }.invoke(this, SupplicantState.COMPLETED)
          method(WifiInfo::class.java, "setInetAddress", 1).on(this, address)
          for ((name, n) in listOf("setLinkSpeed" to 433, "setTxLinkSpeedMbps" to 433, "setRxLinkSpeedMbps" to 433, "setRssi" to -50, "setFrequency" to 5180, "setNetworkId" to -1)) method(WifiInfo::class.java, name, 1).on(this, n)
        }
      },
    )

  /** What the settings say of it, by name. */
  val settings get() = mapOf("airplane_mode_on" to if (offline) "1" else "0", "wifi_on" to if (offline) "0" else "1")

  /** What the phone told everyone last, which who asks later gets. */
  @Suppress("DEPRECATION")
  val broadcasts: List<Intent>
    get() {
      val wifi = if (offline) WifiManager.WIFI_STATE_DISABLED else WifiManager.WIFI_STATE_ENABLED
      val connectivity = Intent(ConnectivityManager.CONNECTIVITY_ACTION).putExtra("networkInfo", info(1)).putExtra("networkType", 1).putExtra("inetCondition", if (offline) 0 else 100)
      if (offline) connectivity.putExtra(ConnectivityManager.EXTRA_NO_CONNECTIVITY, true)
      return listOf(
        connectivity,
        Intent(WifiManager.WIFI_STATE_CHANGED_ACTION).putExtra(WifiManager.EXTRA_WIFI_STATE, wifi)
          .putExtra("previous_wifi_state", if (offline) WifiManager.WIFI_STATE_DISABLING else WifiManager.WIFI_STATE_ENABLING),
        Intent(WifiManager.NETWORK_STATE_CHANGED_ACTION).putExtra("networkInfo", info(1)),
      )
    }
}

/** `DnsResolver`'s questions (NetworkUtils's natives, native/hostapp.c), answered as `getaddrinfo`'s are. */
object Resolver {
  /** The number each raw question came with, which its answer carries. */
  private val numbers = java.util.concurrent.ConcurrentHashMap<FileDescriptor, ByteArray>()

  private fun file(number: Int): FileDescriptor {
    if (WiFi.offline) throw ErrnoException("resNetworkQuery", OsConstants.ENONET)
    if (number < 0) throw ErrnoException("resNetworkQuery", OsConstants.EINVAL)
    return FileDescriptor().apply { set("descriptor", number) }
  }

  /** The network names are asked on: the one there is. */
  @JvmStatic fun network(): Network = WiFi.network

  @JvmStatic fun query(name: String, kind: Int): FileDescriptor = file(Natives.dnsAsk(name, kind))

  /** A whole question as DNS carries it, of which the name and the kind are asked. */
  @JvmStatic
  fun send(message: ByteArray, length: Int): FileDescriptor {
    var at = 12
    val labels = ArrayList<String>()
    while (at < length && message[at].toInt() in 1..63) {
      val size = message[at].toInt()
      if (at + 1 + size > length) break
      labels += String(message, at + 1, size, Charsets.US_ASCII)
      at += 1 + size
    }
    if (length < 12 || at + 2 >= length) throw ErrnoException("resNetworkSend", OsConstants.EINVAL)
    val file = query(labels.joinToString("."), (message[at + 1].toInt() and 0xff shl 8) or (message[at + 2].toInt() and 0xff))
    numbers[file] = message.copyOf(2)
    return file
  }

  @JvmStatic
  fun result(file: FileDescriptor): android.net.DnsResolver.DnsResponse {
    val all = java.io.ByteArrayOutputStream()
    java.io.FileInputStream(file).use { it.copyTo(all) }
    val answer = all.toByteArray()
    val number = numbers.remove(file)
    if (answer.size < 12) throw ErrnoException("resNetworkResult", OsConstants.ETIMEDOUT)
    number?.copyInto(answer)
    return android.net.DnsResolver.DnsResponse::class.java.getConstructor(ByteArray::class.java, Integer.TYPE).newInstance(answer, answer[3].toInt() and 0xf)
  }

  @JvmStatic
  fun cancel(file: FileDescriptor) {
    numbers.remove(file)
    runCatching { libcore.io.Libcore.os.close(file) }
  }
}
