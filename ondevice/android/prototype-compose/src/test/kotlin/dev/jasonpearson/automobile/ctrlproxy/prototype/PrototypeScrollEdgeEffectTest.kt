package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PixelMap
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performSemanticsAction
import dev.jasonpearson.automobile.protocol.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35])
class PrototypeScrollEdgeEffectTest {
  @get:Rule val compose = createComposeRule()

  private fun scroll(
    effect: String?,
    axis: String = "vertical",
    fades: PrototypeFadeEdges? = null,
  ) =
    PrototypeScrollNode(
      id = "feed",
      testTag = "feed",
      axis = axis,
      style =
        PrototypeStyle(width = PrototypeDimension.Dp(100.0), height = PrototypeDimension.Dp(100.0)),
      edgeEffect = effect,
      fadeEdges = fades,
      child =
        PrototypeSpacerNode(
          style =
            PrototypeStyle(
              width = PrototypeDimension.Dp(if (axis == "horizontal") 1000.0 else 100.0),
              height = PrototypeDimension.Dp(if (axis == "horizontal") 100.0 else 1000.0),
              background = PrototypeModeValue.Single("#000000"),
            ),
        ),
    )

  /** Black content on white, so a pixel's red is how far it has faded. */
  private fun draw(node: PrototypeScrollNode, scrolled: Boolean = false): PixelMap {
    val spec =
      PrototypeSpec("edge", PrototypeWindow(PrototypeFullscreenPlacement()), emptyMap(), node)
    compose.setContent {
      Box(Modifier.fillMaxSize().background(Color.White)) {
        PrototypeSpecContent(PrototypeRenderMapper().map(spec, emptyMap()).root)
      }
    }
    if (scrolled) {
      compose.onNodeWithTag("feed").performSemanticsAction(SemanticsActions.ScrollBy) {
        if (node.axis == "horizontal") it(200f, 0f) else it(0f, 200f)
      }
    }
    compose.waitForIdle()
    return compose.onNodeWithTag("feed").captureToImage().toPixelMap()
  }

  private fun PixelMap.down(fraction: Float) =
    this[width / 2, ((height - 1) * fraction).toInt()].red

  @Test
  fun `the effect stands for a fade at both ends of the axis and authored fades win`() {
    val authored = PrototypeFadeEdges(top = 3.0)
    assertEquals(PrototypeFadeEdges(top = 24.0, bottom = 24.0), scroll("soft").drawnFadeEdges())
    assertEquals(PrototypeFadeEdges(top = 8.0, bottom = 8.0), scroll("hard").drawnFadeEdges())
    assertEquals(
      PrototypeFadeEdges(start = 24.0, end = 24.0),
      scroll("soft", axis = "horizontal").drawnFadeEdges(),
    )
    assertNull(scroll("none").drawnFadeEdges())
    assertNull(scroll(null).drawnFadeEdges())
    for (effect in listOf("soft", "hard", "none", null)) {
      assertEquals(authored, scroll(effect, fades = authored).drawnFadeEdges())
    }
  }

  @Test
  fun `a soft edge fades only where there is more to scroll to`() {
    val pixels = draw(scroll("soft"))
    assertEquals("nothing is above", 0f, pixels.down(0f), 0.02f)
    assertEquals(0f, pixels.down(0.5f), 0.02f)
    assertTrue("12 dp from the end is half faded", pixels.down(0.88f) in 0.35f..0.65f)
    assertTrue("the end itself is gone", pixels.down(1f) > 0.9f)
  }

  @Test
  fun `a scrolled soft edge fades at both ends`() {
    val pixels = draw(scroll("soft"), scrolled = true)
    assertTrue(pixels.down(0f) > 0.9f)
    assertEquals(0f, pixels.down(0.5f), 0.02f)
    assertTrue(pixels.down(1f) > 0.9f)
  }

  @Test
  fun `a hard edge is shorter`() {
    val pixels = draw(scroll("hard"))
    assertEquals(0f, pixels.down(0.88f), 0.02f)
    assertTrue(pixels.down(1f) > 0.8f)
  }

  @Test
  fun `none draws the content to its edge`() {
    val pixels = draw(scroll("none"), scrolled = true)
    for (fraction in listOf(0f, 0.5f, 1f)) assertEquals(0f, pixels.down(fraction), 0.02f)
  }
}
