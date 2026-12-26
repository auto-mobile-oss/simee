package dev.jasonpearson.automobile.ctrlproxy.prototype

import java.io.File
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PrototypeWebViewWiringTest {
  private val android =
    generateSequence(File(".").canonicalFile) { it.parentFile }
      .map { it.resolve("android") }
      .first { it.resolve("prototype-compose").isDirectory }

  @Test
  fun rendererIsWiredWithoutScriptBridges() {
    val source =
      android.resolve(
        "prototype-compose/src/main/kotlin/dev/jasonpearson/automobile/ctrlproxy/prototype",
      )
    assertTrue(
      source.resolve("PrototypeSpecContent.kt").readText().contains("RenderPrototypeWebView("),
    )
    for (name in listOf("PrototypeWebViewContent.kt", "PrototypeWebViewClient.kt")) {
      val renderer = source.resolve(name).readText()
      for (forbidden in listOf("addJavascriptInterface", "evaluateJavascript", "\"javascript:")) {
        assertFalse("$name contains $forbidden", forbidden in renderer)
      }
    }
  }

  @Test
  fun overlayDoesNotRegisterModule() {
    val module = "PrototypeWebViewModule"
    // AutoMobile also asserted that its ProtoViewer app registers the module; ProtoViewer is not
    // part of the import, so only the CtrlProxy half of the check remains.
    assertFalse(
      android.resolve("control-proxy/src/main").walkTopDown().any {
        it.extension == "kt" && it.readText().contains(module)
      },
    )
  }
}
