package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.jasonpearson.automobile.protocol.*
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.serialization.json.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** The sheet `commerce.purchase` opens (#4094). */
@RunWith(RobolectricTestRunner::class)
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypePurchaseSheetTest {
  @get:Rule val compose = createComposeRule()

  private val catalog =
    PrototypeStoreSession.Catalog(
      Json.parseToJsonElement(
          """{"products":[{"id":"pro","title":"Pro","kind":"subscription",
            "price":{"amount":"4.99","currency":"USD"},"period":"P1M"}]}""",
        )
        .jsonObject,
    )

  private fun open(): CompletableDeferred<Boolean> {
    val answer = CompletableDeferred<Boolean>()
    val offer = PrototypePurchaseOffer(checkNotNull(catalog.item("pro")), answer)
    val spec =
      PrototypeSpec(
        "panel",
        PrototypeWindow(PrototypeFullscreenPlacement()),
        root = PrototypeButtonNode(testTag = "page", label = "Page"),
      )
    compose.setContent { PrototypeSpecContent(mapPrototypeSpec(spec).root, purchase = offer) }
    compose.waitForIdle()
    return answer
  }

  @Test
  fun `it says that nothing is charged, covers the page and confirms`() {
    val answer = open()
    for (text in
      listOf(PROTOTYPE_PURCHASE_TITLE, "No real charge", "Pro", "4.99 USD per month")) compose
      .onNodeWithText(text)
      .assertExists()
    assertEquals(0, compose.onAllNodesWithTag("page").fetchSemanticsNodes().size)
    compose.onNodeWithTag("__purchaseSheet/confirm").performClick()
    compose.waitForIdle()
    assertTrue(answer.getCompleted())
  }

  @Test
  fun `cancel buys nothing`() {
    val answer = open()
    compose.onNodeWithTag("__purchaseSheet/cancel").performClick()
    compose.waitForIdle()
    assertFalse(answer.getCompleted())
  }
}
