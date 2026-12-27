package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.jasonpearson.automobile.protocol.*
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** The account chooser `auth.signIn` opens (#4094). */
@RunWith(RobolectricTestRunner::class)
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeSignInSheetTest {
  @get:Rule val compose = createComposeRule()

  private fun open(): CompletableDeferred<String?> {
    val answer = CompletableDeferred<String?>()
    val chooser =
      PrototypeSignInChooser(
        listOf(
          PrototypeAuthSession.Account("u1", "Ada Lovelace", "ada@example.test"),
          PrototypeAuthSession.Account("u2", "Grace Hopper", "grace@example.com"),
        ),
        answer,
      )
    val spec =
      PrototypeSpec(
        "panel",
        PrototypeWindow(PrototypeFullscreenPlacement()),
        root = PrototypeButtonNode(testTag = "page", label = "Page"),
      )
    compose.setContent { PrototypeSpecContent(mapPrototypeSpec(spec).root, signIn = chooser) }
    compose.waitForIdle()
    return answer
  }

  @Test
  fun `it says it is simulated, covers the page and answers with the picked account`() {
    val answer = open()
    compose.onNodeWithText(PROTOTYPE_SIGN_IN_TITLE).assertExists()
    assertEquals(0, compose.onAllNodesWithTag("page").fetchSemanticsNodes().size)
    compose.onNodeWithTag("__signInSheet/account/u2").performClick()
    compose.waitForIdle()
    assertEquals("u2", answer.getCompleted())
  }

  @Test
  fun `cancel answers with no account`() {
    val answer = open()
    compose.onNodeWithTag("__signInSheet/cancel").performClick()
    compose.waitForIdle()
    assertTrue(answer.isCompleted)
    assertNull(answer.getCompleted())
  }
}
