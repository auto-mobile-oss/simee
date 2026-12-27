package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonPrimitive

/** Bluetooth UUIDs as `ble.*` calls and simulated peripherals write them (#4095). */
internal object PrototypeBleUuid {
  private const val BASE = "-0000-1000-8000-00805f9b34fb"

  fun valid(text: String): Boolean =
    PrototypeSpecContract.patterns.getValue("bleUuid").containsMatchIn(text)

  /** One spelling per UUID: `180d` for a 16-bit one, else all 128 bits, in lower case. */
  fun canonical(text: String): String {
    val lower = text.lowercase()
    val full =
      when (lower.length) {
        4 -> "0000$lower$BASE"
        8 -> "$lower$BASE"
        else -> lower
      }
    return if (full.startsWith("0000") && full.endsWith(BASE)) full.substring(4, 8) else full
  }
}

internal data class PrototypeBleCharacteristic(
  val uuid: String,
  val properties: List<String>,
  val value: ByteArray,
)

internal data class PrototypeBleService(
  val uuid: String,
  val characteristics: List<PrototypeBleCharacteristic>,
)

internal data class PrototypeBlePeripheral(
  val id: String,
  val name: String,
  val rssi: Int,
  val connectable: Boolean,
  val services: List<PrototypeBleService>,
)

/** What a host's `ble.*` event asks for, once its data has been read. */
internal sealed interface PrototypeBleEvent {
  /** `{}`: back to the device's own Bluetooth. */
  data object Clear : PrototypeBleEvent

  data class Adapter(val state: String?, val peripherals: List<PrototypeBlePeripheral>?) :
    PrototypeBleEvent

  data class Notification(
    val device: String,
    val characteristic: String,
    val value: ByteArray,
  ) : PrototypeBleEvent

  data class Lost(val device: String) : PrototypeBleEvent
}

internal class PrototypeBleRefusal(override val message: String) : IllegalArgumentException(message)

/**
 * Reads a host's simulated `ble.*` events (#4095). `PrototypeBleEvents.swift` and the host's `ble.rs`
 * are its twins: all three replay `ble/events.json` and refuse with the same words.
 */
internal object PrototypeBleEvents {
  private val PROPERTIES = listOf("read", "write", "write_no_response", "notify", "indicate")
  private val STATES = setOf("on", "off", "unauthorized")
  private const val MAX_ID = 64
  private const val MAX_NAME_BYTES = 29
  private const val DEFAULT_RSSI = -60

  fun limit(name: String): Int =
    PrototypeSpecContract.limits.getValue("MAX_PROTOTYPE_BLE_$name").jsonPrimitive.int

  /** Throws [PrototypeBleRefusal] for data the event does not take. */
  fun read(event: String, data: JsonObject): PrototypeBleEvent =
    when (event) {
      "ble.adapter" -> adapter(data)
      "ble.notification" -> {
        data.takes(event, "characteristic", "device", "value")
        PrototypeBleEvent.Notification(
          id(data["device"], "device"),
          uuid(data["characteristic"], "characteristic"),
          bytes(data["value"], "value"),
        )
      }
      "ble.connection" -> {
        data.takes(event, "connection", "device")
        val device = id(data["device"], "device")
        if (data["connection"].text() != "disconnected")
          refuse("connection must be disconnected")
        PrototypeBleEvent.Lost(device)
      }
      else -> refuse("$event can't be simulated")
    }

  private fun adapter(data: JsonObject): PrototypeBleEvent {
    if (data.isEmpty()) return PrototypeBleEvent.Clear
    data.takes("ble.adapter", "peripherals", "state")
    val state = data["state"]?.let {
      it.text()?.takeIf(STATES::contains) ?: refuse("state must be on, off or unauthorized")
    }
    val seen = mutableSetOf<String>()
    val peripherals =
      data["peripherals"]?.let { list ->
        items(list, "peripherals", limit("PERIPHERALS")) { value, path ->
          peripheral(value, path, seen)
        }
      }
    return PrototypeBleEvent.Adapter(state, peripherals)
  }

  private fun peripheral(
    value: JsonElement,
    path: String,
    seen: MutableSet<String>,
  ): PrototypeBlePeripheral {
    val fields = fields(value, path)
    fields.takes(path, "connectable", "id", "name", "rssi", "services")
    val id = id(fields["id"], "$path.id")
    if (!seen.add(id)) refuse("$path.id is given twice")
    val name = fields["name"].text()
    if (name == null || name.toByteArray(Charsets.UTF_8).size !in 1..MAX_NAME_BYTES)
      refuse("$path.name must be 1 to $MAX_NAME_BYTES bytes")
    val rssi = fields["rssi"]?.let {
      it.number()?.takeIf { value -> value == Math.rint(value) && value in -127.0..20.0 }?.toInt()
        ?: refuse("$path.rssi must be a whole number from -127 to 20")
    }
    val connectable = fields["connectable"]?.let {
      (it as? JsonPrimitive)?.takeUnless(JsonPrimitive::isString)?.booleanOrNull
        ?: refuse("$path.connectable must be true or false")
    }
    val services = mutableSetOf<String>()
    val characteristics = mutableSetOf<String>()
    return PrototypeBlePeripheral(
      id,
      name,
      rssi ?: DEFAULT_RSSI,
      connectable ?: true,
      fields["services"]
        ?.let { list ->
          items(list, "$path.services", limit("SERVICES")) { service, at ->
            service(service, at, services, characteristics)
          }
        }
        .orEmpty(),
    )
  }

  private fun service(
    value: JsonElement,
    path: String,
    services: MutableSet<String>,
    characteristics: MutableSet<String>,
  ): PrototypeBleService {
    val fields = fields(value, path)
    fields.takes(path, "characteristics", "uuid")
    val uuid = uuid(fields["uuid"], "$path.uuid")
    if (!services.add(uuid)) refuse("$path.uuid is given twice")
    return PrototypeBleService(
      uuid,
      fields["characteristics"]
        ?.let { list ->
          items(list, "$path.characteristics", limit("CHARACTERISTICS")) { one, at ->
            characteristic(one, at, characteristics)
          }
        }
        .orEmpty(),
    )
  }

  private fun characteristic(
    value: JsonElement,
    path: String,
    seen: MutableSet<String>,
  ): PrototypeBleCharacteristic {
    val fields = fields(value, path)
    fields.takes(path, "properties", "uuid", "value")
    val uuid = uuid(fields["uuid"], "$path.uuid")
    if (!seen.add(uuid)) refuse("$path.uuid is given twice")
    val named = (fields["properties"] as? JsonArray).orEmpty().map { it.text() }
    if (named.isEmpty() || named.any { it == null || it !in PROPERTIES })
      refuse("$path.properties must name some of ${PROPERTIES.joinToString()}")
    return PrototypeBleCharacteristic(
      uuid,
      PROPERTIES.filter(named::contains),
      fields["value"]?.let { bytes(it, "$path.value") } ?: ByteArray(0),
    )
  }

  private fun id(value: JsonElement?, path: String): String =
    value.text()?.takeIf { it.length in 1..MAX_ID }
      ?: refuse("$path must be 1 to $MAX_ID characters")

  private fun uuid(value: JsonElement?, path: String): String =
    value.text()?.takeIf(PrototypeBleUuid::valid)?.let(PrototypeBleUuid::canonical)
      ?: refuse("$path must be a UUID of 4 or 8 hex digits, or 8-4-4-4-12")

  private fun bytes(value: JsonElement?, path: String): ByteArray {
    val read = value?.let { PrototypeBleCodecs.encode("hex", it) }
    return (read as? PrototypeBleCodecs.Result.Ok)?.value
      ?: refuse("$path must be hex, at most ${PrototypeBleCodecs.MAX_VALUE_BYTES} bytes")
  }

  private fun <T> items(
    value: JsonElement,
    path: String,
    most: Int,
    read: (JsonElement, String) -> T,
  ): List<T> {
    val list = value as? JsonArray
    if (list == null || list.size > most) refuse("$path must be a list of at most $most")
    return list.mapIndexed { index, item -> read(item, "$path[$index]") }
  }

  private fun fields(value: JsonElement, path: String): JsonObject =
    value as? JsonObject ?: refuse("$path must be an object")

  private fun JsonObject.takes(path: String, vararg known: String) {
    val unknown = (keys - known.toSet()).sorted()
    if (unknown.isNotEmpty())
      refuse("$path has no ${unknown.joinToString()}; it takes ${known.joinToString()}")
  }

  private fun JsonElement?.text(): String? =
    (this as? JsonPrimitive)?.takeIf(JsonPrimitive::isString)?.content

  private fun JsonElement.number(): Double? =
    (this as? JsonPrimitive)?.takeUnless(JsonPrimitive::isString)?.doubleOrNull

  private fun refuse(why: String): Nothing = throw PrototypeBleRefusal(why)
}
