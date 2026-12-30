package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeEvent
import dev.jasonpearson.automobile.protocol.PrototypeNotificationLimits
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatform
import java.io.File
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeNotificationsModuleTest {
  private class FakeSource : PrototypeNotificationSource {
    val hub = PrototypeNotificationHub()
    val signals = MutableSharedFlow<Unit>(extraBufferCapacity = 8)
    val declared = mutableListOf<Pair<String, List<String>>>()
    val requests = mutableListOf<PrototypeNotificationRequest>()
    var images = emptyMap<String, ByteArray>()
    var permission = PrototypePermissionState.GRANTED
    var blocked = emptySet<String>()
    var posted = listOf<Pair<String, PrototypeNotificationEntry>>()
    var pending = listOf<Pair<String, PrototypeNotificationPending>>()
    var now = 1_000L
    var closed = false

    override val changes: Flow<Unit> = signals

    override fun responses(prototypeId: String) = hub.responses(prototypeId)

    override fun declare(prototypeId: String, channels: List<PrototypeNotificationChannel>) {
      declared += prototypeId to channels.map { it.id }
    }

    override fun snapshot(prototypeId: String) =
      PrototypeNotificationSnapshot(
        permission,
        blocked,
        posted.filter { it.first == prototypeId }.map { it.second },
        pending.filter { it.first == prototypeId }.map { it.second },
      )

    override fun schedule(
      request: PrototypeNotificationRequest,
      images: Map<String, ByteArray>,
      delayMs: Long,
    ) {
      requests += request
      this.images = images
      pending = pending.filterNot { it.second.id == request.id }
      pending +=
        request.prototypeId to
          PrototypeNotificationPending(request.id, request.group, now + delayMs)
    }

    override fun advance(prototypeId: String, ms: Long) {
      pending = pending.map { (id, entry) ->
        id to if (id == prototypeId) entry.copy(fireAt = entry.fireAt - ms) else entry
      }
    }

    override fun post(request: PrototypeNotificationRequest, images: Map<String, ByteArray>) {
      requests += request
      this.images = images
      cancel(request.prototypeId, setOf(request.id))
      posted +=
        request.prototypeId to
          PrototypeNotificationEntry(
            request.id,
            request.channel.id,
            request.title,
            request.body,
            request.group,
            request.badge,
            request.ongoing,
            request.progress,
            request.actions.map { it.id },
            now++,
          )
    }

    override fun cancel(prototypeId: String, ids: Set<String>) {
      posted = posted.filterNot { it.first == prototypeId && it.second.id in ids }
      pending = pending.filterNot { it.first == prototypeId && it.second.id in ids }
    }

    override fun close() {
      closed = true
    }
  }

  private val source = FakeSource()

  private fun spec(name: String): PrototypeSpec {
    val file =
      generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
        .map { File(it, "test/fixtures/prototype-spec/valid/$name.json") }
        .first { it.isFile }
    return (PrototypeSpecValidator.validate(file.readText()) as PrototypeSpecValidation.Success)
      .spec
  }

  private fun TestScope.module(spec: PrototypeSpec = spec("notify-channels-block")) =
    PrototypeNotificationsModule(
        source,
        backgroundScope,
        { testScheduler.currentTime },
        StandardTestDispatcher(testScheduler),
      )
      .also { it.configure(spec) }

  private fun args(json: String) = Json.parseToJsonElement(json).jsonObject

  private suspend fun PrototypeNotificationsModule.run(call: String, json: String) =
    call(PlatformCall("c", "notifications.$call", args(json)))

  private fun post(id: String, more: String = "") =
    """{"id":"$id","channel":"messages","title":"Ada"$more}"""

  private fun code(result: PlatformCallResult) = (result as PlatformCallResult.Failure).error.code

  private val success = PlatformCallResult.Success(JsonObject(emptyMap()))

  @Test
  fun `the declared channels are created and their state is readable`() = runTest {
    source.blocked = setOf("promos")
    val module = module()

    assertEquals(listOf("nc" to listOf("messages", "promos")), source.declared)
    assertEquals(
      args(
        """{"authorization":"granted","badge":0,"active":0,"pending":0,
        "channels":{"messages":{"blocked":false},"promos":{"blocked":true}}}""",
      ),
      module.state.value,
    )
    assertEquals(
      PlatformErrorCode.UNAVAILABLE,
      code(module.run("post", """{"id":"a","channel":"promos","title":"Sale"}""")),
    )
  }

  @Test
  fun `a prototype without the block leaves the service alone`() = runTest {
    val module = module(spec("platform-biometric"))
    assertTrue(source.declared.isEmpty())
    assertNull(module.platformReport)
  }

  @Test
  fun `a post reads every argument`() = runTest {
    val module = module()
    module.useAssets(Assets("avatar", "photo"))
    val call =
      post(
        "m",
        ""","body":"Hi","largeImage":"avatar","group":"g","badge":3,"data":{"k":1},
        "style":{"type":"messaging","self":"Me","conversationTitle":"#d",
          "messages":[{"from":"Ada","text":"Hi","image":"photo"},{"text":"Yo"}]},
        "actions":[{"id":"like","label":"Like","opensApp":false},
          {"id":"reply","label":"Reply","reply":{}}],
        "progress":{"value":0.5},"silent":true,"ongoing":true""",
      )
    assertEquals(success, module.run("post", call))

    val request = source.requests.single()
    assertEquals("nc", request.prototypeId)
    assertEquals("high", request.channel.importance)
    assertEquals(
      PrototypeNotificationStyle.Messaging(
        "Me",
        "#d",
        listOf(
          PrototypeNotificationMessage("Ada", "Hi", "photo"),
          PrototypeNotificationMessage(null, "Yo", null),
        ),
      ),
      request.style,
    )
    assertEquals(
      listOf(
        PrototypeNotificationAction("like", "Like", opensApp = false),
        PrototypeNotificationAction("reply", "Reply", replyPlaceholder = ""),
      ),
      request.actions,
    )
    assertEquals(PrototypeNotificationProgress(0.5), request.progress)
    assertTrue(request.silent && request.ongoing)
    assertEquals(setOf("avatar", "photo"), source.images.keys)
  }

  @Test
  fun `the other styles are read`() = runTest {
    val module = module()
    module.run("post", post("a", ""","style":{"type":"bigText"}"""))
    module.run("post", post("b", ""","style":{"type":"bigPicture","image":"hero"}"""))
    module.run("post", post("c", ""","style":{"type":"inbox","lines":["1","2"],"summary":"+1"}"""))
    module.run("post", post("d", ""","progress":{"indeterminate":true}"""))
    assertEquals(
      listOf(
        PrototypeNotificationStyle.BigText,
        PrototypeNotificationStyle.BigPicture("hero"),
        PrototypeNotificationStyle.Inbox(listOf("1", "2"), "+1"),
        null,
      ),
      source.requests.map { it.style },
    )
    assertEquals(PrototypeNotificationProgress(null), source.requests.last().progress)
    // The missing asset is left out rather than failing the post.
    assertTrue(source.images.isEmpty())
  }

  @Test
  fun `the report lists this prototype's notifications only`() = runTest {
    source.posted = listOf("other" to PrototypeNotificationEntry("x", "messages", "Other"))
    val module = module()
    module.run("post", post("a", ""","group":"g","badge":2"""))
    module.run("post", post("b", ""","group":"g","progress":{"value":0.25},"ongoing":true"""))
    module.run("post", post("gone"))
    module.run("cancel", """{"id":"gone"}""")

    val report = checkNotNull(module.platformReport)
    assertEquals(JsonPrimitive("granted"), report["permission"])
    assertEquals(JsonPrimitive(2), report["badge"])
    assertEquals(JsonArray(emptyList()), report["pending"])
    assertEquals(2, report.getValue("channels").jsonArray.size)
    assertEquals(
      Json.parseToJsonElement(
        """[{"id":"a","channel":"messages","title":"Ada","group":"g","ongoing":false,
          "actions":[],"postedAt":1000},
          {"id":"b","channel":"messages","title":"Ada","group":"g","ongoing":true,
          "progress":{"value":0.25},"actions":[],"postedAt":1001}]""",
      ),
      report["active"],
    )
    assertEquals(JsonPrimitive(2), module.state.value["active"])
  }

  @Test
  fun `cancel takes one target and works without the permission`() = runTest {
    val module = module()
    for (id in listOf("a", "b", "c")) {
      module.run("post", post(id, if (id == "c") "" else ""","group":"g""""))
    }
    source.permission = PrototypePermissionState.DENIED
    assertEquals(
      PlatformErrorCode.INVALID_ARGS,
      code(module.run("cancel", """{"id":"a","all":true}""")),
    )
    assertEquals(success, module.run("cancel", """{"group":"g"}"""))
    assertEquals(listOf("c"), source.posted.map { it.second.id })
    assertEquals(success, module.run("cancel", """{"id":"missing"}"""))
    assertEquals(success, module.run("cancel", """{"all":true}"""))
    assertTrue(source.posted.isEmpty())
  }

  @Test
  fun `a scheduled notification is pending until it is due or canceled`() = runTest {
    val module = module()
    module.useAssets(Assets("photo"))
    assertEquals(
      success,
      module.run("schedule", post("a", ""","delaySeconds":90,"group":"g","largeImage":"photo"""")),
    )
    assertEquals(success, module.run("schedule", post("b", ""","delaySeconds":5""")))
    assertEquals(setOf("photo"), source.requests.first().images)
    assertEquals(
      args("""{"pending":[{"id":"a","fireAt":91000},{"id":"b","fireAt":6000}]}""")
        .getValue("pending")
        .jsonArray
        .toSet(),
      checkNotNull(module.platformReport).getValue("pending").jsonArray.toSet(),
    )
    assertEquals(JsonPrimitive(2), module.state.value["pending"])
    assertEquals(JsonPrimitive(0), module.state.value["active"])

    assertEquals(success, module.run("cancel", """{"group":"g"}"""))
    assertEquals(listOf("b"), source.pending.map { it.second.id })
    assertEquals(PlatformErrorCode.INVALID_ARGS, code(module.run("schedule", post("c"))))
  }

  @Test
  fun `a clock step brings this prototype's scheduled notifications closer`() = runTest {
    val module = module()
    module.run("schedule", post("a", ""","delaySeconds":90"""))
    source.pending += "other" to PrototypeNotificationPending("x", null, 91_000)
    module.advance(60_000)
    assertEquals(listOf(31_000L, 91_000L), source.pending.map { it.second.fireAt })
    assertEquals(
      args("""{"pending":[{"id":"a","fireAt":31000}]}""")["pending"],
      checkNotNull(module.platformReport)["pending"],
    )
  }

  @Test
  fun `a promoted progress is ongoing and reported when the system shows it`() = runTest {
    val module = module()
    assertEquals(
      success,
      module.run("post", post("up", ""","progress":{"value":0.4,"promote":true}""")),
    )
    val request = source.requests.single()
    assertEquals(PrototypeNotificationProgress(0.4, promote = true), request.progress)
    assertTrue(request.ongoing)
    fun promoted() =
      checkNotNull(module.platformReport)
        .getValue("active")
        .jsonArray
        .single()
        .jsonObject["promoted"]
    assertNull(promoted())
    source.posted = source.posted.map { (id, entry) -> id to entry.copy(promoted = true) }
    assertEquals(JsonPrimitive(true), promoted())
  }

  @Test
  fun `scheduled notifications count toward the limit`() = runTest {
    val module = module()
    repeat(PrototypeNotificationLimits.maxActive - 1) {
      assertEquals(success, module.run("schedule", post("s$it", ""","delaySeconds":60""")))
    }
    assertEquals(success, module.run("post", post("now")))
    assertEquals(PlatformErrorCode.TOO_MANY_IN_FLIGHT, code(module.run("post", post("more"))))
    // One that is scheduled already may be posted or moved.
    assertEquals(success, module.run("schedule", post("s0", ""","delaySeconds":70""")))
  }

  @Test
  fun `refusals are typed and reach no system call`() = runTest {
    val module = module()
    val duplicate = ""","actions":[{"id":"a","label":"A"},{"id":"a","label":"B"}]"""
    val large =
      ""","body":"${"\u00e9".repeat(1024)}","style":{"type":"inbox","lines":[${
      List(6) { "\"${"\u00e9".repeat(256)}\"" }.joinToString()
    }]}"""
    for (call in
      listOf(
        "{}",
        """{"id":"a","channel":"nope","title":"T"}""",
        post("a", duplicate),
        post("a", large),
      )) {
      assertEquals(call, PlatformErrorCode.INVALID_ARGS, code(module.run("post", call)))
    }
    for (state in
      listOf(
        PrototypePermissionState.DENIED,
        PrototypePermissionState.BLOCKED,
        PrototypePermissionState.NOT_DETERMINED,
      )) {
      source.permission = state
      assertEquals(PlatformErrorCode.PERMISSION_DENIED, code(module.run("post", post("a"))))
    }
    source.permission = PrototypePermissionState.UNAVAILABLE
    assertEquals(PlatformErrorCode.UNAVAILABLE, code(module.run("post", post("a"))))
    assertEquals(
      PlatformErrorCode.UNSUPPORTED,
      code(module.run("setBadge", """{"count":1}""")),
    )
    assertTrue(source.requests.isEmpty())
  }

  @Test
  fun `the active count and one notification's update rate are bounded`() = runTest {
    val module = module()
    repeat(PrototypeNotificationLimits.maxUpdatesPerSecond) {
      assertEquals(success, module.run("post", post("a")))
    }
    assertEquals(PlatformErrorCode.TOO_MANY_IN_FLIGHT, code(module.run("post", post("a"))))
    testScheduler.advanceTimeBy(1_001)
    assertEquals(success, module.run("post", post("a")))

    repeat(PrototypeNotificationLimits.maxActive - 1) { module.run("post", post("n$it")) }
    assertEquals(PlatformErrorCode.TOO_MANY_IN_FLIGHT, code(module.run("post", post("last"))))
    // An update to one already posted still goes through.
    assertEquals(success, module.run("post", post("n0")))
  }

  @Test
  fun `responses become events, those from before the prototype was shown included`() = runTest {
    val early =
      PrototypeNotificationResponse(
        "nc",
        "a",
        PrototypeNotificationOccurrence.OPENED,
        data = JsonPrimitive(7),
      )
    source.hub.deliver(early.copy(prototypeId = "other"))
    source.hub.deliver(early)
    val module = module()
    val events = mutableListOf<PlatformEvent>()
    backgroundScope.launch { module.events.collect(events::add) }
    runCurrent()
    source.hub.deliver(
      early.copy(
        occurrence = PrototypeNotificationOccurrence.REPLY,
        actionId = "reply",
        reply = "\u00e9".repeat(1_000),
      ),
    )
    source.hub.deliver(early.copy(occurrence = PrototypeNotificationOccurrence.DISMISSED))
    runCurrent()

    assertEquals(
      listOf("notifications.opened", "notifications.reply", "notifications.dismissed"),
      events.map { it.name },
    )
    assertEquals(args("""{"notificationId":"a","data":7}"""), events[0].data)
    assertEquals(JsonPrimitive("reply"), events[1].data["actionId"])
    assertEquals(JsonPrimitive("\u00e9".repeat(512)), events[1].data["reply"])
  }

  @Test
  fun `a change outside the prototype updates the state until it closes`() = runTest {
    val module = module()
    runCurrent()
    source.permission = PrototypePermissionState.BLOCKED
    source.signals.tryEmit(Unit)
    runCurrent()
    assertEquals(JsonPrimitive("blocked"), module.state.value["authorization"])

    module.detach()
    runCurrent()
    source.permission = PrototypePermissionState.GRANTED
    source.signals.tryEmit(Unit)
    runCurrent()
    assertEquals(JsonPrimitive("blocked"), module.state.value["authorization"])
    module.close()
    assertTrue(source.closed)
  }

  private fun traces() =
    generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
      .map { File(it, "test/fixtures/prototype-spec/push/traces.json") }
      .first { it.isFile }
      .let { Json.parseToJsonElement(it.readText()).jsonArray.map { trace -> trace.jsonObject } }

  private fun TestScope.shown(spec: PrototypeSpec, events: MutableList<PrototypeEvent>): PrototypeRuntime {
    var sequence = 0L
    val module =
      PrototypeNotificationsModule(
        source,
        null,
        { testScheduler.currentTime },
        StandardTestDispatcher(testScheduler),
      )
    return PrototypeRuntime(
        spec,
        sink = { events += it },
        clock = { testScheduler.currentTime },
        nextSequence = { ++sequence },
        requestScope = backgroundScope,
        platform = PrototypePlatform(listOf(module)),
        warn = { error(it) },
      )
      .also { it.startPlatformModules() }
  }

  @Test
  fun `a push runs the handler or posts its alert, as the shared traces say`() = runTest {
    traces().forEach { trace ->
      val name = trace.getValue("name").toString()
      val spec =
        (PrototypeSpecValidator.validate(trace.getValue("spec").toString())
            as PrototypeSpecValidation.Success)
          .spec
      val events = mutableListOf<PrototypeEvent>()
      source.requests.clear()
      val runtime = shown(spec, events)
      runCurrent()
      trace.getValue("steps").jsonArray.forEach { raw ->
        val step = raw.jsonObject
        val push = step.getValue("push").jsonObject
        val expect = step.getValue("expect").jsonObject
        events.clear()
        val outcome = runtime.simulatePush(push)
        runCurrent()
        assertEquals(name, expect["data"], runtime.current.spec.data)
        assertEquals(
          name,
          expect.getValue("state").jsonObject.mapValues { it.value.jsonPrimitive.content },
          runtime.current.state.mapValues { (it.value as PrototypeScalar.Text).value },
        )
        assertEquals(
          name,
          expect.getValue("events").jsonArray.map { it.jsonObject["payload"] },
          events.filter { it.name == "prototype_platform_event" }.map { it.payload },
        )
        val alert = push["notification"]?.jsonObject.takeIf { outcome.alert != null }
        assertEquals(name, listOfNotNull(alert?.text("title")), source.requests.map { it.title })
        alert?.let {
          val posted = source.requests.single()
          assertEquals(name, it.text("body"), posted.body)
          assertEquals(name, it.text("channel"), posted.channel.id)
          assertEquals(name, push["data"], posted.data)
        }
      }
    }
  }

  @Test
  fun `a push's alert without a channel takes the first one and says why it can't be posted`() =
    runTest {
      val events = mutableListOf<PrototypeEvent>()
      val runtime = shown(spec("notify-channels-block"), events)
      runCurrent()
      runtime.simulatePush(args("""{"type":"m","notification":{"title":"One"}}"""))
      runtime.simulatePush(args("""{"type":"m","notification":{"title":"Two"}}"""))
      assertEquals(listOf("messages", "messages"), source.requests.map { it.channel.id })
      assertEquals("each is one of its own", 2, source.posted.size)

      runtime.pauseTimers()
      val behind = runtime.simulatePush(args("""{"type":"m"}"""))
      assertEquals("background", behind.event.getValue("data").jsonObject.text("delivery"))

      events.clear()
      source.permission = PrototypePermissionState.DENIED
      val refused =
        runCatching { runtime.simulatePush(args("""{"type":"m","notification":{"title":"No"}}""")) }
      assertTrue(refused.exceptionOrNull()!!.message!!.contains("permission is required"))
      val nameless = runCatching { runtime.simulatePush(args("""{"data":{}}""")) }
      assertTrue(nameless.exceptionOrNull()!!.message!!.contains("has a type"))
      assertTrue(events.isEmpty())
      assertEquals(2, source.requests.size)
    }

  @Test
  fun `truncating never splits a character`() {
    assertEquals("a\uD83D\uDE00", truncateUtf8("a\uD83D\uDE00\uD83D\uDE00", 8))
    assertEquals("", truncateUtf8("\u20AC", 2))
    assertEquals("ok", truncateUtf8("ok", 2))
  }

  private class Assets(vararg ids: String) : PrototypeAssetSource {
    private val known = ids.toSet()

    override fun lookup(id: String): PrototypeAssetInfo? =
      if (id in known) PrototypeAssetInfo(id, "image/png", 1) else null

    override fun read(id: String): ByteArray? = if (id in known) byteArrayOf(1) else null

    override fun setChangeListener(listener: PrototypeAssetChangeListener?) = Unit
  }

  @Test
  fun `a push to a closed prototype is shown and its tap reads the data`() = runTest {
    val spec = spec("notify-channels-block")
    suspend fun push(json: String) =
      PrototypeClosedPush.post(
        PrototypeNotificationsModule(
          source,
          null,
          { testScheduler.currentTime },
          StandardTestDispatcher(testScheduler),
          takesPushes = true,
        ),
        spec,
        args(json),
      )

    val outcome =
      push("""{"type":"message","data":{"from":"Ada"},"notification":{"title":"Ada","body":"Hi"}}""")
    assertEquals(
      args("""{"type":"message","delivery":"notification","handled":false}"""),
      outcome.event["data"],
    )
    val posted = source.requests.single()
    assertEquals(listOf("Ada", "Hi", "messages"), listOf(posted.title, posted.body, posted.channel.id))
    assertEquals(args("""{"from":"Ada"}"""), posted.data)
    assertTrue(source.closed)

    val silent = runCatching { push("""{"type":"sync"}""") }.exceptionOrNull()
    assertTrue(silent?.message.orEmpty(), silent?.message.orEmpty().contains("nothing to show"))
    source.permission = PrototypePermissionState.DENIED
    val denied =
      runCatching { push("""{"type":"message","notification":{"title":"Ada"}}""") }.exceptionOrNull()
    assertTrue(denied?.message.orEmpty(), denied?.message.orEmpty().contains("permission"))
    assertEquals(1, source.requests.size)
  }
}
