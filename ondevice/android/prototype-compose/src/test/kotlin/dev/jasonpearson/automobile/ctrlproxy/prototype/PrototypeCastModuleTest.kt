package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** The `cast` module's simulated route in a runtime with the `media` module (#4091). */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
class PrototypeCastModuleTest {
  private val engine = FakeVideoEngine()
  private val events = mutableListOf<PrototypeEvent>()

  private val spec =
    (PrototypeSpecValidator.validate(
        """{"id":"tv","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media","cast"]},
        "media":{"players":{"main":{"kind":"video","source":{"url":"https://media.example/a.mp4"}},
          "local":{"kind":"video","source":{"asset":"clip"}}}},
        "platform":{"on":{"cast.sessionStarting":[{"type":"emit","name":"starting"}],
          "cast.sessionStarted":[{"type":"emit","name":"started"}],
          "cast.sessionEnded":[{"type":"emit","name":"ended"}],
          "cast.sessionFailed":[{"type":"emit","name":"failed"}]}},
        "root":{"type":"column","children":[
          {"type":"castButton","player":"main"},
          {"type":"button","label":"Play","onTap":[{"type":"platform","call":"media.play","args":{"player":{"value":"main"}}}]},
          {"type":"button","label":"Pause","onTap":[{"type":"platform","call":"media.pause","args":{"player":{"value":"main"}}}]},
          {"type":"button","label":"Disconnect","onTap":[{"type":"platform","call":"cast.disconnect","args":{}}]},
          {"type":"button","label":"Stop","onTap":[{"type":"platform","call":"cast.stop","args":{}}]}
        ]}}""",
        Platform(
            listOf(PrototypeMediaModule(engine), PrototypeCastModule()),
          )
          .capabilities,
      )
        as PrototypeSpecValidation.Success)
      .spec
  private val buttons =
    (spec.root as PrototypeColumnNode).children.filterIsInstance<PrototypeButtonNode>().associate {
      it.label to it.onTap
    }

  private fun TestScope.runtime(cast: PrototypeCastModule, media: PrototypeMediaModule) =
    PrototypeRuntime(
        spec,
        sink = { events += it },
        clock = { testScheduler.currentTime },
        nextSequence = { events.size + 1L },
        requestScope = backgroundScope,
        platform = Platform(listOf(media, cast)),
        warn = { error(it) },
      )
      .also { it.startPlatformModules() }

  private fun TestScope.runtime(): PrototypeRuntime {
    val main = UnconfinedTestDispatcher(testScheduler)
    return runtime(PrototypeCastModule(main), PrototypeMediaModule(engine, main = main))
  }

  private suspend fun PrototypeRuntime.tap(label: String) =
    handle(PrototypeInteraction.Tap(checkNotNull(buttons.getValue(label))))

  private fun PrototypeRuntime.cast(key: String) =
    current.platformState["cast"]?.jsonObject?.get(key)?.jsonPrimitive?.content

  private fun PrototypeRuntime.player(key: String) =
    current.platformState
      .getValue("media")
      .jsonObject
      .getValue("players")
      .jsonObject
      .getValue("main")
      .jsonObject
      .getValue(key)
      .jsonPrimitive
      .content

  private fun PrototypeRuntime.press(player: String = "main") =
    platformRegistry.modules.filterIsInstance<PrototypeCastModule>().single().press(player)

  private fun heard() = events.map { it.name }.filter { it != PrototypePlatform.CALL_EVENT_NAME }

  private suspend fun PrototypeRuntime.routes() =
    simulatePlatformEvent(
      "cast.routesChanged",
      Json.parseToJsonElement("""{"state":"notConnected","routeCount":1}""").jsonObject,
    )

  @Test
  fun `the simulated route connects, plays, pauses and disconnects`() = runTest {
    val runtime = runtime()
    runCurrent()
    assertEquals("unavailable", runtime.cast("state"))
    runtime.press()
    runCurrent()
    assertEquals("unavailable", runtime.cast("state"))

    assertTrue(runtime.routes())
    runCurrent()
    assertEquals("notConnected", runtime.cast("state"))

    runtime.press()
    runCurrent()
    assertEquals("connecting", runtime.cast("state"))
    advanceTimeBy(PrototypeCastModule.CONNECT_MS + 1)
    runCurrent()
    assertEquals("connected", runtime.cast("state"))
    assertEquals("googleCast", runtime.cast("protocol"))
    assertEquals(PrototypeCastSimulator.DEVICE, runtime.cast("deviceName"))
    assertEquals("main", runtime.cast("player"))

    runtime.tap("Play")
    runCurrent()
    assertEquals("true", runtime.player("playing"))
    runtime.tap("Pause")
    runCurrent()
    assertEquals("false", runtime.player("playing"))

    runtime.tap("Disconnect")
    runCurrent()
    assertEquals("notConnected", runtime.cast("state"))
    assertEquals("", runtime.cast("player"))
    assertEquals(
      listOf("starting", "started", "ended"),
      heard().filter { it in setOf("starting", "started", "ended", "failed") },
    )
    runtime.close()
  }

  @Test
  fun `stop ends the session and leaves the player paused`() = runTest {
    val runtime = runtime()
    runCurrent()
    runtime.routes()
    runtime.press()
    advanceTimeBy(PrototypeCastModule.CONNECT_MS + 1)
    runtime.tap("Play")
    runCurrent()
    runtime.tap("Stop")
    runCurrent()
    assertEquals("notConnected", runtime.cast("state"))
    assertEquals("false", runtime.player("playing"))
    runtime.close()
  }

  @Test
  fun `a player with no URL fails as media_not_castable`() = runTest {
    val runtime = runtime()
    runCurrent()
    runtime.routes()
    runtime.press("local")
    runCurrent()
    assertEquals("notConnected", runtime.cast("state"))
    assertEquals(listOf("failed"), heard().filter { it == "failed" })
    runtime.close()
  }

  @Test
  fun `a host drives a session, and one that can't happen is refused`() = runTest {
    val runtime = runtime()
    runCurrent()
    fun data(text: String) = Json.parseToJsonElement(text).jsonObject
    val session = """"player":"main","protocol":"googleCast","deviceName":"Den""""
    assertTrue(
      runtime.simulatePlatformEvent(
        "cast.sessionStarted",
        data("""{$session,"positionMs":1500}"""),
      ),
    )
    runCurrent()
    assertEquals("connected", runtime.cast("state"))
    assertEquals("Den", runtime.cast("deviceName"))
    assertEquals("1500", runtime.player("positionMs"))
    for ((event, refused) in
      listOf(
        "cast.routesChanged" to """{"state":"noDevices","routeCount":0}""",
        "cast.sessionStarted" to """{${session.replace("googleCast", "airplay")},"positionMs":0}""",
        "cast.sessionEnded" to """{${session.replace("main", "local")},"positionMs":0}""",
      )) {
      assertThrows(IllegalArgumentException::class.java) {
        kotlinx.coroutines.runBlocking { runtime.simulatePlatformEvent(event, data(refused)) }
      }
    }
    assertEquals("connected", runtime.cast("state"))
    assertTrue(
      runtime.simulatePlatformEvent("cast.sessionEnded", data("""{$session,"positionMs":1500}""")),
    )
    runCurrent()
    assertEquals("notConnected", runtime.cast("state"))
    runtime.close()
  }
}
