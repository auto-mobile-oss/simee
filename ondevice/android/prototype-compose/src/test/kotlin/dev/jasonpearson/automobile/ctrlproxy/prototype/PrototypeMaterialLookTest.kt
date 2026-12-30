package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PixelMap
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onRoot
import dev.jasonpearson.automobile.protocol.*
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** What the goldens of the platform look showed wrong on Android (#4074), one pixel check each. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w400dp-h800dp-mdpi")
class PrototypeMaterialLookTest {
  @get:Rule val compose = createComposeRule()

  private val open = PrototypeSheetCondition("open", true)
  private lateinit var scheme: ColorScheme

  private fun show(node: PrototypeNode, state: Map<String, PrototypeScalar>) {
    val root =
      mapPrototypeSpec(
          PrototypeSpec(
            "look",
            PrototypeWindow(PrototypeFullscreenPlacement()),
            state,
            PrototypeColumnNode(children = listOf(node)),
          ),
        )
        .root
    compose.setContent {
      MaterialTheme {
        scheme = MaterialTheme.colorScheme
        PrototypeSpecContent(root) {}
      }
    }
  }

  private fun PixelMap.holds(color: Color) =
    (0 until height).any { y -> (0 until width).any { x -> get(x, y) == color } }

  @Test
  fun `a sheet has round top corners`() {
    show(
      PrototypeBottomSheetNode(
        detents = listOf(PrototypeDetent.Dp(300.0)),
        openWhen = open,
        child = PrototypeTextNode(text = "In the sheet"),
      ),
      mapOf("open" to PrototypeScalar.BooleanValue(true)),
    )
    val pixels = compose.onRoot().captureToImage().toPixelMap()
    val middle = pixels.width / 2
    val top = (0 until pixels.height).first { pixels[middle, it] == scheme.surface }
    assertNotEquals("the corner shows the page", scheme.surface, pixels[2, top + 2])
    assertEquals(scheme.surface, pixels[2, top + 40])
  }

  @Test
  fun `a closed search bar is a pill in the container color`() {
    show(
      PrototypeSearchBarNode(
        testTag = "search",
        stateKey = "q",
        activeKey = "active",
        placeholder = "Search",
        variant = "docked",
        child = PrototypeTextNode(text = "Result"),
      ),
      mapOf(
        "q" to PrototypeScalar.Text(""),
        "active" to PrototypeScalar.BooleanValue(false),
      ),
    )
    val pixels = compose.onNodeWithTag("search").captureToImage().toPixelMap()
    assertEquals(scheme.surfaceContainerHigh, pixels[pixels.width / 2, 4])
    assertNotEquals("the corner shows the page", scheme.surfaceContainerHigh, pixels[1, 1])
  }

  @Test
  fun `a snackbar's action has the color made for its dark surface`() {
    show(
      PrototypeSnackbarNode(
        testTag = "note",
        openWhen = open,
        text = "Archived",
        action = PrototypeDialogButton("Undo"),
      ),
      mapOf("open" to PrototypeScalar.BooleanValue(true)),
    )
    val pixels = compose.onNodeWithTag("note.action").captureToImage().toPixelMap()
    assertTrue(pixels.holds(scheme.inversePrimary))
    assertFalse(pixels.holds(scheme.primary))
  }
}
