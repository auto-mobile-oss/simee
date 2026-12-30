package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The Bluetooth Low Energy peripherals a host describes to one prototype (#4095): what a scan finds,
 * what the `ble.*` calls answer, and `/platform/ble`. No radio, clock or thread: the platform module
 * around it waits out a scan and delivers the events. `PrototypeBleSimulator.swift` is its twin, and
 * both replay `ble/simulator.json`. Every member may be called from any thread.
 */
class PrototypeBleSimulator {
  /** A call's answer: a value, or one of the contract's error codes with a reason as its message. */
  sealed interface Answer {
    data class Value(val value: JsonElement) : Answer

    data class Failure(val code: String, val reason: String) : Answer
  }

  private data class Subscription(val device: String, val characteristic: String)

  private class Refused(val answer: Answer.Failure) : RuntimeException(answer.reason, null, false, false)

  private var adapter: String? = null
  private var peripherals = emptyList<PrototypeBlePeripheral>()
  private val values = mutableMapOf<Subscription, ByteArray>()
  private val connected = linkedSetOf<String>()
  private val subscriptions = mutableMapOf<Subscription, String>()
  private val scans = mutableSetOf<Int>()
  private var nextScan = 0
  private var connection = DISCONNECTED
  private var device = ""

  /** Whether a host described an adapter; until then the module answers for the device's own. */
  val simulating: Boolean
    @Synchronized get() = adapter != null

  /** `/platform/ble`. */
  val state: JsonObject
    @Synchronized
    get() = buildJsonObject {
      put("state", adapter ?: "unsupported")
      put("scanning", scans.isNotEmpty())
      put("connection", connection)
      put("device", device)
      put("connected", connected.size)
    }

  /**
   * Takes a host's event, or refuses it with [IllegalArgumentException] and changes nothing. Returns
   * the data to deliver, or null when the prototype would not hear of it: `{}`, or a notification
   * nothing subscribed to, which still sets the value a read returns.
   */
  @Synchronized
  fun simulate(event: String, data: JsonObject): JsonObject? =
    when (val read = PrototypeBleEvents.read(event, data)) {
      PrototypeBleEvent.Clear -> {
        clear()
        null
      }
      is PrototypeBleEvent.Adapter -> adapter(read)
      is PrototypeBleEvent.Notification -> notification(read)
      is PrototypeBleEvent.Lost -> {
        peripheral(read.device)
        if (read.device !in connected) throw PrototypeBleRefusal("${read.device} is not connected")
        disconnect(read.device)
        linkOf(read.device)
      }
    }

  /** Forgets everything the host described, and every link and subscription with it. */
  @Synchronized
  fun clear() {
    adapter = null
    peripherals = emptyList()
    values.clear()
    connected.clear()
    subscriptions.clear()
    scans.clear()
    connection = DISCONNECTED
    device = ""
  }

  /** A scan has started: `scanning` holds until [endScan] is given the number this returns. */
  @Synchronized
  fun beginScan(): Int = nextScan++.also { scans += it }

  @Synchronized
  fun endScan(scan: Int) {
    scans -= scan
  }

  /** Answers `ble.<name>`; a scan answers at once with what it would have found. */
  @Synchronized
  fun call(name: String, args: JsonObject): Answer =
    try {
      Answer.Value(answer(name, args))
    } catch (refused: Refused) {
      refused.answer
    }

  private fun answer(name: String, args: JsonObject): JsonElement {
    when (adapter) {
      null -> fail(UNAVAILABLE, "hardware_unavailable")
      "off" -> fail(UNAVAILABLE, "adapter_off")
      "unauthorized" -> fail("permission_denied", "bluetooth_unauthorized")
    }
    return when (name) {
      "scan" -> scan(args)
      "connect" -> connect(args.text("device"))
      "disconnect" -> args.text("device").let {
        if (it in connected) disconnect(it)
        linkOf(it)
      }
      "read" -> read(args)
      "write" -> write(args)
      "subscribe" -> subscribe(args)
      "unsubscribe" -> target(args).let {
        subscriptions -= it.key
        it.json()
      }
      else -> fail(UNSUPPORTED, "Unknown ble call")
    }
  }

  private fun adapter(event: PrototypeBleEvent.Adapter): JsonObject {
    val next = event.state ?: "on"
    if (event.peripherals != null) {
      dropLinks()
      connection = DISCONNECTED
      device = ""
      peripherals = event.peripherals
      values.clear()
      for (one in peripherals) for (service in one.services) for (it in service.characteristics)
        values[Subscription(one.id, it.uuid)] = it.value
    }
    if (next != "on") dropLinks()
    adapter = next
    return buildJsonObject { put("state", next) }
  }

  private fun dropLinks() {
    connected.clear()
    subscriptions.clear()
    connection = DISCONNECTED
  }

  private fun notification(event: PrototypeBleEvent.Notification): JsonObject? {
    val service =
      peripheral(event.device).services.firstOrNull { service ->
        service.characteristics.any { it.uuid == event.characteristic }
      }
        ?: throw PrototypeBleRefusal(
          "${event.device} has no characteristic ${event.characteristic}",
        )
    val key = Subscription(event.device, event.characteristic)
    values[key] = event.value
    val codec = subscriptions[key] ?: return null
    return buildJsonObject {
      put("device", event.device)
      put("service", service.uuid)
      put("characteristic", event.characteristic)
      when (val decoded = PrototypeBleCodecs.decode(codec, event.value)) {
        is PrototypeBleCodecs.Result.Ok -> put("value", decoded.value)
        is PrototypeBleCodecs.Result.Failure -> put("error", "decode_${decoded.error.wireValue}")
      }
    }
  }

  private fun peripheral(id: String): PrototypeBlePeripheral {
    if (adapter == null)
      throw PrototypeBleRefusal(
        "no simulated Bluetooth adapter: send ble.adapter with peripherals first",
      )
    return peripherals.firstOrNull { it.id == id }
      ?: throw PrototypeBleRefusal("no simulated peripheral $id")
  }

  private fun scan(args: JsonObject): JsonElement {
    val services =
      (args["services"] as? JsonArray)?.map {
        PrototypeBleUuid.canonical((it as JsonPrimitive).content)
      }
    val prefix = (args["namePrefix"] as? JsonPrimitive)?.content.orEmpty()
    return JsonArray(
      peripherals
        .filter { it.name.startsWith(prefix) }
        .filter { one -> services == null || one.services.any { it.uuid in services } }
        .sortedByDescending { it.rssi }
        .map { one ->
          buildJsonObject {
            put("id", one.id)
            put("name", one.name)
            put("rssi", one.rssi)
            put("connectable", one.connectable)
            put("services", JsonArray(one.services.map { JsonPrimitive(it.uuid) }))
          }
        },
    )
  }

  private fun connect(id: String): JsonElement {
    val found = peripherals.firstOrNull { it.id == id }
    if (id !in connected) {
      val refused =
        when {
          found == null -> "device_not_found"
          !found.connectable -> "connection_failed"
          connected.size >= PrototypeBleEvents.limit("CONNECTIONS") -> "too_many_connections"
          else -> null
        }
      device = id
      connection = if (refused == null) "connected" else "failed"
      if (refused != null) fail(UNAVAILABLE, refused)
      connected += id
    }
    return describe(checkNotNull(found))
  }

  private fun describe(one: PrototypeBlePeripheral) = buildJsonObject {
    put("device", one.id)
    put("name", one.name)
    put(
      "services",
      JsonArray(
        one.services.map { service ->
          buildJsonObject {
            put("uuid", service.uuid)
            put(
              "characteristics",
              JsonArray(
                service.characteristics.map {
                  buildJsonObject {
                    put("uuid", it.uuid)
                    put("properties", JsonArray(it.properties.map(::JsonPrimitive)))
                  }
                },
              ),
            )
          }
        },
      ),
    )
  }

  private fun disconnect(id: String) {
    connected -= id
    subscriptions.keys.removeAll { it.device == id }
    connection = DISCONNECTED
    device = id
  }

  private fun linkOf(id: String) = buildJsonObject {
    put("device", id)
    put("connection", DISCONNECTED)
  }

  private class Target(
    val key: Subscription,
    val service: String,
    val characteristic: PrototypeBleCharacteristic,
  ) {
    fun json() = buildJsonObject {
      put("device", key.device)
      put("service", service)
      put("characteristic", characteristic.uuid)
    }

    fun has(vararg properties: String) = properties.any(characteristic.properties::contains)
  }

  /** The characteristic a call names, on a connected device. */
  private fun target(args: JsonObject): Target {
    val id = args.text("device")
    if (id !in connected) fail(UNAVAILABLE, "not_connected")
    val service =
      PrototypeBleUuid.canonical(args.text("service")).let { uuid ->
        peripherals.first { it.id == id }.services.firstOrNull { it.uuid == uuid }
      } ?: fail(INVALID_ARGS, "service_not_found")
    val characteristic =
      PrototypeBleUuid.canonical(args.text("characteristic")).let { uuid ->
        service.characteristics.firstOrNull { it.uuid == uuid }
      } ?: fail(INVALID_ARGS, "characteristic_not_found")
    return Target(Subscription(id, characteristic.uuid), service.uuid, characteristic)
  }

  private fun read(args: JsonObject): JsonElement {
    val target = target(args)
    if (!target.has("read")) fail(UNSUPPORTED, "not_readable")
    return when (
      val decoded = PrototypeBleCodecs.decode(args.text("decode"), values.getValue(target.key))
    ) {
      is PrototypeBleCodecs.Result.Ok -> decoded.value
      is PrototypeBleCodecs.Result.Failure ->
        fail("platform_error", "decode_${decoded.error.wireValue}")
    }
  }

  private fun write(args: JsonObject): JsonElement {
    val target = target(args)
    val acknowledged = (args["withResponse"] as? JsonPrimitive)?.booleanOrNull ?: true
    if (!target.has(if (acknowledged) "write" else "write_no_response"))
      fail(UNSUPPORTED, "not_writable")
    return when (
      val encoded = PrototypeBleCodecs.encode(args.text("encode"), args.getValue("value"))
    ) {
      is PrototypeBleCodecs.Result.Ok -> {
        values[target.key] = encoded.value
        buildJsonObject { put("bytes", encoded.value.size) }
      }
      is PrototypeBleCodecs.Result.Failure ->
        fail(INVALID_ARGS, "encode_${encoded.error.wireValue}")
    }
  }

  private fun subscribe(args: JsonObject): JsonElement {
    val target = target(args)
    if (!target.has("notify", "indicate")) fail(UNSUPPORTED, "not_notifiable")
    if (
      target.key !in subscriptions &&
        subscriptions.size >= PrototypeBleEvents.limit("SUBSCRIPTIONS")
    )
      fail(UNAVAILABLE, "too_many_subscriptions")
    subscriptions[target.key] = args.text("decode")
    return target.json()
  }

  private fun JsonObject.text(key: String): String = (getValue(key) as JsonPrimitive).content

  private fun fail(code: String, reason: String): Nothing =
    throw Refused(Answer.Failure(code, reason))

  companion object {
    /** The most links one prototype holds at once, real or simulated. */
    val maxConnections: Int
      get() = PrototypeBleEvents.limit("CONNECTIONS")

    /** The most characteristics one prototype listens to at once. */
    val maxSubscriptions: Int
      get() = PrototypeBleEvents.limit("SUBSCRIPTIONS")

    private const val DISCONNECTED = "disconnected"
    private const val UNAVAILABLE = "unavailable"
    private const val UNSUPPORTED = "unsupported"
    private const val INVALID_ARGS = "invalid_args"
  }
}
