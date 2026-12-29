// A WebView that shows no page. A phone's is Chromium in a package of its own, which isn't here (#5775). This one takes
// every call, stays white, and tells the app of each page that it failed, as a phone does without a network: the screen
// around it can be looked at. The run's answer says that it stood in, and a strict run ends there.
package simee.host

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Rect
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.GeolocationPermissions
import android.webkit.ServiceWorkerClient
import android.webkit.ServiceWorkerController
import android.webkit.ServiceWorkerWebSettings
import android.webkit.TracingConfig
import android.webkit.TracingController
import android.webkit.ValueCallback
import android.webkit.WebBackForwardList
import android.webkit.WebChromeClient
import android.webkit.WebHistoryItem
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.webkit.WebViewDatabase
import java.lang.reflect.Proxy

object EmptyWebView {
  /** The package and version in the image this Android is from. */
  private const val PACKAGE = "com.google.android.webview"
  private const val VERSION = "133.0.6943.137"
  private const val CODE = 694313732L

  private val main = Handler(Looper.getMainLooper())
  /** As Chromium names itself in an app. */
  private val agent by lazy {
    "Mozilla/5.0 (Linux; Android ${android.os.Build.VERSION.RELEASE}; ${android.os.Build.MODEL} Build/${android.os.Build.ID}; wv) " +
      "AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/$VERSION Mobile Safari/537.36"
  }

  /** What an app is told of the package. */
  val answers: Map<String, Answer> =
    mapOf(
      "getCurrentWebViewPackage" to { _ ->
        android.content.pm.PackageInfo().apply {
          packageName = PACKAGE
          versionName = VERSION
          longVersionCode = CODE
          applicationInfo = android.content.pm.ApplicationInfo().also { it.packageName = PACKAGE; it.targetSdkVersion = 34; it.enabled = true }
        }
      },
      "getCurrentWebViewPackageName" to { _ -> PACKAGE },
      "isMultiProcessEnabled" to { _ -> true },
    )

  /** Is there from the start, so that the framework looks for no package. Nothing is made before an app asks. */
  fun install() = field(android.webkit.WebViewFactory::class.java, "sProviderInstance").set(null, of("android.webkit.WebViewFactoryProvider", provider))

  /** One of the framework's hidden interfaces: what isn't in [answers] does nothing and answers its type's default. */
  private fun of(name: String, answers: Map<String, Answer>): Any {
    val c = Class.forName(name)
    return Proxy.newProxyInstance(EmptyWebView::class.java.classLoader, arrayOf(c)) { self, m, args ->
      val a = args ?: emptyArray<Any?>()
      when {
        m.name in answers -> answers.getValue(m.name)(a).let { if (it == Unit) null else it }
        m.name == "equals" -> self === a[0]
        m.name == "hashCode" -> System.identityHashCode(self)
        m.name == "toString" -> "Empty $name"
        else -> Fake.default(m.returnType)
      }
    }
  }

  private val statics: Map<String, Answer> =
    mapOf(
      "getDefaultUserAgent" to { _ -> agent },
      "initSafeBrowsing" to { a -> told(a[1], false) },
      "setSafeBrowsingWhitelist" to { a -> told(a[1], false) },
      "clearClientCertPreferences" to { a -> (a[0] as Runnable?)?.let(main::post) },
      "getSafeBrowsingPrivacyPolicyUrl" to { _ -> Uri.parse("https://policies.google.com/privacy") },
    )

  private val provider: Map<String, Answer> by lazy {
    mapOf<String, Answer>(
      "getStatics" to { _ -> of("android.webkit.WebViewFactoryProvider\$Statics", statics) },
      "createWebView" to { a ->
        StoodIn.add(StoodIn.OUTSIDE, "WebView: an empty one, which shows no page")
        Page(a[0] as WebView, a[1] as WebView.PrivateAccess).provider
      },
      "getCookieManager" to { _ -> Cookies },
      "getGeolocationPermissions" to { _ -> places },
      "getWebStorage" to { _ -> storage },
      "getWebViewDatabase" to { _ -> Database },
      "getTracingController" to { _ -> Tracing },
      "getServiceWorkerController" to { _ -> Workers },
      // Chromium's, where androidx.webkit looks for what else it can do: here that is nothing.
      "getWebViewClassLoader" to { _ -> WebView::class.java.classLoader ?: ClassLoader.getSystemClassLoader().parent },
    )
  }

  private val places by lazy { GeolocationPermissions() }
  private val storage by lazy { WebStorage() }

  /** Calls [back], if there is one, once the app's own message is over. */
  @Suppress("UNCHECKED_CAST")
  private fun told(back: Any?, value: Any?) {
    if (back != null) main.post { (back as ValueCallback<Any?>).onReceiveValue(value) }
  }

  /** What one WebView does. */
  private class Page(private val view: WebView, private val own: WebView.PrivateAccess) {
    private val settings = PageSettings(agent)
    private var client = WebViewClient()
    private var chrome: WebChromeClient? = null
    private val visited = ArrayList<String>()
    private var at = -1
    private var url: String? = null
    private var title: String? = ""
    private var progress = 100
    private var paper = android.graphics.Color.WHITE
    private var gone = false

    /** Every page fails as it does without a network, but for the empty one. [to]: which of the visited ones it is, if it is one. */
    private fun load(asked: String?, to: Int? = null) {
      if (asked == null || asked.startsWith("javascript:")) return
      main.post {
        if (gone) return@post
        val empty = asked == "about:blank"
        url = asked
        title = asked.takeIf { empty }
        progress = 10
        if (to != null) {
          at = to
        } else if (visited.getOrNull(at) != asked) {
          // A new page ends what was ahead of the one before.
          visited.subList(at + 1, visited.size).clear()
          visited += asked
          at = visited.size - 1
        }
        client.onPageStarted(view, asked, null)
        if (!empty) {
          client.onReceivedError(view, Request(asked), failed(asked, view.context.assets))
          client.onPageFinished(view, asked)
          title = "Webpage not available"
        }
        chrome?.onReceivedTitle(view, title)
        progress = 100
        chrome?.onProgressChanged(view, 100)
        if (empty) client.onPageFinished(view, asked)
        client.onPageCommitVisible(view, asked)
      }
    }

    val provider: Any =
      of(
        "android.webkit.WebViewProvider",
        mapOf(
          "getSettings" to { _ -> settings },
          "getViewDelegate" to { _ -> look },
          "getScrollDelegate" to { _ -> scroll },
          "loadUrl" to { a -> load(a[0] as String?) },
          "postUrl" to { a -> load(a[0] as String?) },
          "loadData" to { _ -> load("data:text/html,") },
          "loadDataWithBaseURL" to { a -> load(a[0] as String? ?: "data:text/html,") },
          "reload" to { _ -> load(url, at) },
          "canGoBack" to { _ -> at > 0 },
          "canGoForward" to { _ -> at < visited.size - 1 },
          "canGoBackOrForward" to { a -> at + a[0] as Int in visited.indices },
          "goBack" to { _ -> load(visited.getOrNull(at - 1), at - 1) },
          "goForward" to { _ -> load(visited.getOrNull(at + 1), at + 1) },
          "goBackOrForward" to { a -> load(visited.getOrNull(at + a[0] as Int), at + a[0] as Int) },
          "clearHistory" to { _ -> visited.getOrNull(at)?.let { visited.clear(); visited += it; at = 0 } },
          "evaluateJavaScript" to { a -> told(a[1], "null") },
          "getUrl" to { _ -> url },
          "getOriginalUrl" to { _ -> url },
          "getTitle" to { _ -> title },
          "getProgress" to { _ -> progress },
          "getScale" to { _ -> view.resources.displayMetrics.density },
          "copyBackForwardList" to { _ -> Visited(visited.toList(), at) },
          "saveState" to { _ -> Visited(visited.toList(), at) },
          "setWebViewClient" to { a -> client = a[0] as WebViewClient? ?: WebViewClient() },
          "getWebViewClient" to { _ -> client },
          "setWebChromeClient" to { a -> chrome = a[0] as WebChromeClient? },
          "getWebChromeClient" to { _ -> chrome },
          "getHitTestResult" to { _ -> WebView.HitTestResult() },
          "documentHasImages" to { a -> (a[0] as android.os.Message).sendToTarget() },
          "insertVisualStateCallback" to { a -> main.post { (a[1] as WebView.VisualStateCallback).onComplete(a[0] as Long) } },
          "capturePicture" to { _ -> android.graphics.Picture() },
          "getRendererRequestedPriority" to { _ -> WebView.RENDERER_PRIORITY_IMPORTANT },
          "destroy" to { _ -> gone = true },
        ),
      )

    /** The view's own part: an empty page has no size of its own. */
    private val look by lazy {
      of(
        "android.webkit.WebViewProvider\$ViewDelegate",
        mapOf(
          "onMeasure" to { a ->
            val (w, h) = a[0] as Int to a[1] as Int
            own.setMeasuredDimension(View.MeasureSpec.getSize(w), if (View.MeasureSpec.getMode(h) == View.MeasureSpec.EXACTLY) View.MeasureSpec.getSize(h) else 0)
          },
          "onDraw" to { a -> (a[0] as Canvas).drawColor(paper) },
          "setBackgroundColor" to { a -> paper = a[0] as Int },
          "setFrame" to { a -> own.super_setFrame(a[0] as Int, a[1] as Int, a[2] as Int, a[3] as Int) },
          "setLayoutParams" to { a -> own.super_setLayoutParams(a[0] as ViewGroup.LayoutParams?) },
          "performLongClick" to { _ -> own.super_performLongClick() },
          "dispatchKeyEvent" to { a -> own.super_dispatchKeyEvent(a[0] as KeyEvent) },
          "requestFocus" to { a -> own.super_requestFocus(a[0] as Int, a[1] as Rect?) },
          "performAccessibilityAction" to { a -> own.super_performAccessibilityAction(a[0] as Int, a[1] as android.os.Bundle?) },
          "onGenericMotionEvent" to { a -> own.super_onGenericMotionEvent(a[0] as MotionEvent) },
          "onTouchEvent" to { _ -> true },
          "shouldDelayChildPressedState" to { _ -> true },
          "getHandler" to { a -> a[0] },
          "findFocus" to { a -> a[0] },
        ),
      )
    }

    private val scroll by lazy {
      of(
        "android.webkit.WebViewProvider\$ScrollDelegate",
        listOf("computeHorizontalScrollRange" to view::getWidth, "computeVerticalScrollRange" to view::getHeight, "computeVerticalScrollExtent" to view::getHeight)
          .associate<_, String, Answer> { (name, size) -> name to { _ -> size() } },
      )
    }
  }

  private class Request(private val url: String) : WebResourceRequest {
    override fun getUrl(): Uri = Uri.parse(url)
    override fun isForMainFrame() = true
    override fun isRedirect() = false
    override fun hasGesture() = false
    override fun getMethod() = "GET"
    override fun getRequestHeaders(): Map<String, String> = emptyMap()
  }

  /** Why a page isn't there: no network, or, for one that is the app's own, that this can't show any. */
  private fun failed(url: String, assets: android.content.res.AssetManager): WebResourceError {
    val far = url.startsWith("http:") || url.startsWith("https:")
    val name = url.substringAfter("file:///android_asset/", "").substringBefore('?').substringBefore('#')
    val missing = name != "" && runCatching { assets.open(Uri.decode(name)).close() }.isFailure
    return object : WebResourceError() {
      override fun getErrorCode() = if (far) WebViewClient.ERROR_HOST_LOOKUP else WebViewClient.ERROR_UNKNOWN
      override fun getDescription(): CharSequence = if (far) "net::ERR_NAME_NOT_RESOLVED" else if (missing) "net::ERR_FILE_NOT_FOUND" else "net::ERR_FAILED"
    }
  }

  private class Item(private val url: String) : WebHistoryItem() {
    override fun getId() = 0
    override fun getUrl() = url
    override fun getOriginalUrl() = url
    override fun getTitle() = url
    override fun getFavicon(): Bitmap? = null
    override fun clone(): WebHistoryItem = this
  }

  private class Visited(private val urls: List<String>, private val at: Int) : WebBackForwardList() {
    override fun getCurrentItem(): WebHistoryItem? = urls.getOrNull(at)?.let(::Item)
    override fun getCurrentIndex() = at
    override fun getItemAtIndex(index: Int): WebHistoryItem? = urls.getOrNull(index)?.let(::Item)
    override fun getSize() = urls.size
    override fun clone(): WebBackForwardList = this
  }

  /** By host, for this run: no page sends any. */
  private object Cookies : CookieManager() {
    private var takes = true
    private var takesOthers = false
    private val kept = HashMap<String, LinkedHashMap<String, String>>()

    private fun host(url: String?) = Uri.parse(if (url?.contains("://") == true) url else "http://$url").host.orEmpty()

    override fun setAcceptCookie(accept: Boolean) { takes = accept }
    override fun acceptCookie() = takes
    override fun setAcceptThirdPartyCookies(view: WebView?, accept: Boolean) { takesOthers = accept }
    override fun acceptThirdPartyCookies(view: WebView?) = takesOthers

    @Synchronized
    override fun setCookie(url: String?, value: String?) {
      val (name, text) = value.orEmpty().substringBefore(';').split('=', limit = 2).let { it[0].trim() to it.getOrElse(1) { "" }.trim() }
      val expired = Regex("max-age=(0|-\\d+)", RegexOption.IGNORE_CASE).containsMatchIn(value.orEmpty())
      kept.getOrPut(host(url)) { LinkedHashMap() }.let { if (expired) it.remove(name) else it.put(name, text) }
    }

    override fun setCookie(url: String?, value: String?, back: ValueCallback<Boolean>?) { setCookie(url, value); told(back, true) }

    @Synchronized
    override fun getCookie(url: String?): String? = kept[host(url)]?.ifEmpty { null }?.entries?.joinToString("; ") { "${it.key}=${it.value}" }

    override fun getCookie(url: String?, privately: Boolean) = getCookie(url)
    override fun removeSessionCookie() {}
    override fun removeSessionCookies(back: ValueCallback<Boolean>?) = told(back, false)

    @Synchronized override fun removeAllCookie() = kept.clear()
    override fun removeAllCookies(back: ValueCallback<Boolean>?) { val any = hasCookies(); removeAllCookie(); told(back, any) }

    @Synchronized override fun hasCookies() = kept.values.any { it.isNotEmpty() }
    override fun hasCookies(privately: Boolean) = hasCookies()
    override fun removeExpiredCookie() {}
    override fun flush() {}
    override fun allowFileSchemeCookiesImpl() = false
    override fun setAcceptFileSchemeCookiesImpl(accept: Boolean) {}
  }

  @Suppress("OVERRIDE_DEPRECATION")
  private object Database : WebViewDatabase() {
    override fun hasUsernamePassword() = false
    override fun clearUsernamePassword() {}
    override fun hasHttpAuthUsernamePassword() = false
    override fun clearHttpAuthUsernamePassword() {}
    override fun setHttpAuthUsernamePassword(host: String?, realm: String?, name: String?, password: String?) {}
    override fun getHttpAuthUsernamePassword(host: String?, realm: String?): Array<String>? = null
    override fun hasFormData() = false
    override fun clearFormData() {}
  }

  private object Tracing : TracingController() {
    override fun start(config: TracingConfig) {}
    override fun stop(out: java.io.OutputStream?, on: java.util.concurrent.Executor) = false
    override fun isTracing() = false
  }

  private object Workers : ServiceWorkerController() {
    private val settings =
      object : ServiceWorkerWebSettings() {
        private var cache = android.webkit.WebSettings.LOAD_DEFAULT
        private var content = true
        private var files = false
        private var blocked = false
        override fun setCacheMode(mode: Int) { cache = mode }
        override fun getCacheMode() = cache
        override fun setAllowContentAccess(allow: Boolean) { content = allow }
        override fun getAllowContentAccess() = content
        override fun setAllowFileAccess(allow: Boolean) { files = allow }
        override fun getAllowFileAccess() = files
        override fun setBlockNetworkLoads(block: Boolean) { blocked = block }
        override fun getBlockNetworkLoads() = blocked
      }

    override fun getServiceWorkerWebSettings(): ServiceWorkerWebSettings = settings
    override fun setServiceWorkerClient(client: ServiceWorkerClient?) {}
  }
}
