package dev.jasonpearson.automobile.prototype.appshell

/**
 * The Bluetooth Low Energy calls [AppShellBleRadio] makes, so its links, limits and words are tested
 * with no radio. [AndroidBleStack] is the framework's. UUIDs are spelled as
 * `PrototypeBleUuid.canonical` spells them, and listeners may be called from any thread.
 */
internal interface BleStack {
  /** The device has a BLE radio, on an Android that can grant it, and the app declares it. */
  val supported: Boolean

  val enabled: Boolean

  /** Both "Nearby devices" permissions. */
  val granted: Boolean

  /** [changed] runs when the adapter turns on or off. */
  fun watchAdapter(changed: () -> Unit): AutoCloseable

  /**
   * Scans until closed, for advertisements of any of [services] (all of them when empty). Null when
   * no scan could start; [failed] when the system ends one that had.
   */
  fun scan(services: List<String>, found: (BleFound) -> Unit, failed: () -> Unit): AutoCloseable?

  /** Starts to connect. Null when [device] can't name one. */
  fun open(device: String, listener: (BleLinkEvent) -> Unit): BleLink?
}

internal data class BleFound(
  val id: String,
  val name: String,
  val rssi: Int,
  val connectable: Boolean,
  val services: List<String>,
)

internal data class BleRemoteCharacteristic(val uuid: String, val properties: List<String>)

internal data class BleRemoteService(
  val uuid: String,
  val characteristics: List<BleRemoteCharacteristic>,
)

/** The GATT operations that answer later, one at a time on a link. */
internal enum class BleOperation {
  MTU,
  DISCOVER,
  READ,
  WRITE,
  NOTIFY,
}

internal sealed interface BleLinkEvent {
  data object Connected : BleLinkEvent

  /** Also a connection that never came up. */
  data object Disconnected : BleLinkEvent

  class Done(
    val operation: BleOperation,
    val ok: Boolean,
    val value: ByteArray = ByteArray(0),
  ) : BleLinkEvent

  class Changed(val service: String, val characteristic: String, val value: ByteArray) :
    BleLinkEvent
}

/** One connection. An operation returns false when it did not start, and then no `Done` follows. */
internal interface BleLink {
  val name: String
  val mtu: Int

  fun requestMtu(): Boolean

  fun discover(): Boolean

  /** What [discover] found. */
  fun services(): List<BleRemoteService>

  fun read(service: String, characteristic: String): Boolean

  fun write(service: String, characteristic: String, value: ByteArray, response: Boolean): Boolean

  /** Turns notifications, or indications, on or off at both ends. */
  fun notify(service: String, characteristic: String, on: Boolean, indicate: Boolean): Boolean

  fun close()
}
