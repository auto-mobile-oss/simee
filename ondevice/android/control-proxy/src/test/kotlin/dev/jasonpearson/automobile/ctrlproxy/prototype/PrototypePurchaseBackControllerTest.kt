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
import org.robolectric.annotation.Config

/** The overlay takes Back only while something of the prototype's can answer it (#4094). */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class PrototypePurchaseBackControllerTest {
  @Test
  fun `the open purchase sheet takes Back, and gives it back once closed`() = runTest {
    val host = FakePrototypeHost()
    val controller =
      PrototypeController(
        host,
        { _, _, _ -> },
        clock = { testScheduler.currentTime },
        lifecycle = PrototypeLifecycle(FakePrototypeTimer(), 500),
        render = { mapPrototypeSpec(it).request() },
        requestScope = backgroundScope,
        platform = Platform(listOf(PrototypeCommerceModule(NoRecords))),
      )
    controller.show("show", spec)
    runCurrent()
    val runtime = checkNotNull(controller.activeRuntime)
    assertFalse(host.requests.last().focusable)

    controller.interact(
      runtime,
      PrototypeInteraction.Tap(
        listOf(
          PrototypePlatformAction(
            "commerce.purchase",
            args =
              buildJsonObject {
                putJsonObject("productId") { put("value", "no_ads") }
              },
          ),
        ),
      ),
    )
    runCurrent()
    assertTrue(host.requests.last().hasStackBack)
    assertTrue(host.requests.last().focusable)

    checkNotNull(host.requests.last().onHostBack).invoke()
    runCurrent()
    assertTrue(controller.isShowing)
    assertTrue(runtime.current.active)
    assertFalse(host.requests.last().focusable)
  }

  private object NoRecords : PrototypeModuleStore {
    override fun load(id: String): String? = null

    override fun save(id: String, text: String) = Unit

    override fun delete(id: String) = false
  }

  private val spec =
    PrototypeSpec(
      "panel",
      PrototypeWindow(PrototypeFullscreenPlacement()),
      root = PrototypeTextNode(text = "Test"),
      requires = PrototypeRequires(platform = listOf("commerce")),
      commerce =
        buildJsonObject {
          put("backend", "fake")
          putJsonArray("products") {
            addJsonObject {
              put("id", "no_ads")
              put("title", "Remove ads")
              put("kind", "nonConsumable")
              putJsonObject("price") {
                put("amount", "2")
                put("currency", "EUR")
              }
            }
          }
        },
    )
}
