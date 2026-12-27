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
class PrototypeSignInBackControllerTest {
  @Test
  fun `the open account chooser takes Back, and gives it back once closed`() = runTest {
    val host = FakePrototypeHost()
    val controller =
      PrototypeController(
        host,
        { _, _, _ -> },
        clock = { testScheduler.currentTime },
        lifecycle = PrototypeLifecycle(FakePrototypeTimer(), 500),
        render = { mapPrototypeSpec(it).request() },
        requestScope = backgroundScope,
        platform = Platform(listOf(PrototypeAuthModule(NoSessions))),
      )
    controller.show("show", spec)
    runCurrent()
    val runtime = checkNotNull(controller.activeRuntime)
    assertFalse(host.requests.last().focusable)

    controller.interact(
      runtime,
      PrototypeInteraction.Tap(listOf(PrototypePlatformAction("auth.signIn"))),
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

  private object NoSessions : PrototypeAuthSessionStore {
    override fun load(id: String): String? = null

    override fun save(id: String, session: String) = Unit

    override fun delete(id: String) = false
  }

  private val spec =
    PrototypeSpec(
      "panel",
      PrototypeWindow(PrototypeFullscreenPlacement()),
      root = PrototypeTextNode(text = "Test"),
      requires = PrototypeRequires(platform = listOf("auth")),
      auth =
        buildJsonObject {
          put("provider", "fake")
          putJsonArray("accounts") {
            addJsonObject {
              put("id", "u1")
              put("name", "Ada Lovelace")
              put("email", "ada@example.test")
            }
          }
        },
    )
}
