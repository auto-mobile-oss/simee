package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.net.Uri
import android.os.Looper
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebView.HitTestResult
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import dev.jasonpearson.automobile.protocol.PrototypeWebViewNode
import java.io.ByteArrayInputStream
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.shadows.ShadowWebView

/** A release build's web view: pinned to its authored page, links go to the browser (#4065). */
@RunWith(RobolectricTestRunner::class)
class PrototypePinnedWebViewClientTest {
  private val node =
    PrototypeWebViewNode(url = HOME, allowedOrigins = listOf(HOME), navigationStateKey = "nav")
  private val opened = mutableListOf<String>()
  private val updates = mutableListOf<PrototypeInteraction>()
  private val statuses
    get() = updates.map { (it as PrototypeInteraction.WebNavigation).writes["nav"] }

  private val page = FakePage()
  private val fetcher = PrototypeWebFetcher { _, _, _ ->
    PrototypeWebFetchResult(200, "OK", body = ByteArrayInputStream(byteArrayOf(42)))
  }
  private val module = PrototypeWebViewModule(fetcher, outside = { opened += it })
  private val client = PrototypeWebViewClient(node, module, page) { updates += it }
  private lateinit var controller: ActivityController<ComponentActivity>
  private lateinit var webView: WebView

  @Before
  fun attach() {
    // An attached view posts to the main looper instead of its detached run queue.
    controller = Robolectric.buildActivity(ComponentActivity::class.java).setup()
    webView = WebView(controller.get())
    controller.get().setContentView(webView)
    touch(HitTestResult.UNKNOWN_TYPE, null)
  }

  @After
  fun release() {
    module.close()
    webView.destroy()
    controller.destroy()
  }

  @Test
  fun aTappedLinkIsBlockedAndOpensOutsideEvenInsideAllowedOrigins() {
    for (link in listOf("$HOME/elsewhere", "https://other.example.org/")) {
      touch(HitTestResult.SRC_ANCHOR_TYPE, link)
      assertTrue(client.shouldOverrideUrlLoading(webView, Resource(link)))
    }
    assertEquals(listOf("$HOME/elsewhere", "https://other.example.org/"), opened)
    assertEquals(listOf(BLOCKED, BLOCKED), statuses)
    assertTrue(page.loads.isEmpty())
  }

  @Test
  fun aGetFormAndARefreshAreBlockedAndOpenNothing() {
    val form = "$HOME/search?q=typed"
    assertTrue(client.shouldOverrideUrlLoading(webView, Resource(form)))
    touch(HitTestResult.SRC_ANCHOR_TYPE, form)
    assertTrue(client.shouldOverrideUrlLoading(webView, Resource(form, gesture = false)))
    assertEquals(listOf(BLOCKED, BLOCKED), statuses)
    assertTrue(opened.isEmpty())
  }

  @Test
  fun aPostFormIsBlockedWithoutReplacingThePage() {
    val post = Resource("$HOME/form", method = "POST")
    assertEquals(204, client.shouldInterceptRequest(webView, post).statusCode)
    shadowOf(Looper.getMainLooper()).idle()
    assertEquals(listOf(BLOCKED), statuses)
    assertTrue(opened.isEmpty())
  }

  @Test
  fun aFormBlockIsDroppedWhenANewerNavigationReplacedThePage() {
    client.shouldInterceptRequest(webView, Resource("$HOME/form", method = "POST"))
    assertTrue(client.beginNavigation("$HOME/next"))
    shadowOf(Looper.getMainLooper()).idle()
    assertTrue(updates.isEmpty())
  }

  @Test
  fun aSubframeNavigationIsBlockedQuietly() {
    val frame = Resource("$HOME/frame", mainFrame = false)
    assertTrue(client.shouldOverrideUrlLoading(webView, frame))
    assertTrue(updates.isEmpty())
    assertTrue(opened.isEmpty())
  }

  @Test
  fun fragmentsRedirectsAndAuthoredUrlsStillLoad() {
    webView.loadUrl("$HOME/page")
    assertFalse(client.shouldOverrideUrlLoading(webView, Resource("$HOME/page#part")))
    assertFalse(client.shouldOverrideUrlLoading(webView, Resource("$HOME/moved", redirect = true)))
    client.update(webView, node, "$HOME/first") { updates += it }
    client.update(webView, node, "$HOME/from-state") { updates += it }
    assertEquals(listOf("$HOME/first", "$HOME/from-state"), page.loads)
    // Back and reload begin their own navigation, and its request is served.
    assertTrue(client.beginNavigation("$HOME/first", fromHistory = true))
    assertEquals(200, client.shouldInterceptRequest(webView, Resource("$HOME/first")).statusCode)
    assertFalse(BLOCKED in statuses)
    assertTrue(opened.isEmpty())
  }

  @Test
  fun aSessionStaysPinnedAndADebugModuleFollowsLinks() {
    assertTrue(module.pinned)
    assertSame(module.outside, module.session().outside)
    val debug = PrototypeWebViewModule(fetcher)
    assertFalse(debug.session().pinned)
    val follows = PrototypeWebViewClient(node, debug, page) { updates += it }
    touch(HitTestResult.SRC_ANCHOR_TYPE, "$HOME/elsewhere")
    assertFalse(follows.shouldOverrideUrlLoading(webView, Resource("$HOME/elsewhere")))
    assertTrue(updates.isEmpty())
    val post = Resource("$HOME/form", method = "POST")
    assertEquals(405, follows.shouldInterceptRequest(webView, post).statusCode)
    assertTrue(follows.shouldOverrideUrlLoading(webView, Resource("https://other.example.org/")))
    assertEquals(listOf(BLOCKED), statuses)
    assertTrue(opened.isEmpty())
    debug.close()
  }

  private fun touch(type: Int, extra: String?) =
    shadowOf(webView).setHitTestResult(ShadowWebView.createHitTestResult(type, extra))

  private class Resource(
    private val candidate: String,
    private val mainFrame: Boolean = true,
    private val redirect: Boolean = false,
    private val gesture: Boolean = true,
    private val method: String = "GET",
  ) : WebResourceRequest {
    override fun getUrl(): Uri = Uri.parse(candidate)

    override fun isForMainFrame() = mainFrame

    override fun isRedirect() = redirect

    override fun hasGesture() = gesture

    override fun getMethod() = method

    override fun getRequestHeaders(): Map<String, String> = emptyMap()
  }

  private class FakePage : PrototypeWebPage {
    val loads = mutableListOf<String>()
    override val canGoBack = false
    override val title = ""

    override fun load(url: String) {
      loads += url
    }

    override fun back() = Unit

    override fun reload() = Unit
  }

  private companion object {
    const val HOME = "https://example.com"
    val BLOCKED = PrototypeScalar.Text("blocked")
  }
}
