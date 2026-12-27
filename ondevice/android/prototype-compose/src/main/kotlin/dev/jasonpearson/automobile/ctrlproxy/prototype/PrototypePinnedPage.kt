package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.webkit.WebView
import dev.jasonpearson.automobile.protocol.PrototypeWebView
import java.net.URI
import java.net.URISyntaxException

// What a pinned page (PrototypeWebViewModule.outside) may load and which links leave the app
// (#4065).

/** Whether [url] only moves to a fragment of the [current] document. */
internal fun sameDocument(url: String, current: String?): Boolean =
  current != null && url.substringBefore('#') == current.substringBefore('#')

/**
 * Whether a blocked navigation to [url] is the link the user touched, given WebView's hit test. A
 * GET form and a page's own refresh arrive through the same callback as a link, and neither may
 * open the browser: a form's URL carries what was typed into it.
 */
internal fun tappedLink(url: String, hitType: Int, hitExtra: String?): Boolean =
  when (hitType) {
    WebView.HitTestResult.SRC_ANCHOR_TYPE -> hitExtra == url
    // The extra is the image's source here, not the link around it.
    WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE -> true
    else -> false
  }

/** Only a web link to a public host opens in the browser: no other scheme, no credentials. */
internal fun opensOutside(url: String): Boolean {
  val uri =
    try {
      URI(url)
    } catch (_: URISyntaxException) {
      return false
    }
  val host = uri.host?.lowercase()?.trimEnd('.')
  return (uri.scheme == "https" || uri.scheme == "http") &&
    uri.rawUserInfo == null &&
    host != null &&
    ':' !in host &&
    !PrototypeWebView.privateHost(host)
}

private val pinnedSubresourceTypes = listOf("image/", "text/css", "font/", "audio/", "video/")
private val pinnedFontTypes =
  setOf(
    "application/font-woff",
    "application/font-woff2",
    "application/x-font-woff",
    "application/x-font-ttf",
    "application/x-font-opentype",
    "application/vnd.ms-fontobject",
  )

/**
 * Whether a pinned page gets a subresource. WebView doesn't say which request is a frame's, so only
 * types that can't be a document with links are served: images, styles, fonts and media. A missing
 * type would be sniffed, so it is refused. SVG can hold links and is served only when
 * [requestHeaders] ask for an image, whose Accept names images first; a frame's names HTML first.
 */
internal fun pinnedSubresource(
  headers: Map<String, String>,
  requestHeaders: Map<String, String>,
): Boolean {
  val type =
    headerValue(headers, "Content-Type")?.substringBefore(';')?.trim()?.lowercase() ?: return false
  if (type.startsWith("image/svg"))
    return headerValue(requestHeaders, "Accept")?.trim()?.lowercase()?.startsWith("image/") == true
  return pinnedSubresourceTypes.any { type.startsWith(it) } || type in pinnedFontTypes
}

private fun headerValue(headers: Map<String, String>, name: String): String? =
  headers.entries.firstOrNull { it.key.equals(name, true) }?.value
