package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import java.io.File
import java.io.IOException
import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** Voice notes (#4055) through the controller, with a microphone that records on paper. */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class PrototypeAudioRecorderModuleTest {
  @get:Rule val folder = TemporaryFolder()
  private val json = Json { ignoreUnknownKeys = true }

  private class FakeMicrophone : PrototypeMicrophone {
    var allowed = true
    var refusal: Exception? = null
    var level = 0.5
    var silent = false
    val opened = mutableListOf<Take>()
    val open
      get() = opened.count { !it.released }

    inner class Take(val file: File, val onFailed: () -> Unit) : PrototypeMicrophoneRecording {
      var released = false

      override fun peak() = level

      override fun finish() {
        check(!silent) { "stop failed" }
        file.writeBytes(byteArrayOf(1, 2, 3))
      }

      override fun release() {
        released = true
      }
    }

    override fun granted() = allowed

    override fun record(file: File, onFailed: () -> Unit): PrototypeMicrophoneRecording {
      refusal?.let { throw it }
      return Take(file, onFailed).also(opened::add)
    }
  }

  private val microphone = FakeMicrophone()
  private val replies = mutableListOf<Pair<Boolean, String?>>()
  private val sink = PrototypeResultSink { _, success, error -> replies += success to error }
  private val events = mutableListOf<PrototypeEvent>()
  private var nextId = 0
  private val itemRoot by lazy { folder.newFolder("items") }
  private val recordingRoot by lazy { folder.newFolder("recordings") }
  private val limits = PrototypeMediaLimits(maxCount = 2)
  private val store by lazy {
    DefaultPrototypeMediaStore(
      PrototypeAssetDirectory(itemRoot),
      newId = { "item-${++nextId}" },
      clock = { "2026-12-26T00:00:00Z" },
      limits,
    )
  }
  private val media by lazy { PrototypeDeviceMedia(store, { _, _ -> PrototypeMediaFacts() }) }
  private var blocked = false
  private lateinit var controller: PrototypeController

  private fun TestScope.start() {
    val recorder =
      PrototypeAudioRecorderModule(
        microphone,
        PrototypeRecordingFiles(recordingRoot),
        { file, durationMs, prototype, wanted ->
          media.keepRecording(
            file,
            PrototypeAudioRecorderModule.MIME_TYPE,
            durationMs,
            prototype,
            { id, block -> controller.whileShown(id, block) },
            wanted,
          )
        },
        media::lookup,
        EmptyCoroutineContext,
        { testScheduler.currentTime },
      )
    controller =
      PrototypeController(
        FakePrototypeHost(),
        sink,
        clock = { testScheduler.currentTime },
        lifecycle = PrototypeLifecycle(FakePrototypeTimer(), 500, isBlocked = { blocked }),
        eventSink = { events += it },
        departedMedia = media::departed,
        requestScope = backgroundScope,
        hostFactory = { FakePrototypeHost() },
        platform = Platform(listOf(recorder)),
      )
  }

  private fun spec(id: String = "note", maxMs: Int? = null): PrototypeSpec {
    val args = maxMs?.let { """"maxDurationMs":{"value":$it}""" }.orEmpty()
    fun button(name: String, into: String = "") =
      """{"type":"button","id":"$name","label":"$name","onTap":[
        {"type":"platform","call":"audioRecorder.$name","args":{${if (name == "start") args else ""}},
        "statusKey":"$name"$into}]}"""
    return json.decodeFromString(
      """{"id":"$id","window":{"placement":{"type":"fullscreen"}},"data":{"note":{}},
        "state":{"start":"","stop":"","cancel":""},
        "requires":{"platform":["audioRecorder"],
          "permissions":[{"name":"microphone","purpose":"Record a voice note"}]},
        "platform":{"on":{"audioRecorder.statusChanged":[{"type":"emit","name":"changed"}]}},
        "root":{"type":"column","children":[
          ${button("start")},${button("stop", ""","into":"/data/note"""")},${button("cancel")}]}}""",
    )
  }

  private suspend fun show(spec: PrototypeSpec, replaceOthers: Boolean = true) {
    controller.show(null, spec, replaceOthers = replaceOthers)
    assertTrue(replies.last().second.orEmpty(), replies.last().first)
  }

  private suspend fun TestScope.tap(node: String, runtime: PrototypeRuntime = runtime()) {
    val button =
      (runtime.current.spec.root as PrototypeColumnNode).children.first { it.id == node }
    controller.interact(runtime, PrototypeInteraction.Tap(checkNotNull(button.onTap)))
    runCurrent()
  }

  private fun runtime() = checkNotNull(controller.activeRuntime)

  private fun state(runtime: PrototypeRuntime = runtime()) =
    runtime.current.platformState.getValue("audioRecorder").jsonObject

  private fun status(runtime: PrototypeRuntime = runtime()) =
    state(runtime).getValue("status").jsonPrimitive.content

  private fun elapsed() = state().getValue("elapsedMs").jsonPrimitive.long

  private fun note() = runtime().current.spec.data?.get("note")?.jsonObject.orEmpty()

  private fun data() = runtime().current.spec.data.toString()

  private fun assertNothingLeft() {
    assertEquals(0, microphone.open)
    assertEquals(emptyList<String>(), recordingRoot.list().orEmpty().toList())
  }

  private fun assertNoItem() {
    assertNothingLeft()
    assertEquals(emptyList<PrototypeMediaItem>(), store.list())
  }

  @Test
  fun `a voice note is metered, then lands in data as an audio item`() = runTest {
    start()
    show(spec())
    assertEquals("stopped", status())
    tap("start")
    assertEquals("recording", status())
    assertEquals(1, microphone.open)
    advanceTimeBy(1_201)
    assertEquals(1_200, elapsed())
    assertEquals(0.5, state().getValue("level").jsonPrimitive.double, 0.0)
    microphone.level = 1.5
    advanceTimeBy(100)
    assertEquals(1.0, state().getValue("level").jsonPrimitive.double, 0.0)
    tap("stop")
    assertEquals("stopped", status())
    assertEquals(0.0, state().getValue("level").jsonPrimitive.double, 0.0)
    val item = store.list().single()
    assertEquals(item.toJson(), JsonObject(note()))
    assertEquals(PrototypeMediaKind.AUDIO, item.kind)
    assertEquals(PrototypeMediaSource.MICROPHONE, item.source)
    assertEquals("audio/mp4", item.mimeType)
    assertEquals(1_301L, item.durationMs)
    assertEquals(listOf(item), media.list("note"))
    assertNothingLeft()
    // One event per change of status, none for the metering.
    assertEquals(2, events.count { it.name == "changed" })
  }

  @Test
  fun `cancel leaves nothing, and is fine with nothing to cancel`() = runTest {
    start()
    show(spec())
    tap("cancel")
    assertEquals("success", runtime().publicState["cancel"].text())
    tap("start")
    advanceTimeBy(500)
    tap("cancel")
    assertEquals("stopped", status())
    assertEquals(0, elapsed())
    assertNoItem()
    tap("stop")
    assertTrue(data(), "unavailable" in data())
    advanceTimeBy(1_000)
    assertEquals("stopped", status())
  }

  @Test
  fun `a recording ends at its limit and waits for stop`() = runTest {
    start()
    show(spec(maxMs = 250))
    tap("start")
    advanceTimeBy(251)
    assertEquals("stopped", status())
    assertEquals(250, elapsed())
    assertEquals(0, microphone.open)
    advanceTimeBy(5_000)
    tap("stop")
    assertEquals(250, note().getValue("durationMs").jsonPrimitive.int)
    assertNothingLeft()
  }

  @Test
  fun `a new start drops one nobody collected`() = runTest {
    start()
    show(spec(maxMs = 100))
    tap("start")
    advanceTimeBy(150)
    tap("start")
    assertEquals(1, recordingRoot.list().orEmpty().size)
    assertEquals("recording", status())
  }

  @Test
  fun `one recording runs at a time, across prototypes too`() = runTest {
    start()
    show(spec())
    val first = runtime()
    tap("start")
    tap("start")
    assertEquals("error", runtime().publicState["start"].text())
    assertEquals("recording", status())
    show(spec("other"), replaceOthers = false)
    val second = runtime()
    assertNotSame(first, second)
    tap("start", second)
    assertEquals("error", second.publicState["start"].text())
    assertEquals("stopped", status(second))
    assertEquals(1, microphone.opened.size)
    tap("cancel", first)
    tap("start", second)
    assertEquals("recording", status(second))
  }

  @Test
  fun `a refused permission is an error that says so`() = runTest {
    start()
    show(spec())
    microphone.allowed = false
    tap("start")
    assertEquals("permission_denied", status())
    assertEquals("error", runtime().publicState["start"].text())
    assertTrue(microphone.opened.isEmpty())
    assertNoItem()
    microphone.allowed = true
    tap("start")
    assertEquals("recording", status())
  }

  @Test
  fun `a microphone that can't be opened frees the slot`() = runTest {
    start()
    show(spec())
    for (refusal in listOf(IOException("prepare"), RuntimeException("start failed"))) {
      microphone.refusal = refusal
      tap("start")
      assertEquals("error", status())
      assertNoItem()
    }
    microphone.refusal = null
    tap("start")
    assertEquals("recording", status())
  }

  @Test
  fun `a recorder that dies or hears nothing is an error, not an empty item`() = runTest {
    start()
    show(spec())
    tap("start")
    microphone.opened.last().onFailed()
    runCurrent()
    assertEquals("error", status())
    assertNoItem()
    microphone.silent = true
    tap("start")
    tap("stop")
    assertEquals("error", status())
    assertTrue(data(), "platform_error" in data())
    assertNoItem()
    // The first recorder's failure is old news by now.
    microphone.silent = false
    tap("start")
    microphone.opened.first().onFailed()
    assertEquals("recording", status())
  }

  @Test
  fun `a full store refuses the recording and keeps no file`() = runTest {
    start()
    show(spec())
    repeat(limits.maxCount) {
      tap("start")
      tap("stop")
    }
    assertEquals(limits.maxCount, store.list().size)
    tap("start")
    tap("stop")
    assertEquals("error", status())
    assertEquals(limits.maxCount, store.list().size)
    assertNothingLeft()
  }

  @Test
  fun `a dismissal, a replacement and a lost connection each close the microphone`() = runTest {
    start()
    val ends =
      listOf<suspend () -> Unit>(
        { controller.dismiss(null, "note", null) },
        { controller.show(null, spec()) },
        { controller.show(null, spec("other")) },
        { controller.onClientCountChanged(0) },
      )
    for (end in ends) {
      show(spec())
      tap("start")
      advanceTimeBy(300)
      assertEquals(1, microphone.open)
      end()
      runCurrent()
      assertNoItem()
    }
  }

  @Test
  fun `a finished recording goes with its prototype`() = runTest {
    start()
    show(spec())
    tap("start")
    tap("stop")
    assertEquals(1, store.list().size)
    controller.dismiss(null, "note", null)
    runCurrent()
    assertNoItem()
  }

  @Test
  fun `a patch that takes stop away ends the recording, another patch doesn't`() = runTest {
    start()
    show(spec())
    tap("start")
    patch("""{"op":"add","path":"/data/more","value":1}""")
    assertEquals("recording", status())
    patch("""{"op":"replaceNode","id":"stop","node":{"type":"text","id":"stop","text":"Gone"}}""")
    runCurrent()
    assertEquals("stopped", status())
    assertNoItem()
  }

  private suspend fun patch(op: String) {
    controller.patch(null, "note", null, Json.parseToJsonElement("[$op]").jsonArray)
    assertTrue(replies.last().second.orEmpty(), replies.last().first)
  }

  @Test
  fun `a hidden prototype stops recording, keeps the note and can't start another`() = runTest {
    start()
    show(spec())
    tap("start")
    advanceTimeBy(400)
    blocked = true
    controller.onConfigurationChanged()
    runCurrent()
    assertEquals(0, microphone.open)
    assertEquals("stopped", status())
    tap("start")
    assertEquals(0, microphone.open)
    assertEquals("error", runtime().publicState["start"].text())
    blocked = false
    controller.onConfigurationChanged()
    tap("stop")
    assertEquals(400, note().getValue("durationMs").jsonPrimitive.int)
    tap("start")
    assertEquals(1, microphone.open)
  }

  @Test
  fun `a host answers stop with its own audio file`() = runTest {
    start()
    show(spec())
    val audio = injected("audio/mpeg")
    val picture = injected("image/png")
    for (bad in
      listOf(
        """{"media":["${picture.id}"]}""",
        """{"media":["media:gone"]}""",
        """{"media":["${audio.id}","${audio.id}"]}""",
        "{}",
      )) {
      queue("audioRecorder.stop", bad)
      assertFalse(bad, replies.last().first)
    }
    queue("audioRecorder.start", """{"media":["${audio.id}"]}""")
    assertFalse(replies.last().first)
    queue("audioRecorder.start", "{}")
    assertTrue(replies.last().second.orEmpty(), replies.last().first)
    queue("audioRecorder.stop", """{"media":["${audio.id}"]}""")
    assertTrue(replies.last().second.orEmpty(), replies.last().first)
    tap("start")
    assertEquals("recording", status())
    assertTrue(microphone.opened.isEmpty())
    tap("stop")
    assertEquals("stopped", status())
    assertEquals(audio.toJson(), JsonObject(note()))
  }

  @Test
  fun `a scripted stop ends the real recording`() = runTest {
    start()
    show(spec())
    val audio = injected("audio/mpeg")
    queue("audioRecorder.stop", """{"media":["${audio.id}"]}""")
    tap("start")
    assertEquals(1, microphone.open)
    tap("stop")
    assertEquals(audio.toJson(), JsonObject(note()))
    assertEquals(listOf(audio), media.list("note"))
    assertEquals(1, store.list().size)
    assertNothingLeft()
  }

  private suspend fun queue(call: String, result: String) =
    controller.queueCallOutcome(
      null,
      "note",
      call,
      buildJsonObject { put("result", Json.parseToJsonElement(result)) },
    )

  private fun injected(mimeType: String): PrototypeMediaItem {
    val file = folder.newFile().apply { writeBytes(byteArrayOf(7)) }
    val info = PrototypeMediaInfo("up", mimeType, 1, file.name)
    return media.add(PrototypeTakenMedia(info, file), null).also { media.claim(it, "note") }
  }

  @Test
  fun `leftovers of an earlier process go at the start`() {
    val files = PrototypeRecordingFiles(File(recordingRoot, "new"))
    files.purgeLeftovers()
    val left = files.create()
    assertTrue(left.isFile)
    files.purgeLeftovers()
    assertFalse(left.exists())
  }

  private fun PrototypeScalar?.text() = (this as? PrototypeScalar.Text)?.value
}
