package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PrototypePlatform as RuntimePlatform
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLog

@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [33])
class PrototypeShareModuleTest {
  private class FakeSheet(var answer: suspend () -> PrototypeShareOutcome) : PrototypeShareSheet {
    val opened = mutableListOf<PrototypeShareContent>()

    override suspend fun open(content: PrototypeShareContent): PrototypeShareOutcome {
      opened += content
      return answer()
    }
  }

  private class FakeAssets(private val held: Map<String, ByteArray>) : PrototypeAssetSource {
    /** Ids that are listed but whose bytes the system evicted. */
    var evicted = emptySet<String>()

    override fun lookup(id: String) =
      held[id]?.let { PrototypeAssetInfo(id, "application/octet-stream", it.size) }

    override fun read(id: String) = held[id].takeIf { id !in evicted }

    override fun setChangeListener(listener: PrototypeAssetChangeListener?) = Unit
  }

  private val png = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 1, 2)
  private val pdf = "%PDF-1".toByteArray()
  private val assets = FakeAssets(mapOf("photo" to png, "receipt" to pdf))
  private val sheet = FakeSheet { PrototypeShareOutcome.Shared("com.example.mail") }
  private val events = mutableListOf<PrototypeEvent>()
  private val warnings = mutableListOf<String>()

  private fun json(text: String) = Json.parseToJsonElement(text).jsonObject

  private fun TestScope.module() =
    PrototypeShareModule(sheet, StandardTestDispatcher(testScheduler)).also { it.useAssets(assets) }

  private suspend fun PrototypeShareModule.open(args: String) =
    call(PlatformCall("c", "share.open", json(args)))

  private fun failure(result: PlatformCallResult) = (result as PlatformCallResult.Failure).error

  @Test
  fun `a chosen target is reported with a summary of what was shared`() = runTest {
    val result = module().open("""{"text":"Hi","url":"https://example.com/a","subject":"Look"}""")
    val content = sheet.opened.single()
    assertEquals("Hi", content.text)
    assertEquals("https://example.com/a", content.url)
    assertEquals("Look", content.subject)
    assertTrue(content.streams.isEmpty())
    assertEquals(
      json(
        """{"outcome":"shared","target":"com.example.mail","items":{"text":"Hi",
        "url":"https://example.com/a","subject":"Look","images":0,"files":[],"contact":false}}""",
      ),
      (result as PlatformCallResult.Success).value,
    )
  }

  @Test
  fun `a target the system does not name is left out`() = runTest {
    sheet.answer = { PrototypeShareOutcome.Shared(null) }
    val value = (module().open("""{"text":"Hi"}""") as PlatformCallResult.Success).value.jsonObject
    assertEquals(JsonPrimitive("shared"), value["outcome"])
    assertFalse("target" in value)
  }

  @Test
  fun `images, files and a contact become typed streams`() = runTest {
    val result =
      module()
        .open(
          """{"images":["photo"],"contact":{"name":"Ada"},
          "files":[{"asset":"receipt","name":"r.pdf","mimeType":"application/pdf"}]}""",
        )
    val streams = sheet.opened.single().streams
    assertEquals(
      listOf(
        "image-1.png" to "image/png",
        "r.pdf" to "application/pdf",
        "contact.vcf" to "text/x-vcard",
      ),
      streams.map { it.name to it.mimeType },
    )
    assertArrayEquals(png, streams[0].bytes)
    assertArrayEquals(pdf, streams[1].bytes)
    assertTrue(String(streams[2].bytes).contains("FN:Ada"))
    assertEquals(
      json(
        """{"images":1,"contact":true,
        "files":[{"name":"r.pdf","mimeType":"application/pdf","bytes":6}]}""",
      ),
      (result as PlatformCallResult.Success).value.jsonObject["items"],
    )
  }

  @Test
  fun `an image format is read from its first bytes`() {
    fun type(vararg bytes: Int, declared: String? = null) =
      shareImageType(ByteArray(bytes.size) { bytes[it].toByte() }, declared).mimeType
    assertEquals("image/jpeg", type(0xFF, 0xD8, 0xFF, 0xE0))
    assertEquals("image/gif", type(0x47, 0x49, 0x46, 0x38))
    assertEquals(
      "image/webp",
      shareImageType("RIFF....WEBP".toByteArray(), null).mimeType,
    )
    assertEquals("image/avif", type(0, 0, declared = "image/avif"))
    assertEquals("image/*", type(0, 0, declared = "application/octet-stream"))
  }

  @Test
  fun `every other ending is a typed failure`() = runTest {
    val cases =
      mapOf(
        PrototypeShareOutcome.Cancelled to PlatformErrorCode.CANCELLED,
        PrototypeShareOutcome.Busy to PlatformErrorCode.TOO_MANY_IN_FLIGHT,
        PrototypeShareOutcome.Unavailable to PlatformErrorCode.UNAVAILABLE,
        PrototypeShareOutcome.Failed to PlatformErrorCode.PLATFORM_ERROR,
      )
    for ((outcome, code) in cases) {
      sheet.answer = { outcome }
      assertEquals(code, failure(module().open("""{"text":"Hi"}""")).code)
    }
  }

  @Test
  fun `bad arguments and assets that are gone open no sheet`() = runTest {
    val module = module()
    assertEquals(PlatformErrorCode.INVALID_ARGS, failure(module.open("""{"subject":"x"}""")).code)
    assertEquals(
      PlatformErrorCode.INVALID_ARGS,
      failure(module.open("""{"images":["missing"]}""")).code,
    )
    assets.evicted = setOf("photo")
    assertEquals(
      PlatformErrorCode.PLATFORM_ERROR,
      failure(module.open("""{"images":["photo"]}""")).code,
    )
    assertTrue(sheet.opened.isEmpty())
  }

  @Test
  fun `each runtime reads its own assets`() = runTest {
    val template = module()
    val session = template.session(this) as PrototypeShareModule
    assertEquals(
      PlatformErrorCode.INVALID_ARGS,
      failure(session.open("""{"images":["photo"]}""")).code,
    )
    session.useAssets(assets)
    assertTrue(session.open("""{"images":["photo"]}""") is PlatformCallResult.Success)
  }

  private val spec =
    PrototypeSpec(
      "share",
      PrototypeWindow(PrototypeFullscreenPlacement()),
      root = PrototypeTextNode(text = "Share"),
      requires = PrototypeRequires(platform = listOf("share", "secureStorage")),
      state =
        mapOf(
          "status" to PrototypeScalar.Text("idle"),
          "seen" to PrototypeScalar.Text("no"),
          "user" to PrototypeScalar.Text("Ada"),
          "token" to PrototypeScalar.Text("hunter2"),
        ),
      data = json("""{"title":"Post","photo":"photo","result":"old"}"""),
      storage = PrototypeStorageBlock(1, listOf("state:user"), listOf("state:token")),
    )

  private fun action(args: String = """{"text":{"value":"Hi"}}""", timeoutMs: Int? = null) =
    PrototypePlatformAction(
      "share.open",
      json(args),
      into = "/data/result",
      statusKey = "status",
      timeoutMs = timeoutMs,
      onError = listOf(PrototypeSetStateAction("seen", PrototypeScalar.Text("error"))),
    )

  private fun TestScope.runtime(spec: PrototypeSpec = this@PrototypeShareModuleTest.spec) =
    PrototypeRuntime(
        spec,
        sink = { events += it },
        nextSequence = { 1L },
        warn = { warnings += it },
        requestScope = backgroundScope,
        clock = { testScheduler.currentTime },
        monotonicMs = { testScheduler.currentTime },
        uploadAssets = assets,
        platform = RuntimePlatform(listOf(module())),
      )
      .also { it.startPlatformModules() }

  private suspend fun PrototypeRuntime.tap(action: PrototypeAction) =
    handle(PrototypeInteraction.Tap(listOf(action)))

  private fun outcomes() = events.filter { it.name == "prototype_platform" }.map { it.payload!! }

  private fun errorCode() =
    outcomes().single().jsonObject["error"]!!.jsonObject["code"]!!.jsonPrimitive.content

  @Test
  fun `placeholders read state and data but never a secure value`() = runTest {
    val runtime = runtime()
    runtime.tap(
      action(
        """{"text":{"value":"{user}: {data:/title} {token}"},"subject":{"state":"user"},
        "images":{"value":[{"data":"/photo"}]}}""",
      ),
    )
    runCurrent()
    val content = sheet.opened.single()
    assertEquals("Ada: Post {token}", content.text)
    assertEquals("Ada", content.subject)
    assertArrayEquals(png, content.streams.single().bytes)
    val result = runtime.current.spec.data!!.getValue("result").jsonObject
    assertEquals(JsonPrimitive("com.example.mail"), result["target"])
    assertEquals(PrototypeScalar.Text("success"), runtime.current.state["status"])
    runtime.close()
  }

  @Test
  fun `a binding to a secure key opens no sheet`() = runTest {
    val runtime = runtime()
    runtime.tap(action("""{"text":{"state":"token"}}"""))
    runCurrent()
    assertTrue(sheet.opened.isEmpty())
    assertEquals("invalid_args", errorCode())
    runtime.close()
  }

  @Test
  fun `a row fills in its own placeholders`() {
    val template =
      Json.decodeFromString(
        PrototypeSpec.serializer(),
        """{"id":"rows","window":{"placement":{"type":"fullscreen"}},"root":{"type":"column",
        "repeat":{"as":"row","items":[{"name":"Pen"},{"name":"Ink"}]},"children":[{"type":"button",
        "label":"Share","onTap":[{"type":"platform","call":"share.open","args":{
        "text":{"value":"{index} {row.name} for {user}"},"subject":{"item":"name"}}}]}]}}""",
      )
    val rows = mapPrototypeSpec(template).root.children
    val args = rows.map { (it.source!!.onTap!!.single() as PrototypePlatformAction).args }
    assertEquals(
      listOf("0 Pen for {user}", "1 Ink for {user}").map { json("""{"value":"$it"}""") },
      args.map { it!!["text"] },
    )
    assertEquals(json("""{"value":"Ink"}"""), args[1]!!["subject"])
  }

  @Test
  fun `a closed sheet reports cancelled and runs onError`() = runTest {
    sheet.answer = { PrototypeShareOutcome.Cancelled }
    val runtime = runtime()
    runtime.tap(action())
    runCurrent()
    assertEquals("cancelled", errorCode())
    assertEquals(PrototypeScalar.Text("error"), runtime.current.state["status"])
    assertEquals(PrototypeScalar.Text("error"), runtime.current.state["seen"])
    assertEquals(JsonPrimitive("old"), runtime.current.spec.data!!["result"])
    runtime.close()
  }

  @Test
  fun `the sheet waits for the user unless the action sets a timeout`() = runTest {
    sheet.answer = { awaitCancellation() }
    val runtime = runtime()
    runtime.tap(action())
    advanceTimeBy(PrototypePlatformCalls.defaultTimeoutMs * 100L)
    runCurrent()
    assertTrue(outcomes().isEmpty())
    runtime.close()
    runCurrent()
    events.clear()

    val timed = runtime()
    timed.tap(action(timeoutMs = 2_000))
    advanceTimeBy(2_001)
    runCurrent()
    assertEquals("timeout", errorCode())
    timed.close()
  }

  @Test
  fun `dismissing the prototype closes the sheet and runs no follow-up`() = runTest {
    var closed = false
    sheet.answer = {
      try {
        awaitCancellation()
      } finally {
        closed = true
      }
    }
    val runtime = runtime()
    runtime.tap(action())
    runCurrent()
    runtime.cancelPlatformCalls()
    runCurrent()
    assertTrue(closed)
    assertEquals("cancelled", errorCode())
    assertEquals(PrototypeScalar.Text("no"), runtime.current.state["seen"])
    runtime.close()
  }

  @Test
  fun `nothing shared reaches a log, a warning or an outcome event`() = runTest {
    val secrets = listOf("s3cret-text", "s3cret.example", "s3cret-subject", "s3cret.pdf")
    val args =
      """{"text":{"value":"s3cret-text"},"url":{"value":"https://s3cret.example/"},
      "subject":{"value":"s3cret-subject"},"files":{"value":[{"asset":"receipt",
      "name":"s3cret.pdf","mimeType":"application/pdf"}]}}"""
    ShadowLog.clear()
    val runtime = runtime(spec.copy(storage = null))
    val answers: List<suspend () -> PrototypeShareOutcome> =
      listOf(
        { PrototypeShareOutcome.Shared("com.example.mail") },
        { PrototypeShareOutcome.Cancelled },
        { throw IllegalStateException("s3cret-text in s3cret.pdf") },
      )
    for (answer in answers) {
      sheet.answer = answer
      runtime.tap(action(args).copy(into = null))
      runCurrent()
    }
    assertEquals(3, sheet.opened.size)
    val seen = ShadowLog.getLogs().map { it.msg } + warnings + outcomes().map { it.toString() }
    assertEquals(3, outcomes().size)
    for (secret in secrets) assertTrue(secret, seen.none { secret in it.orEmpty() })
    assertFalse("s3cret" in sheet.opened.first().toString())
    runtime.close()
  }
}
