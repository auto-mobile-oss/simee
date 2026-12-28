package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as RuntimePlatform
import java.io.File
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** The fake store (#4094) through a real runtime. */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeCommerceModuleTest {
  /** Its error quotes the record, as a careless store's might. */
  private class Store : PrototypeModuleStore {
    val records = mutableMapOf<String, String>()
    var broken = false

    override fun load(id: String): String? {
      if (broken) error("cannot read ${records[id]}")
      return records[id]
    }

    override fun save(id: String, text: String) {
      if (broken) error("cannot store $text")
      records[id] = text
    }

    override fun delete(id: String): Boolean {
      if (broken) error("cannot delete ${records[id]}")
      return records.remove(id) != null
    }
  }

  private val spec: PrototypeSpec by lazy {
    val file =
      generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
        .map { File(it, "test/fixtures/prototype-spec/valid/platform-commerce.json") }
        .first { it.isFile }
    (PrototypeSpecValidator.validate(file.readText()) as PrototypeSpecValidation.Success).spec
  }

  private inner class Shown(val test: TestScope, store: Store) {
    val events = mutableListOf<PrototypeEvent>()
    val warnings = mutableListOf<String>()
    private var sequence = 0L
    private var issued = 0
    val runtime =
      PrototypeRuntime(
          spec,
          sink = { events += it },
          clock = { test.testScheduler.currentTime },
          nextSequence = { ++sequence },
          requestScope = test.backgroundScope,
          platform =
            RuntimePlatform(
              listOf(
                PrototypeCommerceModule(
                  store,
                  nowMs = { test.testScheduler.currentTime },
                  ids = { "$MARK-${++issued}" },
                  warn = { warnings += it },
                ),
              ),
            ),
          warn = { warnings += it },
        )
        .also { it.startPlatformModules() }

    val entitlements
      get() = runtime.current.platformState.getValue("commerce").jsonObject["entitlements"]

    val last
      get() =
        (runtime.current.platformState.getValue("commerce").jsonObject["lastTransaction"]
            as? JsonObject)
          ?.getValue("status")
          ?.jsonPrimitive
          ?.content

    val data
      get() = checkNotNull(runtime.current.spec.data)

    val offer
      get() = runtime.purchaseOffer?.value

    suspend fun call(
      call: String,
      args: Map<String, String> = emptyMap(),
      into: String? = "/data/purchase",
    ) {
      runtime.handle(
        PrototypeInteraction.Tap(
          listOf(
            PrototypePlatformAction(
              call,
              args =
                JsonObject(
                  args.mapValues { JsonObject(mapOf("value" to JsonPrimitive(it.value))) },
                ),
              into = into,
              statusKey = "buyStatus",
            ),
          ),
        ),
      )
      test.runCurrent()
    }

    suspend fun tap(product: String, into: String? = "/data/purchase") =
      call("commerce.purchase", mapOf("productId" to product), into)

    suspend fun buy(product: String, into: String? = "/data/purchase") {
      tap(product, into)
      checkNotNull(offer).confirm()
      test.runCurrent()
    }

    fun queue(outcome: String, call: String = "commerce.purchase") =
      runtime.queueCallOutcome(call, Json.parseToJsonElement(outcome).jsonObject)

    fun simulate(data: String): String? = runCatching {
      runBlocking {
        assertTrue(
          runtime.simulatePlatformEvent(
            "commerce.entitlementsChanged",
            Json.parseToJsonElement(data).jsonObject,
          ),
        )
      }
    }
      .exceptionOrNull()
      ?.message

    fun outcomes() =
      events
        .filter { it.name == PrototypePlatform.CALL_EVENT_NAME }
        .map { event ->
          val payload = checkNotNull(event.payload).jsonObject
          payload["error"]?.jsonObject?.getValue("code")?.jsonPrimitive?.content
            ?: payload.getValue("outcome").jsonPrimitive.content
        }

    fun changes() =
      events
        .filter { it.name == PrototypePlatform.DELIVERED_EVENT_NAME }
        .map { checkNotNull(it.payload).jsonObject.getValue("data").jsonObject.values }
        .map { fields -> fields.joinToString(" ") { it.jsonPrimitive.content } }
  }

  private fun held(vararg ids: String, status: String = "active") =
    JsonObject(ids.associateWith { JsonPrimitive(status) })

  @Test
  fun `the sheet offers the product and confirming buys it`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    assertEquals(held(), shown.entitlements)
    shown.tap("pro_monthly")
    assertEquals("Pro", shown.offer?.item?.title)
    assertEquals("7 days free, then 4.99 USD per month", shown.offer?.item?.terms)
    // It waits for the user, past the default deadline of other calls.
    advanceTimeBy(600_000)
    checkNotNull(shown.offer).confirm()
    runCurrent()
    assertNull(shown.offer)
    assertEquals(held("pro_monthly"), shown.entitlements)
    assertEquals(
      """{"status":"purchased","transactionId":"txn-$MARK-1"}""",
      shown.data["purchase"].toString(),
    )
    assertEquals(listOf("success"), shown.outcomes())
    assertEquals(listOf("pro_monthly purchased"), shown.changes())
    assertEquals(PrototypeScalar.Numeric(1.0), shown.runtime.current.state["changes"])
    // What is owned is refused before any sheet opens.
    shown.tap("pro_monthly")
    assertNull(shown.offer)
    assertEquals("platform_error", shown.outcomes().last())
  }

  @Test
  fun `a second purchase into the same place takes the sheet over`() = runTest {
    val shown = Shown(this, Store())
    shown.tap("pro_monthly")
    val first = checkNotNull(shown.offer)
    shown.tap("no_ads")
    val second = checkNotNull(shown.offer)
    assertNotSame(first, second)
    first.confirm()
    second.confirm()
    runCurrent()
    assertEquals(listOf("cancelled", "success"), shown.outcomes())
    assertEquals(held("no_ads"), shown.entitlements)
  }

  @Test
  fun `Back and Cancel close the sheet and buy nothing`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.tap("pro_monthly")
    // Into another place: one into the same place would take the sheet over (#5642).
    shown.tap("no_ads", into = null)
    assertEquals(listOf("too_many_in_flight"), shown.outcomes())
    assertTrue(shown.runtime.hasPoppableStack())
    assertNull(shown.runtime.backPreview())
    shown.runtime.handle(PrototypeInteraction.Back)
    runCurrent()
    assertFalse(shown.runtime.hasPoppableStack())
    assertTrue(shown.runtime.current.active)
    shown.tap("no_ads")
    checkNotNull(shown.offer).cancel()
    runCurrent()
    assertEquals(listOf("too_many_in_flight", "cancelled", "cancelled"), shown.outcomes())
    assertEquals(held(), shown.entitlements)
    assertTrue(store.records.isEmpty() && shown.changes().isEmpty())
  }

  @Test
  fun `a relaunch restores purchases before anything runs, and restore answers with them`() =
    runTest {
      val store = Store()
      Shown(this, store).run {
        buy("no_ads", into = null)
        assertEquals(listOf("success"), outcomes())
        runtime.close()
      }
      val again = Shown(this, store)
      assertEquals(held("no_ads"), again.entitlements)
      again.call("commerce.restore", into = "/data/restored")
      assertEquals("""{"entitlements":{"no_ads":"active"}}""", again.data["restored"].toString())
      assertEquals(listOf("success"), again.outcomes())
      assertTrue(again.changes().isEmpty())
    }

  @Test
  fun `a subscription ends with the time, shown or away, and with the host's clock`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.buy("pro_monthly")
    advanceTimeBy(TERM_MS - HOUR_MS)
    runCurrent()
    assertEquals(held("pro_monthly"), shown.entitlements)
    shown.runtime.advanceClock(HOUR_MS.toInt() - 1)
    runCurrent()
    assertEquals(held("pro_monthly"), shown.entitlements)
    shown.runtime.advanceClock(1)
    runCurrent()
    assertEquals(held(), shown.entitlements)
    assertEquals(listOf("pro_monthly purchased", "pro_monthly expire"), shown.changes())
    // An ended subscription can be bought again.
    shown.buy("pro_monthly")
    shown.runtime.advanceClock(HOUR_MS.toInt())
    shown.runtime.close()
    // The stepped hour is stored, so the end comes that much sooner after a relaunch too.
    advanceTimeBy(TERM_MS - HOUR_MS)
    val again = Shown(this, store)
    runCurrent()
    assertEquals(held(), again.entitlements)
    assertEquals(listOf("pro_monthly expire"), again.changes())
    again.runtime.close()
    val third = Shown(this, store)
    runCurrent()
    assertTrue(third.changes().isEmpty())
  }

  @Test
  fun `queued outcomes pass the sheet and a pending one is settled later`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    for (outcome in
      listOf(
        """{"result":{"status":"pending","transactionId":"p1"}}""",
        """{"error":{"code":"platform_error","message":"Card declined"}}""",
        """{"error":{"code":"unavailable"}}""",
        """{"error":{"code":"cancelled"}}""",
        """{"result":{"status":"bought"}}""",
        """{"result":{"status":"purchased"}}""",
      )) shown.queue(outcome)
    shown.tap("no_ads")
    assertEquals("pending", shown.last)
    assertEquals(held(), shown.entitlements)
    repeat(4) { shown.tap("no_ads") }
    assertEquals("pending", shown.last)
    assertNull(shown.simulate("""{"transactionId":"p1","resolution":"approved"}"""))
    assertEquals(listOf("no_ads purchased"), shown.changes())
    assertEquals(held("no_ads"), shown.entitlements)
    shown.tap("pro_monthly")
    assertEquals(held("no_ads", "pro_monthly"), shown.entitlements)
    assertNull(shown.offer)
    assertEquals(
      listOf(
        "success",
        "platform_error",
        "platform_error",
        "cancelled",
        "platform_error",
        "success",
      ),
      shown.outcomes(),
    )
    shown.queue("""{"error":{"code":"unavailable","message":"offline"}}""", "commerce.restore")
    shown.queue("""{"result":{}}""", "commerce.restore")
    repeat(2) { shown.call("commerce.restore") }
    assertEquals(listOf("platform_error", "success"), shown.outcomes().takeLast(2))
  }

  @Test
  fun `the host changes an entitlement, and only a real change is an event`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    assertEquals(
      "invalid_args: pro_monthly is not held",
      shown.simulate("""{"productId":"pro_monthly","change":"renew"}"""),
    )
    shown.buy("pro_monthly")
    assertNull(shown.simulate("""{"productId":"pro_monthly","change":"renew"}"""))
    assertNull(shown.simulate("""{"productId":"pro_monthly","change":"gracePeriod"}"""))
    assertEquals(held("pro_monthly", status = "gracePeriod"), shown.entitlements)
    assertNull(shown.simulate("""{"productId":"pro_monthly","change":"expire"}"""))
    assertEquals(held(), shown.entitlements)
    assertEquals(
      listOf("pro_monthly purchased", "pro_monthly gracePeriod", "pro_monthly expire"),
      shown.changes(),
    )
    assertTrue(checkNotNull(shown.simulate("{}")).startsWith("invalid_args: commerce.entitl"))
    // It goes into the device's log, so it doesn't repeat the id.
    assertEquals(
      "invalid_args: no transaction with that id is open",
      shown.simulate("""{"transactionId":"p9","resolution":"approved"}"""),
    )
  }

  @Test
  fun `a refused write or store sells nothing`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    // `/data/purchase` is an object, so a list index under it can't be written.
    shown.buy("no_ads", into = "/data/purchase/missing/deep")
    assertTrue(store.records.isEmpty())
    store.broken = true
    shown.buy("no_ads")
    shown.call("commerce.restore")
    assertEquals(List(3) { "platform_error" }, shown.outcomes())
    assertEquals(held(), shown.entitlements)
    assertTrue(shown.changes().isEmpty())
    // The store's own words, which quote the record, stop at the module.
    assertEquals(2, shown.warnings.size)
    assertFalse(MARK in shown.warnings.toString() + shown.events)
  }

  @Test
  fun `a launch that could not read the record gets it back with restore`() = runTest {
    val store = Store()
    Shown(this, store).run {
      buy("no_ads")
      runtime.close()
    }
    store.broken = true
    val again = Shown(this, store)
    assertEquals(held(), again.entitlements)
    store.broken = false
    again.call("commerce.restore")
    assertEquals(held("no_ads"), again.entitlements)
  }

  @Test
  fun `clearing the storage empties the prototype on screen and no other`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.buy("no_ads")
    store.records["other"] = "x"
    assertEquals(1, PrototypePurchases.clear("other", store))
    runCurrent()
    assertEquals(held("no_ads"), shown.entitlements)
    assertEquals(1, PrototypePurchases.clear(spec.id, store))
    runCurrent()
    assertEquals(held(), shown.entitlements)
    assertNull(shown.last)
    assertEquals(0, PrototypePurchases.clear(spec.id, store))
    shown.runtime.close()
  }

  private companion object {
    const val MARK = "purchase-private-4094"
    const val HOUR_MS = 3_600_000L
    const val TERM_MS = 37 * 24 * HOUR_MS
  }
}
