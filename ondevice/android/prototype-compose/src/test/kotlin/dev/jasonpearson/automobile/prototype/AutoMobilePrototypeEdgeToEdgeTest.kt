package dev.jasonpearson.automobile.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PixelMap
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.unit.dp
import dev.jasonpearson.automobile.ctrlproxy.prototype.LocalPrototypeInsetFloor
import dev.jasonpearson.automobile.ctrlproxy.prototype.LocalPrototypePage
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeInsetFloor
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.BeforeClass
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** What is drawn where the system bars are: 24 pixels at the top, 48 at the bottom. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class AutoMobilePrototypeEdgeToEdgeTest {
  @get:Rule val compose = createComposeRule()
  private val host = EmbeddedPrototypeTestHost()

  companion object {
    @JvmStatic @BeforeClass fun warmValidator() = warmEmbeddedValidator()
  }

  @After fun close() = host.close()

  private val theme =
    """"theme":{"mode":"light","colors":{"light":{"background":"#00FF00","surface":"#0000FF","surfaceContainer":"#FFFF00"}}},"""

  private fun render(spec: String, page: ((Color) -> Unit)? = null): PixelMap {
    compose.setContent {
      host.Content {
        CompositionLocalProvider(
          LocalPrototypeInsetFloor provides PrototypeInsetFloor(bottom = 48, top = 24),
          LocalPrototypePage provides page,
        ) {
          Box(Modifier.testTag("window").size(300.dp, 400.dp).background(Color.Red)) {
            AutoMobilePrototype(
              spec,
              storage = FakePrototypeStorage(),
              network = PrototypeNetwork(FakePrototypeHttp()),
              onError = { error("The spec failed to load: $it") },
            )
          }
        }
      }
    }
    compose.waitForIdle()
    return compose.onNodeWithTag("window").captureToImage().toPixelMap()
  }

  private fun insets(edge: String) =
    """"safeAreaPadding":{"edges":["$edge"],"types":["systemBars"]}"""

  @Test
  fun `bars draw their colour behind the system bars and keep their content clear`() {
    val drawn =
      render(
        embeddedSpec(
          """{"type":"column","style":{"width":"fill","height":"fill"},"children":[{"type":"topAppBar","title":"Feed",${insets("top")}},{"type":"spacer","style":{"weight":1}},{"type":"bottomNav","stateKey":"tab","items":[{"icon":"home","label":"Home"},{"icon":"search","label":"Search"}],${insets("bottom")}}]}""",
          theme + """"state":{"tab":0},""",
        ),
      )
    assertEquals(Color.Blue.toArgb(), drawn[2, 0].toArgb())
    assertEquals(Color.Yellow.toArgb(), drawn[2, drawn.height - 1].toArgb())
    // The bar's own 64 dp come below the 24 pixels.
    val bar = compose.onNodeWithText("Feed", useUnmergedTree = true).fetchSemanticsNode()
    assertEquals(24f + with(compose.density) { 64.dp.toPx() }, bar.boundsInRoot.height, 0.5f)
    val label = compose.onNodeWithText("Home", useUnmergedTree = true).fetchSemanticsNode()
    assertTrue("${label.boundsInRoot}", label.boundsInRoot.bottom <= drawn.height - 48f)
  }

  private val padded =
    embeddedSpec(
      """{"type":"column","style":{"width":"fill","height":"fill"},"children":[{"type":"text","text":"Hello"}],${insets("top")}}""",
      theme,
    )

  @Test
  fun `a page host gets the theme's background over its whole window`() {
    val colors = mutableListOf<Color>()
    val drawn = render(padded) { colors += it }
    assertEquals(Color.Green.toArgb(), drawn[2, 0].toArgb())
    assertEquals(Color.Green.toArgb(), drawn[2, drawn.height - 1].toArgb())
    assertEquals(setOf(Color.Green), colors.toSet())
  }

  @Test
  fun `without a page host nothing is painted behind the content`() {
    assertEquals(Color.Red.toArgb(), render(padded)[2, 0].toArgb())
  }
}
