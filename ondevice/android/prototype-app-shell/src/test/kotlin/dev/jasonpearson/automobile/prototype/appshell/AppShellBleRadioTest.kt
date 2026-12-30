package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.ctrlproxy.prototype.FakePrototypePermissionsSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePermissionState
import dev.jasonpearson.automobile.protocol.PrototypeBleSimulator.Answer
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformEvent
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private class FakeLink(private val listener: (BleLinkEvent) -> Unit) : BleLink {
  override val name = "Strap"
  override var mtu = 23
  val calls = mutableListOf<String>()
  var closed = false
  /** Operations the peripheral answers at once; the others wait for [answer]. */
  val silent = mutableSetOf<BleOperation>()
  var ok = true
  var value = byteArrayOf(0x5a)
  var remote =
    listOf(
      BleRemoteService("180d", listOf(BleRemoteCharacteristic("2a37", listOf("notify")))),
      BleRemoteService(
        "180f",
        listOf(BleRemoteCharacteristic("2a19", listOf("read", "write", "write_no_response"))),
      ),
    )

  fun send(event: BleLinkEvent) = listener(event)

  fun answer(operation: BleOperation, ok: Boolean = this.ok) =
    send(BleLinkEvent.Done(operation, ok, if (operation == BleOperation.READ) value else byteArrayOf()))

  private fun start(operation: BleOperation, call: String): Boolean {
    calls += call
    if (operation !in silent) answer(operation)
    return true
  }

  override fun requestMtu() = start(BleOperation.MTU, "mtu")

  override fun discover() = start(BleOperation.DISCOVER, "discover")

  override fun services() = remote

  override fun read(service: String, characteristic: String) =
    start(BleOperation.READ, "read $service $characteristic")

  override fun write(
    service: String,
    characteristic: String,
    value: ByteArray,
    response: Boolean,
  ) = start(BleOperation.WRITE, "write $characteristic ${value.size} $response")

  override fun notify(service: String, characteristic: String, on: Boolean, indicate: Boolean) =
    start(BleOperation.NOTIFY, "notify $characteristic $on $indicate")

  override fun close() {
    closed = true
  }
}

private class FakeStack : BleStack {
  override var supported = true
  override var enabled = true
  override var granted = true
  var adapterListener: (() -> Unit)? = null
  var advertisements = emptyList<BleFound>()
  var scanning = 0
  var scannable = true
  var filtered: List<String>? = null
  val links = mutableListOf<FakeLink>()
  /** Whether a new link comes up by itself. */
  var answers = true
  var silent = emptySet<BleOperation>()

  override fun watchAdapter(changed: () -> Unit): AutoCloseable {
    adapterListener = changed
    return AutoCloseable { adapterListener = null }
  }

  override fun scan(
    services: List<String>,
    found: (BleFound) -> Unit,
    failed: () -> Unit,
  ): AutoCloseable? {
    if (!scannable) return null
    filtered = services
    scanning++
    advertisements.forEach(found)
    return AutoCloseable { scanning-- }
  }

  override fun open(device: String, listener: (BleLinkEvent) -> Unit): BleLink? {
    if (device == "nonsense") return null
    return FakeLink(listener).also {
      it.silent += silent
      links += it
      if (answers) it.send(BleLinkEvent.Connected)
    }
  }
}

@OptIn(ExperimentalCoroutinesApi::class, InternalAutoMobilePrototypeApi::class)
class AppShellBleRadioTest {
  private val stack = FakeStack()
  private val permission = FakePrototypePermissionsSource()
  private val events = mutableListOf<PlatformEvent>()

  private fun TestScope.radio(): AppShellBleRadio {
    val radio = AppShellBleRadio(stack, permission, StandardTestDispatcher(testScheduler))
    radio.state
    backgroundScope.launch { radio.events.collect { events += it } }
    runCurrent()
    return radio
  }

  private fun args(text: String) = Json.parseToJsonElement(text).jsonObject

  private fun AppShellBleRadio.field(name: String) = state.value.getValue(name).jsonPrimitive.content

  private fun value(answer: Answer): JsonElement = (answer as Answer.Value).value

  private fun refused(answer: Answer) = (answer as Answer.Failure).let { "${it.code} ${it.reason}" }

  private val battery = """{"device":"A","service":"180F","characteristic":"2A19""""
  private val heart = """{"device":"A","service":"180d","characteristic":"2a37""""

  private suspend fun TestScope.connect(radio: AppShellBleRadio): FakeLink {
    value(radio.call("connect", args("""{"device":"A"}""")))
    return stack.links.last()
  }

  @Test
  fun `a scan answers after its time with the strongest first`() = runTest {
    val radio = radio()
    stack.advertisements =
      listOf(
        BleFound("A", "Strap", -70, true, listOf("180d")),
        BleFound("B", "Strap two", -40, false, emptyList()),
        BleFound("C", "Lamp", -10, true, emptyList()),
        // A later advertisement without the name keeps it.
        BleFound("A", "", -60, true, listOf("180f")),
      )
    val scan = async {
      radio.call("scan", args("""{"services":["180D"],"namePrefix":"Strap","durationMs":1000}"""))
    }
    advanceTimeBy(999)
    runCurrent()
    assertEquals("true", radio.field("scanning"))
    assertEquals(listOf("180d"), stack.filtered)
    advanceTimeBy(2)
    val found = value(scan.await()).jsonArray.map { it.jsonObject }
    assertEquals(listOf("B", "A"), found.map { it.getValue("id").jsonPrimitive.content })
    assertEquals("-60", found[1].getValue("rssi").jsonPrimitive.content)
    assertEquals("""["180d","180f"]""", found[1].getValue("services").toString())
    assertEquals("false", radio.field("scanning"))
    assertEquals(0, stack.scanning)
    // What the advertisement said can't be connected to isn't tried.
    assertEquals(
      "unavailable connection_failed",
      refused(radio.call("connect", args("""{"device":"B"}"""))),
    )
    assertTrue(stack.links.isEmpty())

    stack.scannable = false
    assertEquals("unavailable scan_failed", refused(radio.call("scan", args("{}"))))
  }

  @Test
  fun `the adapter and the permission answer before the radio is used`() = runTest {
    val radio = radio()
    stack.enabled = false
    assertEquals("unavailable adapter_off", refused(radio.call("scan", args("{}"))))
    stack.granted = false
    assertEquals(
      "permission_denied bluetooth_unauthorized",
      refused(radio.call("scan", args("{}"))),
    )
    stack.supported = false
    assertEquals("unavailable hardware_unavailable", refused(radio.call("scan", args("{}"))))
    assertEquals(PlatformAvailability.Unavailable("hardware_unavailable"), radio.availability())
  }

  @Test
  fun `a call that needs the permission asks for it`() = runTest {
    val radio = radio()
    assertEquals(null, radio.authorize("scan"))
    assertEquals(0, permission.requests)
    stack.granted = false
    assertEquals(null, radio.authorize("disconnect"))
    assertEquals(0, permission.requests)
    permission.current = PrototypePermissionState.DENIED
    assertEquals(
      "permission_denied bluetooth_unauthorized",
      refused(checkNotNull(radio.authorize("connect"))),
    )
    assertEquals(1, permission.requests)
    assertEquals("unauthorized", radio.field("state"))
  }

  @Test
  fun `a connected device is read, written and heard`() = runTest {
    val radio = radio()
    val connected = value(radio.call("connect", args("""{"device":"A"}"""))).jsonObject
    assertEquals("Strap", connected.getValue("name").jsonPrimitive.content)
    assertEquals(2, connected.getValue("services").jsonArray.size)
    val link = stack.links.single()
    assertEquals(listOf("mtu", "discover"), link.calls)
    assertEquals("connected", radio.field("connection"))
    assertEquals("1", radio.field("connected"))
    // Connecting again answers the same and opens nothing.
    value(radio.call("connect", args("""{"device":"A"}""")))
    assertEquals(1, stack.links.size)

    val read = radio.call("read", args("""$battery,"decode":"gatt.battery_level"}"""))
    assertEquals("90", value(read).toString())
    val written =
      radio.call("write", args("""$battery,"value":7,"encode":"uint16le"}"""))
    assertEquals("""{"bytes":2}""", value(written).toString())
    assertEquals("write 2a19 2 true", link.calls.last())
    val long = "x".repeat(21)
    assertEquals(
      "invalid_args encode_length",
      refused(
        radio.call(
          "write",
          args("""$battery,"value":"$long","encode":"utf8","withResponse":false}"""),
        ),
      ),
    )

    value(radio.call("subscribe", args("""$heart,"decode":"gatt.heart_rate_measurement"}""")))
    assertEquals("notify 2a37 true false", link.calls.last())
    link.send(BleLinkEvent.Changed("180d", "2a37", byteArrayOf(0, 72)))
    link.send(BleLinkEvent.Changed("180d", "2a37", byteArrayOf(0)))
    runCurrent()
    assertEquals(listOf("ble.notification", "ble.notification"), events.map { it.name })
    assertEquals("72", events[0].data.getValue("value").jsonObject["heartRate"].toString())
    assertEquals("decode_length", events[1].data.getValue("error").jsonPrimitive.content)

    value(radio.call("unsubscribe", args("$heart}")))
    assertEquals("notify 2a37 false false", link.calls.last())
    link.send(BleLinkEvent.Changed("180d", "2a37", byteArrayOf(0, 72)))
    runCurrent()
    assertEquals(2, events.size)

    for ((call, why) in
      listOf(
        """{"device":"B","service":"180f","characteristic":"2a19"}""" to "unavailable not_connected",
        """{"device":"A","service":"1800","characteristic":"2a19"}""" to
          "invalid_args service_not_found",
        """{"device":"A","service":"180f","characteristic":"2a00"}""" to
          "invalid_args characteristic_not_found",
        "$heart}" to "unsupported not_readable",
      )) assertEquals(why, refused(radio.call("read", args(call.dropLast(1) + ""","decode":"hex"}"""))))
    link.ok = false
    assertEquals(
      "platform_error read_failed",
      refused(radio.call("read", args("""$battery,"decode":"hex"}"""))),
    )

    value(radio.call("disconnect", args("""{"device":"A"}""")))
    assertTrue(link.closed)
    assertEquals("0", radio.field("connected"))
    runCurrent()
    // What the prototype asked for is not an event.
    assertEquals(2, events.size)
  }

  @Test
  fun `a lost link and a turned off adapter are told`() = runTest {
    val radio = radio()
    connect(radio).send(BleLinkEvent.Disconnected)
    runCurrent()
    assertEquals(listOf("ble.connection"), events.map { it.name })
    assertEquals("disconnected", radio.field("connection"))
    assertEquals("A", radio.field("device"))

    events.clear()
    val link = connect(radio)
    stack.enabled = false
    checkNotNull(stack.adapterListener)()
    runCurrent()
    assertTrue(link.closed)
    assertEquals(listOf("ble.adapter"), events.map { it.name })
    assertEquals("off", radio.field("state"))
    assertEquals("0", radio.field("connected"))
  }

  @Test
  fun `a device that never answers fails to connect, and a silent read ends the link`() = runTest {
    val radio = radio()
    assertEquals(
      "unavailable device_not_found",
      refused(radio.call("connect", args("""{"device":"nonsense"}"""))),
    )
    stack.answers = false
    val connecting = async { radio.call("connect", args("""{"device":"A"}""")) }
    runCurrent()
    assertEquals("connecting", radio.field("connection"))
    advanceTimeBy(8_001)
    assertEquals("unavailable connection_failed", refused(connecting.await()))
    assertEquals("failed", radio.field("connection"))
    assertTrue(stack.links.single().closed)

    stack.answers = true
    stack.silent = setOf(BleOperation.READ)
    val link = connect(radio)
    val read = async { radio.call("read", args("""$battery,"decode":"hex"}""")) }
    advanceTimeBy(7_001)
    assertEquals("unavailable not_connected", refused(read.await()))
    assertTrue(link.closed)
  }

  @Test
  fun `a call given up on leaves the link and its turn`() = runTest {
    val radio = radio()
    stack.silent = setOf(BleOperation.READ)
    val link = connect(radio)
    val first = async { radio.call("read", args("""$battery,"decode":"hex"}""")) }
    runCurrent()
    first.cancel()
    val second = async { radio.call("read", args("""$battery,"decode":"hex"}""")) }
    runCurrent()
    assertEquals(1, link.calls.count { it.startsWith("read") })
    link.answer(BleOperation.READ)
    runCurrent()
    assertEquals(2, link.calls.count { it.startsWith("read") })
    link.answer(BleOperation.READ)
    assertEquals("\"5a\"", value(second.await()).toString())
    radio.close()
    assertTrue(link.closed)
    assertTrue(permission.closed)
  }

  @Test
  fun `links are limited`() = runTest {
    val radio = radio()
    for (id in listOf("A", "B", "C", "D")) value(radio.call("connect", args("""{"device":"$id"}""")))
    assertEquals(
      "unavailable too_many_connections",
      refused(radio.call("connect", args("""{"device":"E"}"""))),
    )
    assertEquals("4", radio.field("connected"))
  }
}
