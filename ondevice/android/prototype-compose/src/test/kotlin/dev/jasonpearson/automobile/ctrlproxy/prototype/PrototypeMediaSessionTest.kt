package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.protocol.PrototypeVideoPlayerNode
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatform
import java.io.File
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** The players of one runtime on a fake engine: no decoder, and no clock but the test's (#4078). */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
class PrototypeMediaSessionTest {
  private val engine = FakeVideoEngine()
  private val events = mutableListOf<PlatformEvent>()

  private fun TestScope.session(
    spec: String? = null,
    pictureInPicture: PrototypePictureInPicture? = null,
    remote: PrototypeRemoteMedia? = null,
  ): PrototypeMediaSession {
    val main = UnconfinedTestDispatcher(testScheduler)
    val files = PrototypeMediaUris { id -> if (id == "gone") null else "file:///$id.mp4" }
    val session =
      PrototypeMediaModule(engine, files, main, pictureInPicture, remote).session(backgroundScope)
        as PrototypeMediaSession
    backgroundScope.launch(main) {
      // A player left playing would tick on, and `runTest` waits until nothing is scheduled.
      try {
        session.events.collect { events += it }
      } finally {
        session.close()
      }
    }
    session.configure(spec(spec ?: players("main" to """{"asset":"clip"}""")))
    return session
  }

  private fun players(vararg sources: Pair<String, String>, more: String = "") =
    sources.joinToString(",") { (id, source) ->
      """"$id":{"kind":"video","source":$source$more}"""
    }

  private fun spec(players: String, data: String = "{}"): PrototypeSpec =
    Json.decodeFromString(
      """{"id":"clips","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},
        "data":$data,"media":{"players":{$players}},"root":{"type":"text","text":"Clips"}}""",
    )

  private fun PrototypeMediaSession.player(id: String = "main") =
    state.value["players"]?.jsonObject?.get(id)?.jsonObject

  private fun PrototypeMediaSession.text(key: String, id: String = "main") =
    player(id)?.get(key)?.jsonPrimitive?.content

  private suspend fun PrototypeMediaSession.does(call: String, args: String = "") =
    call(
      PlatformCall(
        "1",
        "media.$call",
        Json.parseToJsonElement("""{"player":"main"$args}""").jsonObject,
      ),
    )

  private fun PlatformCallResult.message() = (this as PlatformCallResult.Failure).error.message

  private fun slot(
    id: String,
    source: String? = """{"asset":"$id"}""",
    options: PrototypeVideoOptions = PrototypeVideoOptions(),
  ) = PrototypeVideoSlot(id, source?.let { Json.parseToJsonElement(it).jsonObject }, options)

  @Test
  fun `the module advertises players and no queue`() {
    assertEquals(
      setOf("prototype_platform_media_fullscreen_v1", "prototype_platform_media_v1"),
      PrototypePlatform(listOf(PrototypeMediaModule(engine))).registry.capabilities,
    )
  }

  @Test
  fun `a declared player loads its upload paused and tells its length once it is ready`() =
    runTest {
      val session = session()
      assertEquals("file:///clip.mp4", engine.players.single().uri)
      assertEquals(
        listOf("loading", "false", "-1"),
        listOf("status", "playing", "durationMs").map { session.text(it) },
      )
      engine.players.single().ready()
      assertEquals(
        listOf("ready", "10000", "0"),
        listOf("status", "durationMs", "positionMs").map { session.text(it) },
      )
    }

  @Test
  fun `play, seek, pause and stop reach the player and the state`() = runTest {
    val session = session()
    val player = engine.players.single().also { it.ready() }
    session.does("play")
    player.advance(1000)
    advanceTimeBy(300)
    assertEquals(listOf("true", "1000"), listOf("playing", "positionMs").map { session.text(it) })
    session.does("seek", ""","positionMs":99999""")
    session.does("seekBy", ""","deltaMs":-4000""")
    assertEquals(listOf(10_000L, 6000L), player.seeks)
    session.does("toggle")
    assertFalse(player.playing)
    session.does("stop")
    assertEquals("0", session.text("positionMs"))
    assertEquals(
      "media.next isn't supported here yet",
      session.does("next").message(),
    )
  }

  @Test
  fun `rate, volume, mute and loop reach the player, and outlive its reload`() = runTest {
    val session = session()
    session.does("setRate", ""","rate":2""")
    session.does("setVolume", ""","volume":0.5""")
    session.does("setLoop", ""","loop":true""")
    val player = engine.players.single()
    assertEquals(listOf(2.0, 0.5, true), listOf(player.rate, player.volume, player.loop))
    session.does("setMuted", ""","muted":true""")
    assertEquals(0.0, player.volume, 0.0)
    session.does("setMuted", ""","muted":false""")
    assertEquals(0.5, player.volume, 0.0)
    assertEquals("2.0", session.text("rate"))
  }

  @Test
  fun `the end is one status change and one ended event, and play starts over`() = runTest {
    val session = session()
    val player = engine.players.single().also { it.ready() }
    session.does("play")
    events.clear()
    player.advance(12_000)
    assertEquals(listOf("media.statusChanged", "media.ended"), events.map { it.name })
    assertEquals(
      """{"player":"main","status":"ended","playing":false,"positionMs":10000}""",
      events.first().data.toString(),
    )
    session.does("play")
    assertEquals(listOf("ready", "true"), listOf("status", "playing").map { session.text(it) })
    assertEquals(0L, player.positionMs)
  }

  @Test
  fun `a looping player never ends`() = runTest {
    val session = session(players("main" to """{"asset":"clip"}""", more = ""","loop":true"""))
    val player = engine.players.single().also { it.ready() }
    session.does("play")
    player.advance(12_000)
    assertEquals(2000L, player.positionMs)
    assertTrue(events.none { it.name == "media.ended" })
  }

  @Test
  fun `what can't be played is refused before a player exists, with the reason`() = runTest {
    val session =
      session(
        players(
          "main" to """{"url":"https://example.com/a.mp4"}""",
          "none" to """{"asset":"gone"}""",
          "tone" to """{"sample":"tone440"}""",
        ),
      )
    assertTrue(engine.players.isEmpty())
    assertEquals(
      listOf("blocked_egress", "source_not_found", "source_not_found"),
      listOf("main", "none", "tone").map { session.text("error", it) },
    )
    assertEquals(3, events.count { it.name == "media.error" })
    assertEquals(
      "blocked_egress: this app plays no media from a URL",
      session.does("play").message(),
    )
  }

  @Test
  fun `a player follows the file its data names, and nothing else in data`() = runTest {
    val session = session(players("main" to """{"data":"/data/note"}"""))
    assertEquals("error", session.text("status"))
    fun note(id: String, more: String = "") =
      Json.parseToJsonElement("""{"note":{"asset":"$id","durationMs":40}$more}""")
    session.useData(note("media:1"))
    val first = engine.players.single()
    assertEquals("file:///media:1.mp4", first.uri)
    first.ready()
    session.does("play")
    session.useData(note("media:1", ""","other":1"""))
    assertTrue("another value leaves it playing", first.playing)
    session.useData(note("media:2"))
    assertEquals(1, first.releases)
    assertEquals("file:///media:2.mp4", engine.live.single().uri)
    assertEquals(
      listOf("false", "0", "-1"),
      listOf("playing", "positionMs", "durationMs").map { session.text(it) },
    )
    // One failure: a player nothing changed for doesn't fail again.
    session.useData(note("gone"))
    session.useData(note("gone", ""","other":2"""))
    assertEquals("source_not_found", session.text("error"))
    assertEquals(2, events.count { it.name == "media.error" })
    assertTrue(engine.live.isEmpty())
  }

  @Test
  fun `a URL downloads first, and its player then does what was asked meanwhile`() = runTest {
    val file = kotlinx.coroutines.CompletableDeferred<File>()
    val urls = mutableListOf<String>()
    val source = """{"url":"https://example.com/a.mp4"}"""
    val session =
      session(players("main" to source)) {
        urls += it
        file.await()
      }
    assertEquals(listOf("https://example.com/a.mp4"), urls)
    assertTrue(engine.players.isEmpty())
    session.does("play")
    session.does("setRate", ""","rate":2""")
    assertEquals(listOf("loading", "true"), listOf("status", "playing").map { session.text(it) })
    file.complete(File("/cache/a"))
    val player = engine.players.single()
    assertEquals("file:/cache/a", player.uri)
    player.ready()
    assertTrue(player.playing)
    assertEquals("ready", session.text("status"))
    session.does("pause")
    assertFalse(player.playing)
    session.close()
    assertEquals(1, player.releases)
  }

  @Test
  fun `a download that fails is the player's error, and one nobody waits for is given up`() =
    runTest {
      val file = kotlinx.coroutines.CompletableDeferred<File>()
      val url = """{"data":"/data/u"}"""
      val session =
        session(players("main" to url)) {
          if (it.endsWith("bad")) throw PrototypeRemoteMediaException("network", "gone away")
          file.await()
        }
      fun data(name: String) = Json.parseToJsonElement("""{"u":"https://example.com/$name"}""")
      session.useData(data("bad"))
      assertEquals(listOf("error", "network"), listOf("status", "error").map { session.text(it) })
      assertEquals("network: gone away", session.does("play").message())
      session.useData(data("slow"))
      assertEquals("loading", session.text("status"))
      session.configure(spec(players("other" to """{"asset":"clip"}""")))
      file.complete(File("/cache/slow"))
      assertEquals("file:///clip.mp4", engine.players.single().uri)
    }

  @Test
  fun `without a transport a data source names an upload, and never a URL`() = runTest {
    val session = session()
    val sources = players("main" to """{"data":"/data/a"}""", "far" to """{"data":"/data/b"}""")
    session.configure(spec(sources, data = """{"a":"clip","b":"https://example.com/a.mp4"}"""))
    assertEquals("file:///clip.mp4", engine.live.single().uri)
    assertEquals("blocked_egress", session.text("error", "far"))
  }

  @Test
  fun `a player that fails gives up its decoder and tries again when the spec is shown again`() =
    runTest {
      val session = session()
      engine.players.single().fail("decode", "bad frame")
      assertEquals(listOf("error", "decode"), listOf("status", "error").map { session.text(it) })
      assertTrue(engine.live.isEmpty())
      assertEquals("decode: bad frame", session.does("play").message())
      session.configure(spec(players("main" to """{"asset":"clip"}""")))
      assertEquals(1, engine.live.size)
      assertNull(session.text("error"))
    }

  @Test
  fun `a player the spec drops is released, and one it keeps goes on`() = runTest {
    val keep = "main" to """{"asset":"clip"}"""
    val session = session(players(keep, "other" to """{"asset":"other"}"""))
    val (main, other) = engine.players
    session.does("play")
    session.configure(spec(players(keep)))
    assertEquals(listOf(0, 1), listOf(main.releases, other.releases))
    assertTrue(main.playing)
    assertNull(session.player("other"))
  }

  @Test
  fun `closing the runtime releases every player once and nothing late is heard`() = runTest {
    val session = session(players("main" to """{"asset":"a"}""", "b" to """{"asset":"b"}"""))
    session.enter(slot("inline"))
    session.does("play")
    events.clear()
    session.detach()
    session.close()
    assertEquals(listOf(1, 1, 1), engine.players.map { it.releases })
    engine.players.forEach { it.late() }
    session.enter(slot("after"))
    session.configure(spec(players("main" to """{"asset":"a"}""")))
    assertEquals(3, engine.players.size)
    assertTrue(events.isEmpty())
    assertEquals("media is closed", session.does("play").message())
  }

  @Test
  fun `a node's own player goes with the node`() = runTest {
    val session = session()
    val slot = slot("inline", options = PrototypeVideoOptions(startMs = 1500, muted = true))
    session.enter(slot)
    val player = engine.players.last()
    assertEquals(listOf(1500L, 0.0), listOf(player.positionMs, player.volume))
    assertEquals("loading", session.text("status", "inline"))
    session.leave(slot)
    assertEquals(1, player.releases)
    assertNull(session.player("inline"))
    assertEquals(0, engine.players.first().releases)
  }

  @Test
  fun `a node composed before the spec arrives gets its player with it`() = runTest {
    val main = UnconfinedTestDispatcher(testScheduler)
    val session =
      PrototypeMediaModule(engine, { "file:///$it" }, main).session(this) as PrototypeMediaSession
    session.enter(slot("inline"))
    session.enter(slot("main", source = null, PrototypeVideoOptions(muted = true)))
    assertTrue(engine.players.isEmpty())
    session.configure(spec(players("main" to """{"asset":"clip"}""")))
    assertEquals(listOf("file:///clip", "file:///inline"), engine.live.map { it.uri })
    assertEquals(0.0, engine.players.first().volume, 0.0)
    session.close()
  }

  /** The session of another show of the same prototype, after [old]'s. */
  private fun TestScope.shownAgain(old: PrototypeMediaSession, players: String) =
    (PrototypeMediaModule(
        engine,
        // A show uploads its assets again, each under a new file name.
        { id -> "file:///$id-again.mp4" },
        UnconfinedTestDispatcher(testScheduler),
      )
      .session(backgroundScope) as PrototypeMediaSession)
      .also {
        it.takeOver(old)
        old.close()
        it.configure(spec(players))
      }

  @Test
  fun `another show goes on with the players whose source stays`() = runTest {
    val more = ""","other":{"kind":"video","source":{"asset":"%s"}}"""
    val main = players("main" to """{"asset":"clip"}""")
    val old = session(main + more.format("a"))
    engine.players.forEach { it.ready() }
    old.does("setRate", ""","rate":2""")
    old.does("play")
    engine.players[0].advance(700)
    old.does("seek", ""","player":"other","positionMs":300""")
    val new = shownAgain(old, main + more.format("b"))
    assertEquals(listOf(1, 1, 0, 0), engine.players.map { it.releases })
    assertEquals("at twice the rate", "1400", new.text("positionMs"))
    assertEquals("true", new.text("playing"))
    assertEquals(2.0, engine.players[2].rate, 0.0)
    assertEquals("another file starts at its start", "0", new.text("positionMs", "other"))
    assertEquals("false", new.text("playing", "other"))
    new.close()
  }

  @Test
  fun `a player that had ended stays at its end without ending again`() = runTest {
    val main = players("main" to """{"asset":"clip"}""")
    val old = session(main)
    engine.players[0].ready()
    old.does("play")
    engine.players[0].advance(10_000)
    val new = shownAgain(old, main)
    val heard = mutableListOf<PlatformEvent>()
    backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) {
      new.events.collect { heard += it }
    }
    assertEquals(10_000L, engine.players[1].positionMs)
    engine.players[1].ended()
    assertEquals("ended", new.text("status"))
    assertTrue(heard.none { it.name == "media.ended" })
    new.does("play")
    assertEquals(0L, engine.players[1].positionMs)
    new.close()
  }

  @Test
  fun `more players than decoders take turns, the longest unused first`() = runTest {
    val session = session(players("main" to """{"asset":"m"}"""))
    val slots = listOf("a", "b", "c", "d").map(::slot).onEach(session::enter)
    assertEquals(3, engine.live.size)
    session.does("play")
    engine.players.first().ready()
    engine.players.first().advance(700)
    session.toggle(slots[3])
    assertEquals(3, engine.live.size)
    assertEquals(3, engine.peak)
    assertEquals("a gave way, not the one that plays", 1, engine.players[1].releases)
    assertEquals("idle", session.text("status", "a"))
    session.does("pause")
    session.toggle(slots[0])
    session.toggle(slots[1])
    assertEquals("idle", session.text("status"))
    session.does("play")
    assertEquals("it goes on from where it was", 700L, engine.players.last().positionMs)
    assertEquals(3, engine.peak)
  }

  @Test
  fun `in a feed the most visible player plays, its neighbors load and the rest are released`() =
    runTest {
      val session = session(players("other" to """{"url":"https://example.com/a"}"""))
      val auto = PrototypeVideoOptions(autoplay = PrototypeVideoOptions.Autoplay.WHEN_VISIBLE)
      val feed = (0..5).map { slot("v$it", options = auto) }.onEach(session::enter)
      assertTrue("nothing is visible yet", engine.live.isEmpty())
      fun at(vararg shown: Double) = shown.forEachIndexed { index, it ->
        session.visible(feed[index], it, index * 100f)
      }
      at(1.0, 0.3, 0.0, 0.0, 0.0, 0.0)
      assertEquals(listOf("file:///v0.mp4"), engine.live.filter { it.playing }.map { it.uri })
      assertEquals(2, engine.live.size)
      at(0.0, 0.0, 0.1, 0.9, 0.0, 0.0)
      assertEquals(listOf("file:///v3.mp4"), engine.live.filter { it.playing }.map { it.uri })
      assertEquals(
        setOf("file:///v2.mp4", "file:///v3.mp4", "file:///v4.mp4"),
        engine.live.map { it.uri }.toSet(),
      )
      session.toggle(feed[3])
      session.visible(feed[3], 0.95, 290f)
      assertTrue("a pause by hand stands", engine.live.none { it.playing })
      at(0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
      assertTrue(engine.live.isEmpty())
      assertEquals(3, engine.peak)
    }

  @Test
  fun `nothing plays off screen, and what did goes on when it is back`() = runTest {
    val session = session(players("main" to """{"asset":"a"}""", "b" to """{"asset":"b"}"""))
    val (main, other) = engine.players
    session.does("play")
    session.onForeground(false)
    assertFalse(main.playing)
    session.onForeground(true)
    assertEquals(listOf(true, false), listOf(main.playing, other.playing))
  }

  @Test
  fun `a simulated end or error moves the player and is not sent twice`() = runTest {
    val session = session()
    engine.players.single().ready()
    session.does("play")
    events.clear()
    fun event(name: String, more: String = "") =
      PlatformEvent(name, Json.parseToJsonElement("""{"player":"main"$more}""") as JsonObject)
    assertTrue(session.simulate(event("media.ended")))
    assertEquals(listOf("ended", "10000"), listOf("status", "positionMs").map { session.text(it) })
    assertFalse(session.simulate(event("media.error", ""","code":"tired"""")))
    assertTrue(session.simulate(event("media.error", ""","code":"network"""")))
    assertEquals("network", session.text("error"))
    assertFalse(session.simulate(event("media.statusChanged", ""","status":"ready"""")))
    assertTrue(events.isEmpty())
    assertTrue(engine.live.isEmpty())
  }

  private val tracks =
    listOf(
        """{"id":"en","language":"en","label":"English","source":{"data":"/data/cues"}}""",
        """{"id":"es","language":"es","label":"Español","source":{"asset":"words"}}""",
        """{"id":"bad","language":"fr","label":"Français","source":{"asset":"gone"}}""",
      )
      .map { Json.parseToJsonElement(it).jsonObject }

  @Test
  fun `captions come from data or a file and follow the position`() = runTest {
    val words = File.createTempFile("words", ".vtt")
    words.writeText("WEBVTT\n\n00:01.000 --> 00:02.000\n<i>Hola</i>\n")
    val files = PrototypeMediaUris { id ->
      when (id) {
        "gone" -> null
        "words" -> words.toURI().toString()
        else -> "file:///$id.mp4"
      }
    }
    val main = UnconfinedTestDispatcher(testScheduler)
    val session =
      PrototypeMediaModule(engine, files, main).session(backgroundScope) as PrototypeMediaSession
    fun data(text: String) = """{"cues":[{"startMs":0,"endMs":1500,"text":"$text"}]}"""
    session.configure(spec("", data("Hello")))
    val source = Json.parseToJsonElement("""{"asset":"a"}""").jsonObject
    val slot = PrototypeVideoSlot("main", source, PrototypeVideoOptions(), tracks)
    session.enter(slot)
    engine.players.single().ready()
    assertNull("captions start off", slot.picture.caption)

    session.does("setCaptions", ""","track":"en"""")
    assertEquals("Hello" to "en", slot.picture.caption to session.text("captionTrack"))
    session.useData(Json.parseToJsonElement(data("Hi")))
    assertEquals("a write to /data shows", "Hi", slot.picture.caption)

    session.nextCaptions(slot)
    assertNull(slot.picture.caption)
    session.seek(slot, 1000)
    assertEquals("Hola", slot.picture.caption)
    session.seek(slot, 2000)
    assertNull(slot.picture.caption)

    assertEquals(
      "unknown_track: de",
      session.does("setCaptions", ""","track":"de"""").message(),
    )
    assertTrue(session.does("setCaptions", ""","track":"bad"""") is PlatformCallResult.Failure)
    assertEquals("a refusal changes nothing", "es", session.text("captionTrack"))
    session.nextCaptions(slot)
    assertEquals("one that can't be read is passed over", "", session.text("captionTrack"))
    session.close()
    words.delete()
  }

  @Test
  fun `one player fills the window at a time, as long as a node draws it`() = runTest {
    val session = session()
    val main = slot("main", source = null)
    assertEquals(
      "no videoPlayer on screen shows 'main'",
      session.does("enterFullscreen").message(),
    )
    session.enter(main)
    session.does("enterFullscreen")
    assertEquals(main to "true", session.fullscreen.value to session.text("fullscreen"))

    val other = slot("other")
    session.enter(other)
    session.toggleFullscreen(other)
    assertEquals(other to "false", session.fullscreen.value to session.text("fullscreen"))
    session.does("exitFullscreen")
    assertEquals("another player's call leaves it", other, session.fullscreen.value)
    session.leave(other)
    assertNull(session.fullscreen.value)

    session.toggleFullscreen(main)
    session.exitFullscreen()
    session.toggleFullscreen(main)
    engine.players.first().fail("decode", "broken")
    assertNull("a player that fails says so in its place", session.fullscreen.value)
    assertTrue(session.does("enterFullscreen") is PlatformCallResult.Failure)
    assertEquals(
      listOf("main true", "main false", "other true", "other false") +
        List(2) { listOf("main true", "main false") }.flatten(),
      events
        .filter { it.name == "media.fullscreenChanged" }
        .map { event ->
          listOf("player", "fullscreen").joinToString(" ") {
            event.data.jsonObject.getValue(it).jsonPrimitive.content
          }
        },
    )
  }

  private fun pipNode(id: String) =
    PrototypeVideoPlayerNode(id = id, player = id, pictureInPicture = true)

  @Test
  fun `only a host with a small window advertises picture-in-picture`() = runTest {
    val module = PrototypeMediaModule(engine, pictureInPicture = FakePictureInPicture())
    val pip = "prototype_platform_media_pip_v1"
    assertTrue(pip in PrototypePlatform(listOf(module)).registry.capabilities)
    val session = session()
    session.enter(slot("main", source = null))
    assertTrue(session.does("enterPictureInPicture") is PlatformCallResult.Failure)
  }

  @Test
  fun `a player takes the small window and goes back to where it was`() = runTest {
    val window = FakePictureInPicture()
    val session = session(pictureInPicture = window)
    val main = slot("main", source = null)
    assertEquals(
      "no videoPlayer on screen shows 'main'",
      session.does("enterPictureInPicture").message(),
    )
    session.enter(main)
    window.refuses = true
    assertEquals(
      "the system refused picture-in-picture",
      session.does("enterPictureInPicture").message(),
    )
    assertNull(session.fullscreen.value)
    window.refuses = false

    session.does("enterFullscreen")
    session.startPictureInPicture(main)
    assertTrue(main.small)
    assertEquals(
      listOf("true", "true"),
      listOf("fullscreen", "pictureInPicture").map { session.text(it) },
    )
    window.active.value = false
    assertEquals("it fills the big window again", main, session.fullscreen.value)
    assertFalse(main.small)
    session.exitFullscreen()

    session.startPictureInPicture(main)
    session.leave(main)
    assertNull("a node that goes gives the window up", session.fullscreen.value)
    assertEquals(
      listOf("true", "false", "true", "false"),
      events
        .filter { it.name == "media.pictureInPictureChanged" }
        .map { it.data.jsonObject.getValue("pictureInPicture").jsonPrimitive.content },
    )
  }

  @Test
  fun `leaving the app keeps the playing video of a node that asks for it`() = runTest {
    val window = FakePictureInPicture()
    val session = session(pictureInPicture = window)
    val main = slot("main", source = null)
    session.enter(main)
    session.does("play")
    engine.players.single().ready()
    assertFalse("the node didn't ask", window.onLeave)
    window.active.value = true
    assertNull("nothing takes a window that opened for another reason", session.fullscreen.value)
    window.active.value = false

    main.node = pipNode("main")
    session.does("play")
    assertTrue(window.onLeave)
    window.active.value = true
    assertEquals(main, session.fullscreen.value)
    window.active.value = false
    session.does("pause")
    assertFalse("a paused one has nothing to go on with", window.onLeave)
  }
}
