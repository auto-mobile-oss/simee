package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.webkit.WebView.HitTestResult
import java.io.ByteArrayInputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PrototypePinnedPageTest {
  private val page = "https://example.com/page"

  @Test
  fun onlyAFragmentOfTheCurrentPageIsTheSameDocument() {
    assertTrue(sameDocument("$page#part", page))
    assertTrue(sameDocument(page, "$page#part"))
    assertFalse(sameDocument("$page?a=1#part", page))
    assertFalse(sameDocument("https://example.com/other", page))
    assertFalse(sameDocument(page, null))
  }

  @Test
  fun onlyTheTouchedAnchorIsATappedLink() {
    assertTrue(tappedLink(page, HitTestResult.SRC_ANCHOR_TYPE, page))
    assertTrue(tappedLink(page, HitTestResult.SRC_IMAGE_ANCHOR_TYPE, "https://example.com/i.png"))
    // A GET form's button, its text field, and a refresh long after another link was touched.
    assertFalse(tappedLink("$page?q=typed", HitTestResult.UNKNOWN_TYPE, null))
    assertFalse(tappedLink("$page?q=typed", HitTestResult.EDIT_TEXT_TYPE, null))
    assertFalse(tappedLink("$page?q=typed", HitTestResult.SRC_ANCHOR_TYPE, page))
  }

  @Test
  fun onlyPublicWebLinksOpenOutside() {
    for (url in
      listOf(page, "http://example.org/", "https://elsewhere.example.org:8443/a?b#c")) assertTrue(
      url,
      opensOutside(url),
    )
    for (url in
      listOf(
        "intent://example.com/#Intent;scheme=https;end",
        "javascript:alert(1)",
        "file:///data/local/tmp/a.html",
        "automobile-proto://import",
        "tel:+15550100",
        "https://user:secret@example.com/",
        "http://localhost:3000/",
        "http://192.168.1.1/",
        "http://[::1]/",
        "https:///nohost",
        "https://bad host/",
      )) assertFalse(url, opensOutside(url))
  }

  @Test
  fun aPinnedPageGetsNoSubframeDocument() {
    val closed = mutableListOf<String>()
    val pinned = requests(pinned = true, closed)
    for (type in listOf("text_html", "application_xhtml+xml", "application_json", "none")) {
      val url = "$ORIGIN/$type"
      val result = pinned.serve(url, "GET", emptyMap(), false)
      assertEquals(type, 403, result.response.status)
      assertEquals(type, -1, result.response.body.read())
      assertNull(result.blockedUrl)
      assertTrue(type, url in closed)
    }
    for (type in
      listOf("image_png", "text_css", "font_woff2", "application_font-woff2", "video_mp4")) {
      assertEquals(type, 200, status(pinned, type))
    }
    assertEquals(200, pinned.serve("$ORIGIN/text_html", "GET", emptyMap(), true).response.status)
    assertEquals(200, status(requests(pinned = false), "text_html"))
  }

  @Test
  fun aPinnedPageGetsAnSvgAsAnImageButNotAsAFrame() {
    val image = mapOf("Accept" to "image/avif,image/webp,image/svg+xml,image/*,*/*;q=0.8")
    val frame = mapOf("Accept" to "text/html,application/xhtml+xml,image/svg+xml;q=0.9,*/*;q=0.8")
    val pinned = requests(pinned = true)
    assertEquals(200, status(pinned, "image_svg+xml", image))
    assertEquals(403, status(pinned, "image_svg+xml", frame))
    assertEquals(403, status(pinned, "image_svg+xml"))
    assertEquals(200, status(requests(pinned = false), "image_svg+xml", frame))
  }

  private fun status(
    requests: PrototypeWebViewRequests,
    type: String,
    headers: Map<String, String> = emptyMap(),
  ): Int = requests.serve("$ORIGIN/$type", "GET", headers, false).response.status

  /** Answers `/<type>_<subtype>` with that content type, and `/none` with no type. */
  private fun requests(pinned: Boolean, closed: MutableList<String> = mutableListOf()) =
    PrototypeWebViewRequests(
      listOf(ORIGIN),
      PrototypeWebFetcher { url, _, _ ->
        val type = url.substringAfterLast('/').replace('_', '/')
        val headers =
          if (type == "none") emptyMap() else mapOf("content-type" to "$type; charset=utf-8")
        val body =
          object : ByteArrayInputStream(byteArrayOf(42)) {
            override fun close() {
              closed += url
            }
          }
        PrototypeWebFetchResult(200, "OK", headers, body)
      },
      pinned,
    )

  private companion object {
    const val ORIGIN = "https://example.com"
  }
}
