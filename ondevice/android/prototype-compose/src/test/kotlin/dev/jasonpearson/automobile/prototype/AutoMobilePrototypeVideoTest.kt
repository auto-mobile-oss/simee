package dev.jasonpearson.automobile.prototype

import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.IntSize
import androidx.core.view.WindowInsetsCompat
import dev.jasonpearson.automobile.ctrlproxy.prototype.FakePictureInPicture
import dev.jasonpearson.automobile.ctrlproxy.prototype.FakeVideoEngine
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaUris
import dev.jasonpearson.automobile.ctrlproxy.prototype.mediaTime
import dev.jasonpearson.automobile.ctrlproxy.prototype.pictureInPictureRatio
import dev.jasonpearson.automobile.ctrlproxy.prototype.shownFraction
import dev.jasonpearson.automobile.ctrlproxy.prototype.shownSystemBars
import dev.jasonpearson.automobile.ctrlproxy.prototype.videoFrameSize
import dev.jasonpearson.automobile.protocol.PrototypeEvent
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.BeforeClass
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** A `videoPlayer` node over a fake engine: what it draws, and that nothing stays held (#4078). */
@RunWith(RobolectricTestRunner::class)
class AutoMobilePrototypeVideoTest {
  @get:Rule val compose = createComposeRule()
  private val host = EmbeddedPrototypeTestHost()
  private val engine = FakeVideoEngine()
  private val smallWindow = FakePictureInPicture()
  private val events = mutableListOf<PrototypeEvent>()
  private val platform =
    PrototypePlatform(
      listOf(
        PrototypeMediaModule(
          engine,
          PrototypeMediaUris { "file:///$it.mp4" },
          UnconfinedTestDispatcher(host.scope.testScheduler),
          smallWindow,
        ),
      ),
    )

  companion object {
    @JvmStatic @BeforeClass fun warmValidator() = warmEmbeddedValidator()
  }

  @After fun close() = host.close()

  private fun video(extra: String = "") =
    """{"type":"videoPlayer","id":"clip","source":{"asset":"clip"}$extra}"""

  private fun spec(root: String = video(), state: String = "{}") =
    embeddedSpec(root, """"requires":{"platform":["media"]},"state":$state,""")

  private fun show(spec: String) {
    compose.setContent {
      host.Content { AutoMobilePrototype(spec, platform = platform, onEvent = { events += it }) }
    }
    compose.waitForIdle()
  }

  private fun tick() {
    compose.runOnIdle { host.scope.testScheduler.advanceTimeBy(300) }
    compose.waitForIdle()
  }

  @Test
  fun `the built-in controls play, pause and tell the time`() {
    show(spec())
    val player = engine.live.single()
    assertTrue("the node's view shows it", player.view != null)
    compose.runOnIdle { player.ready() }
    compose.onNodeWithTag("clip/time").assertTextEquals("0:00 / 0:10")
    compose.onNodeWithContentDescription("Play").performClick()
    compose.runOnIdle { player.advance(2000) }
    tick()
    compose.onNodeWithTag("clip/time").assertTextEquals("0:02 / 0:10")
    compose.onNodeWithContentDescription("Pause").performClick()
    compose.waitForIdle()
    assertFalse(player.playing)
  }

  @Test
  fun `the captions button goes through the tracks and off, and the caption is drawn`() {
    val track =
      """{"id":"en","language":"en","label":"English","source":{"data":"/data/cues"}}"""
    val root = video(""","captions":[$track]""")
    show(
      embeddedSpec(
        root,
        """"requires":{"platform":["media"]},
          "data":{"cues":[{"startMs":0,"endMs":1500,"text":"Hello"}]},""",
      ),
    )
    compose.runOnIdle { engine.live.single().ready() }
    compose.onNodeWithTag("clip/caption").assertDoesNotExist()
    compose.onNodeWithContentDescription("Captions: off").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/caption").assertTextEquals("Hello")
    compose.onNodeWithContentDescription("Captions: English").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/caption").assertDoesNotExist()
  }

  @Test
  fun `the full-screen button moves the picture to a layer over the page and back`() {
    show(
      spec(
        """{"type":"column","children":[${video(""","fullscreen":true""")},
          {"type":"button","testTag":"under","label":"Under"}]}""",
      ),
    )
    val player = engine.live.single()
    compose.runOnIdle { player.ready() }
    val inline = player.view
    compose.onNodeWithTag("clip/fullscreenVideo").assertDoesNotExist()
    compose.onNodeWithContentDescription("Full screen").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/fullscreenVideo").assertIsDisplayed()
    compose.onNodeWithTag("under").assertDoesNotExist()
    assertTrue(player.view != null && player.view !== inline)
    // One set of controls is there: the layer's.
    compose.onNodeWithTag("clip/play").performClick()
    compose.waitForIdle()
    assertTrue(player.playing)
    compose.onNodeWithContentDescription("Exit full screen").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/fullscreenVideo").assertDoesNotExist()
    compose.onNodeWithTag("under").assertIsDisplayed()
    assertTrue("the same player goes on in the node's view", player.view === inline)
    assertTrue(player.playing)
    assertEquals(listOf(player), engine.players)
  }

  // Before API 30 the builder has no `setVisible`: a bar with a size shows.
  @Test
  @Config(sdk = [33])
  fun `full screen hides the bars that show, on a phone without a caption bar`() {
    val status = WindowInsetsCompat.Type.statusBars()
    val navigation = WindowInsetsCompat.Type.navigationBars()
    fun shown(vararg visible: Int) =
      shownSystemBars(
        WindowInsetsCompat.Builder()
          .setVisible(WindowInsetsCompat.Type.captionBar(), false)
          .setVisible(status, status in visible)
          .setVisible(navigation, navigation in visible)
          .build(),
      )
    assertEquals(status or navigation, shown(status, navigation))
    assertEquals(navigation, shown(navigation))
    assertEquals(0, shown())
    assertEquals(status or navigation, shownSystemBars(null))
  }

  @Test
  fun `the small window has the picture alone, and the page comes back as it was`() {
    show(spec(video(""","pictureInPicture":true""")))
    val player = engine.live.single()
    compose.runOnIdle { player.ready() }
    val inline = player.view
    compose.onNodeWithContentDescription("Picture in picture").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/fullscreenVideo").assertIsDisplayed()
    compose.onNodeWithTag("clip/play").assertDoesNotExist()
    assertTrue(player.view != null && player.view !== inline)
    compose.runOnIdle { smallWindow.active.value = false }
    compose.waitForIdle()
    compose.onNodeWithTag("clip/play").assertIsDisplayed()
    assertTrue("the node never left", player.view === inline)
    assertEquals(listOf(player), engine.players)
  }

  @Test
  fun `the small window's ratio stays within what the system takes`() {
    assertEquals(1.777f, pictureInPictureRatio(16f / 9)?.toFloat())
    assertEquals(2.38f, pictureInPictureRatio(9f)?.toFloat())
    assertEquals(0.42f, pictureInPictureRatio(0.1f)?.toFloat())
    assertEquals(null, pictureInPictureRatio(null))
    assertEquals(null, pictureInPictureRatio(0f))
  }

  @Test
  fun `a node without the field has no full-screen button`() {
    show(spec())
    compose.onNodeWithTag("clip/pictureInPicture").assertDoesNotExist()
    compose.onNodeWithTag("clip/fullscreen").assertDoesNotExist()
  }

  @Test
  fun `no controls are drawn when the spec draws its own`() {
    show(spec(video(""","controls":"none","autoplay":true""")))
    compose.onNodeWithTag("clip/play").assertDoesNotExist()
    assertTrue(engine.live.single().playing)
  }

  @Test
  fun `a source that isn't played says why where the picture would be`() {
    show(spec(video().replace("""{"asset":"clip"}""", """{"url":"https://example.com/a.mp4"}""")))
    compose.onNodeWithTag("clip/error").assertIsDisplayed()
    compose
      .onNodeWithTag("clip/error")
      .assertTextEquals("Video unavailable: media from a URL isn't played yet, only uploads")
    assertTrue(engine.players.isEmpty())
  }

  @Test
  fun `the node leaving the screen releases the player and its view`() {
    val shown = mutableStateOf(true)
    compose.setContent {
      host.Content { if (shown.value) AutoMobilePrototype(spec(), platform = platform) }
    }
    compose.waitForIdle()
    compose.runOnIdle { shown.value = false }
    compose.waitForIdle()
    assertEquals(1, engine.players.single().releases)
  }

  @Test
  fun `ten shows in a row, each left while it plays, hold no player`() {
    val generation = mutableIntStateOf(0)
    val shown = mutableStateOf(true)
    compose.setContent {
      host.Content {
        if (shown.value)
          androidx.compose.runtime.key(generation.intValue) {
            AutoMobilePrototype(spec(video(""","autoplay":true""")), platform = platform)
          }
      }
    }
    repeat(9) {
      compose.waitForIdle()
      compose.runOnIdle {
        assertTrue(engine.live.single().playing)
        generation.intValue++
      }
    }
    compose.waitForIdle()
    compose.runOnIdle { shown.value = false }
    compose.waitForIdle()
    assertEquals(List(10) { 1 }, engine.players.map { it.releases })
  }

  @Test
  fun `a write to data gives the player that reads it its file`() {
    val note = """{"type":"videoPlayer","id":"clip","source":{"data":"/data/note"}}"""
    val root =
      """{"type":"column","children":[$note,{"type":"button","testTag":"take","label":"Take",
        "onTap":[{"type":"setData","path":"/data/note/asset","value":{"value":"taken"}}]}]}"""
    show(embeddedSpec(root, """"requires":{"platform":["media"]},"data":{"note":{}},"""))
    compose.onNodeWithTag("clip/error").assertIsDisplayed()
    compose.onNodeWithTag("take").performClick()
    compose.waitForIdle()
    compose.onNodeWithTag("clip/error").assertDoesNotExist()
    assertEquals("file:///taken.mp4", engine.live.single().uri)
  }

  @Test
  fun `another screen of a stack releases the player of the one it covers`() {
    show(
      spec(
        """{"type":"stack","id":"nav","start":"a","screens":{
          "a":{"type":"column","children":[${video(""","autoplay":true""")},
            {"type":"button","testTag":"go","label":"Go","onTap":[{"type":"push","stack":"nav","screen":"b"}]}]},
          "b":{"type":"text","text":"B"}}}""",
      ),
    )
    assertTrue(engine.live.single().playing)
    compose.onNodeWithTag("go").performClick()
    compose.waitForIdle()
    assertTrue(engine.live.isEmpty())
  }

  @Test
  fun `a node its condition hides gives its player up and gets another when it is back`() {
    show(
      spec(
        """{"type":"column","children":[{"type":"switch","testTag":"on","stateKey":"on"},
          ${video(""","visibleWhen":{"key":"on","equals":true}""")}]}""",
        state = """{"on":true}""",
      ),
    )
    repeat(3) {
      assertEquals(1, engine.live.size)
      compose.onNodeWithTag("on").performClick()
      compose.waitForIdle()
      assertTrue(engine.live.isEmpty())
      compose.onNodeWithTag("on").performClick()
      compose.waitForIdle()
    }
    assertEquals(4, engine.players.size)
  }

  @Test
  fun `the position is mirrored without change events, and a value written there seeks`() {
    show(
      spec(
        """{"type":"column","children":[{"type":"text","testTag":"at","text":"{at}"},
          {"type":"button","testTag":"jump","label":"Jump","onTap":[{"type":"setState","key":"at","value":7000}]},
          ${video(""","positionKey":"at","controls":"none","autoplay":true""")}]}""",
        state = """{"at":0}""",
      ),
    )
    val player = engine.live.single()
    compose.runOnIdle {
      player.ready()
      player.advance(1000)
    }
    tick()
    compose.onNodeWithTag("at").assertTextEquals("1000")
    assertTrue(events.none { it.name == "change" })
    compose.onNodeWithTag("jump").performClick()
    compose.waitForIdle()
    compose.mainClock.advanceTimeBy(400)
    compose.waitForIdle()
    assertEquals(listOf(7000L), player.seeks)
    compose.runOnIdle { player.advance(500) }
    tick()
    compose.onNodeWithTag("at").assertTextEquals("7500")
    assertEquals(
      "only the person's write",
      1,
      events.count { it.name == "change" },
    )
  }

  @Test
  fun `the picture fits, crops or fills its box`() {
    val box = IntSize(400, 200)
    fun size(scale: String?, aspect: Float?) = videoFrameSize(scale, aspect, box)
    assertEquals(IntSize(200, 200), size("fit", 1f))
    assertEquals(IntSize(400, 100), size(null, 4f))
    assertEquals(IntSize(400, 400), size("crop", 1f))
    assertEquals(IntSize(800, 200), size("crop", 4f))
    assertEquals(box, size("fill", 1f))
    assertEquals(box, size("fit", null))
  }

  @Test
  fun `the shown fraction is what clipping leaves of the node`() {
    assertEquals(0.5, shownFraction(Rect(0f, 0f, 100f, 50f), IntSize(100, 100)), 0.0)
    assertEquals(0.0, shownFraction(Rect.Zero, IntSize(100, 100)), 0.0)
    assertEquals(0.0, shownFraction(Rect(0f, 0f, 1f, 1f), IntSize.Zero), 0.0)
    assertEquals("1:15", mediaTime(75_900))
  }
}
