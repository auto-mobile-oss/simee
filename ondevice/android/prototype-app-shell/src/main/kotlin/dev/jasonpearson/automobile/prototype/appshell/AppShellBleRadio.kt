package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeBleRadio
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePermissionOutcome
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePermissionState
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePermissionsSource
import dev.jasonpearson.automobile.protocol.PrototypeBleCodecs
import dev.jasonpearson.automobile.protocol.PrototypeBleSimulator
import dev.jasonpearson.automobile.protocol.PrototypeBleSimulator.Answer
import dev.jasonpearson.automobile.protocol.PrototypeBleUuid
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformEvent
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * One stamped prototype's use of the device's own Bluetooth (#4095), over a [BleStack]. It answers
 * the `ble.*` calls with the results and words [PrototypeBleSimulator] does. A GATT operation
 * outlives the call that started it, so a call the prototype gives up on leaves the link usable; one
 * the peripheral never answers ends the link.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
@Suppress("TooManyFunctions") // One owner of the links, as the simulator is of the simulated ones.
internal class AppShellBleRadio(
  private val stack: BleStack,
  private val permission: PrototypePermissionsSource,
  private val dispatcher: CoroutineDispatcher = Dispatchers.Default,
) : PrototypeBleRadio {
  private data class Key(val device: String, val characteristic: String)

  private class Pending(val operation: BleOperation) {
    val done = CompletableDeferred<BleLinkEvent.Done?>()
  }

  private class Link(val id: String) {
    val up = CompletableDeferred<Boolean>()
    /** What `ble.connect` answers. */
    val ready = CompletableDeferred<Answer>()
    val turn = Mutex()
    var gatt: BleLink? = null
    var pending: Pending? = null
    var services: List<BleRemoteService>? = null
    var gone = false
  }

  private val scope = CoroutineScope(SupervisorJob() + dispatcher)
  // Guards everything below; the stack's callbacks arrive on its own threads.
  private val lock = Any()
  private val links = linkedMapOf<String, Link>()
  private val subscriptions = mutableMapOf<Key, String>()
  private val connectable = mutableMapOf<String, Boolean>()
  private var scans = 0
  private var connection = DISCONNECTED
  private var device = ""
  private var adapter: String? = null
  private var watching: AutoCloseable? = null
  private var closed = false
  private val mutableState by lazy { MutableStateFlow(snapshot()) }
  private val mutableEvents =
    MutableSharedFlow<PlatformEvent>(
      extraBufferCapacity = EVENT_BUFFER,
      onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )

  override val state: StateFlow<JsonObject>
    get() {
      watch()
      return mutableState.asStateFlow()
    }

  override val events: Flow<PlatformEvent> = mutableEvents.asSharedFlow()

  override fun availability(): PlatformAvailability =
    if (stack.supported) PlatformAvailability.Ready
    else PlatformAvailability.Unavailable("hardware_unavailable")

  override suspend fun authorize(name: String): Answer.Failure? {
    if (name == "disconnect" || name == "unsubscribe" || !stack.supported || stack.granted)
      return null
    val outcome = permission.request().first()
    publish()
    return when {
      stack.granted -> null
      outcome == PrototypePermissionOutcome.Busy ->
        Answer.Failure("too_many_in_flight", "Another permission prompt is open")
      outcome == PrototypePermissionOutcome.Cancelled ->
        Answer.Failure("cancelled", "Bluetooth permission prompt cancelled")
      outcome == PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED) -> null
      else -> Answer.Failure(DENIED, "bluetooth_unauthorized")
    }
  }

  override suspend fun call(name: String, args: JsonObject): Answer {
    watch()
    when (adapterState()) {
      "unsupported" -> return unavailable("hardware_unavailable")
      "unauthorized" -> return Answer.Failure(DENIED, "bluetooth_unauthorized")
      "off" -> return unavailable("adapter_off")
    }
    return try {
      when (name) {
        "scan" -> scan(args)
        "connect" -> connect(args.text("device"))
        "disconnect" -> disconnect(args.text("device"))
        "read" -> read(args)
        "write" -> write(args)
        "subscribe" -> subscribe(args)
        "unsubscribe" -> unsubscribe(args)
        else -> Answer.Failure(UNSUPPORTED, "Unknown ble call")
      }
    } catch (refused: Refused) {
      refused.answer
    } catch (revoked: SecurityException) {
      // The permission was taken away between the check and the framework call.
      publish()
      Answer.Failure(DENIED, "bluetooth_unauthorized")
    }
  }

  override fun disconnectAll() {
    synchronized(lock) {
      links.values.toList().forEach { drop(it) }
      connection = DISCONNECTED
      device = ""
    }
    publish()
  }

  override fun session(): PrototypeBleRadio =
    AppShellBleRadio(stack, permission.session(), dispatcher)

  override fun close() {
    disconnectAll()
    synchronized(lock) { closed = true }
    watching?.close()
    watching = null
    scope.cancel()
    permission.close()
  }

  /** Starts to follow the adapter and the permission, once. */
  private fun watch() {
    synchronized(lock) {
      if (closed || watching != null) return
      adapter = adapterState()
      watching = stack.watchAdapter(::adapterChanged)
    }
    scope.launch { permission.changes.collect { publish() } }
  }

  private fun adapterState(): String =
    when {
      !stack.supported -> "unsupported"
      !stack.granted -> "unauthorized"
      !stack.enabled -> "off"
      else -> "on"
    }

  private fun adapterChanged() {
    val next = adapterState()
    val changed =
      synchronized(lock) {
        val changed = next != adapter
        adapter = next
        if (next != "on") {
          links.values.toList().forEach { drop(it) }
          connection = DISCONNECTED
        }
        changed
      }
    publish()
    if (changed) emit("ble.adapter") { put("state", next) }
  }

  private fun snapshot() =
    synchronized(lock) {
      buildJsonObject {
        put("state", adapterState())
        put("scanning", scans > 0)
        put("connection", connection)
        put("device", device)
        put("connected", links.values.count { it.services != null })
      }
    }

  private fun publish() {
    synchronized(lock) { mutableState.value = snapshot() }
  }

  private fun emit(name: String, data: kotlinx.serialization.json.JsonObjectBuilder.() -> Unit) {
    mutableEvents.tryEmit(PlatformEvent(name, buildJsonObject(data)))
  }

  private suspend fun scan(args: JsonObject): Answer {
    val services =
      (args["services"] as? JsonArray)
        ?.map { PrototypeBleUuid.canonical((it as JsonPrimitive).content) }
        .orEmpty()
    val prefix = (args["namePrefix"] as? JsonPrimitive)?.content.orEmpty()
    val duration = (args["durationMs"] as? JsonPrimitive)?.longOrNull ?: DEFAULT_SCAN_MS
    val found = linkedMapOf<String, BleFound>()
    val failed = CompletableDeferred<Unit>()
    val scanner =
      stack.scan(
        services,
        { one ->
          synchronized(lock) {
            // A scan response adds the name its advertisement had no room for.
            val name = one.name.ifEmpty { found[one.id]?.name.orEmpty() }
            val all = (found[one.id]?.services.orEmpty() + one.services).distinct()
            found[one.id] = one.copy(name = name, services = all)
            connectable[one.id] = one.connectable
          }
        },
        { failed.complete(Unit) },
      ) ?: return unavailable("scan_failed")
    synchronized(lock) { scans++ }
    publish()
    try {
      withTimeoutOrNull(duration) { failed.await() }
    } finally {
      scanner.close()
      synchronized(lock) { scans-- }
      publish()
    }
    if (failed.isCompleted) return unavailable("scan_failed")
    val devices =
      synchronized(lock) { found.values.toList() }
        .filter { it.name.startsWith(prefix) }
        .sortedByDescending { it.rssi }
        .take(MAX_FOUND)
    return Answer.Value(
      JsonArray(
        devices.map { one ->
          buildJsonObject {
            put("id", one.id)
            put("name", one.name)
            put("rssi", one.rssi)
            put("connectable", one.connectable)
            put("services", JsonArray(one.services.map(::JsonPrimitive)))
          }
        },
      ),
    )
  }

  private suspend fun connect(id: String): Answer {
    val link =
      synchronized(lock) {
        links[id]
          ?: run {
            if (links.size >= PrototypeBleSimulator.maxConnections)
              failConnect(id, "too_many_connections")
            if (connectable[id] == false) failConnect(id, "connection_failed")
            val link = Link(id)
            link.gatt =
              stack.open(id) { heard(link, it) } ?: failConnect(id, "device_not_found")
            links[id] = link
            device = id
            connection = "connecting"
            scope.launch { establish(link) }
            link
          }
      }
    publish()
    return link.ready.await()
  }

  private fun failConnect(id: String, why: String): Nothing {
    device = id
    connection = "failed"
    publish()
    throw Refused(unavailable(why))
  }

  private suspend fun establish(link: Link) {
    val gatt = checkNotNull(link.gatt)
    val found =
      withTimeoutOrNull(CONNECT_MS) {
        if (!link.up.await()) return@withTimeoutOrNull null
        // A longer MTU is a preference: a peripheral that refuses it still connects.
        operation(link, BleOperation.MTU) { gatt.requestMtu() }
        val discovered = operation(link, BleOperation.DISCOVER) { gatt.discover() }
        if (discovered?.ok == true) gatt.services() else null
      }
    synchronized(lock) {
      if (link.gone) return
      if (found == null) {
        drop(link, unavailable("connection_failed"))
        connection = "failed"
      } else {
        link.services = found
        connection = "connected"
        device = link.id
        link.ready.complete(Answer.Value(describe(link.id, gatt.name, found)))
      }
    }
    publish()
  }

  private fun describe(id: String, name: String, services: List<BleRemoteService>) =
    buildJsonObject {
      put("device", id)
      put("name", name)
      put(
        "services",
        JsonArray(
          services.map { service ->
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

  /** Waits for the link's turn and for the peripheral's answer; null when the link is lost. */
  private suspend fun operation(
    link: Link,
    operation: BleOperation,
    start: () -> Boolean,
  ): BleLinkEvent.Done? =
    link.turn.withLock {
      val pending =
        synchronized(lock) {
          if (link.gone) return@withLock null
          Pending(operation).also { link.pending = it }
        }
      if (!start()) return@withLock BleLinkEvent.Done(operation, ok = false)
      val done = withTimeoutOrNull(OPERATION_MS) { pending.done.await() }
      if (done == null && !pending.done.isCompleted) lost(link)
      done
    }

  /** As [operation], but it finishes even when the call that asked for it ends first. */
  private suspend fun detached(
    link: Link,
    operation: BleOperation,
    start: () -> Boolean,
  ): BleLinkEvent.Done =
    scope.async { operation(link, operation, start) }.await()
      ?: fail(UNAVAILABLE, "not_connected")

  private fun heard(link: Link, event: BleLinkEvent) {
    when (event) {
      BleLinkEvent.Connected -> link.up.complete(true)
      BleLinkEvent.Disconnected -> lost(link)
      is BleLinkEvent.Done ->
        synchronized(lock) {
          link.pending?.takeIf { it.operation == event.operation }?.done?.complete(event)
        }
      is BleLinkEvent.Changed -> changed(link, event)
    }
  }

  private fun changed(link: Link, event: BleLinkEvent.Changed) {
    val codec =
      synchronized(lock) {
        if (link.gone) null else subscriptions[Key(link.id, event.characteristic)]
      } ?: return
    emit("ble.notification") {
      put("device", link.id)
      put("service", event.service)
      put("characteristic", event.characteristic)
      when (val decoded = PrototypeBleCodecs.decode(codec, event.value)) {
        is PrototypeBleCodecs.Result.Ok -> put("value", decoded.value)
        is PrototypeBleCodecs.Result.Failure -> put("error", "decode_${decoded.error.wireValue}")
      }
    }
  }

  /** The link ended though the prototype did not ask it to. */
  private fun lost(link: Link) {
    val wasUp =
      synchronized(lock) {
        if (link.gone) return
        val wasUp = link.services != null
        drop(link, unavailable("connection_failed"))
        connection = if (wasUp) DISCONNECTED else "failed"
        device = link.id
        wasUp
      }
    publish()
    if (wasUp)
      emit("ble.connection") {
        put("device", link.id)
        put("connection", DISCONNECTED)
      }
  }

  /** Called with [lock] held. */
  private fun drop(link: Link, pending: Answer = unavailable("not_connected")) {
    if (link.gone) return
    link.gone = true
    links.remove(link.id)
    subscriptions.keys.removeAll { it.device == link.id }
    link.up.complete(false)
    link.ready.complete(pending)
    link.pending?.done?.complete(null)
    link.gatt?.close()
  }

  private fun disconnect(id: String): Answer {
    synchronized(lock) {
      links[id]?.let {
        drop(it)
        connection = DISCONNECTED
        device = id
      }
    }
    publish()
    return Answer.Value(
      buildJsonObject {
        put("device", id)
        put("connection", DISCONNECTED)
      },
    )
  }

  private class Target(
    val link: Link,
    val gatt: BleLink,
    val service: String,
    val characteristic: BleRemoteCharacteristic,
  ) {
    val key = Key(link.id, characteristic.uuid)

    fun has(vararg properties: String) = properties.any(characteristic.properties::contains)

    fun json() = buildJsonObject {
      put("device", link.id)
      put("service", service)
      put("characteristic", characteristic.uuid)
    }
  }

  /** The characteristic a call names, on a connected device. */
  private fun target(args: JsonObject): Target =
    synchronized(lock) {
      val link = links[args.text("device")]
      val services = link?.services ?: fail(UNAVAILABLE, "not_connected")
      val uuid = PrototypeBleUuid.canonical(args.text("service"))
      val named = services.filter { it.uuid == uuid }
      if (named.isEmpty()) fail(INVALID_ARGS, "service_not_found")
      val wanted = PrototypeBleUuid.canonical(args.text("characteristic"))
      val characteristic =
        named.flatMap { it.characteristics }.firstOrNull { it.uuid == wanted }
          ?: fail(INVALID_ARGS, "characteristic_not_found")
      Target(link, checkNotNull(link.gatt), uuid, characteristic)
    }

  private suspend fun read(args: JsonObject): Answer {
    val target = target(args)
    if (!target.has("read")) fail(UNSUPPORTED, "not_readable")
    val done =
      detached(target.link, BleOperation.READ) {
        target.gatt.read(target.service, target.characteristic.uuid)
      }
    if (!done.ok) fail(PLATFORM, "read_failed")
    return when (val decoded = PrototypeBleCodecs.decode(args.text("decode"), done.value)) {
      is PrototypeBleCodecs.Result.Ok -> Answer.Value(decoded.value)
      is PrototypeBleCodecs.Result.Failure ->
        fail(PLATFORM, "decode_${decoded.error.wireValue}")
    }
  }

  private suspend fun write(args: JsonObject): Answer {
    val target = target(args)
    val response = (args["withResponse"] as? JsonPrimitive)?.booleanOrNull ?: true
    if (!target.has(if (response) "write" else "write_no_response"))
      fail(UNSUPPORTED, "not_writable")
    val value =
      when (
        val encoded = PrototypeBleCodecs.encode(args.text("encode"), args.getValue("value"))
      ) {
        is PrototypeBleCodecs.Result.Ok -> encoded.value
        is PrototypeBleCodecs.Result.Failure ->
          fail(INVALID_ARGS, "encode_${encoded.error.wireValue}")
      }
    // Without a response there is no long write: the peripheral would get the start of it.
    if (!response && value.size > target.gatt.mtu - ATT_HEADER) fail(INVALID_ARGS, "encode_length")
    val done =
      detached(target.link, BleOperation.WRITE) {
        target.gatt.write(target.service, target.characteristic.uuid, value, response)
      }
    if (!done.ok) fail(PLATFORM, "write_failed")
    return Answer.Value(buildJsonObject { put("bytes", value.size) })
  }

  private suspend fun subscribe(args: JsonObject): Answer {
    val target = target(args)
    if (!target.has("notify", "indicate")) fail(UNSUPPORTED, "not_notifiable")
    val before =
      synchronized(lock) {
        if (
          target.key !in subscriptions &&
            subscriptions.size >= PrototypeBleSimulator.maxSubscriptions
        )
          fail(UNAVAILABLE, "too_many_subscriptions")
        // Before the peripheral is asked: its first value may beat its answer.
        subscriptions.put(target.key, args.text("decode"))
      }
    if (before == null) {
      var ok = false
      try {
        ok = notify(target, on = true).ok
      } finally {
        if (!ok) synchronized(lock) { subscriptions.remove(target.key) }
      }
      if (!ok) fail(PLATFORM, "subscribe_failed")
    }
    return Answer.Value(target.json())
  }

  private suspend fun unsubscribe(args: JsonObject): Answer {
    val target = target(args)
    val was = synchronized(lock) { subscriptions.remove(target.key) }
    if (was != null) notify(target, on = false)
    return Answer.Value(target.json())
  }

  private suspend fun notify(target: Target, on: Boolean) =
    detached(target.link, BleOperation.NOTIFY) {
      target.gatt.notify(
        target.service,
        target.characteristic.uuid,
        on,
        indicate = !target.has("notify"),
      )
    }

  private class Refused(val answer: Answer) : RuntimeException(null, null, false, false)

  private fun fail(code: String, reason: String): Nothing =
    throw Refused(Answer.Failure(code, reason))

  private fun unavailable(reason: String) = Answer.Failure(UNAVAILABLE, reason)

  private fun JsonObject.text(key: String): String = (getValue(key) as JsonPrimitive).content

  private companion object {
    const val DEFAULT_SCAN_MS = 2_000L
    /** Both under a call's default deadline, so a failure says what failed. */
    const val CONNECT_MS = 8_000L
    const val OPERATION_MS = 7_000L
    const val MAX_FOUND = 32
    const val ATT_HEADER = 3
    const val EVENT_BUFFER = 64
    const val DISCONNECTED = "disconnected"
    const val UNAVAILABLE = "unavailable"
    const val UNSUPPORTED = "unsupported"
    const val INVALID_ARGS = "invalid_args"
    const val PLATFORM = "platform_error"
    const val DENIED = "permission_denied"
  }
}
