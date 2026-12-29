// A screen with a WebView, on a phone without a network: what it says of itself, and what it tells the app of each page
// it is asked for, a line each. And which roles the phone has for an app, and a datagram socket. The same on a phone, but for pages of the app's own.
package simee.fixture.broadcasts

import android.app.Activity
import android.app.role.RoleManager
import android.graphics.Bitmap
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.concurrent.thread

class Browsing : Activity() {
  private val lines = ArrayList<String>()
  private lateinit var view: TextView
  private lateinit var web: WebView

  private fun say(line: String) {
    lines += line
    view.text = lines.joinToString("\n")
    android.util.Log.i("simee.fixture", line)
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this)
    say("package: ${WebView.getCurrentWebViewPackage()?.run { "$packageName $versionName $longVersionCode" }}")
    say("feature: ${packageManager.hasSystemFeature("android.software.webview")}")
    val roles = getSystemService(RoleManager::class.java)
    val names = listOf("ASSISTANT", "BROWSER", "CALL_REDIRECTION", "CALL_SCREENING", "DIALER", "EMERGENCY", "HOME", "NOTES", "SMS", "WALLET")
    say("roles: ${names.filter { roles.isRoleAvailable("android.app.role.$it") }}")
    say("held: ${names.filter { roles.isRoleHeld("android.app.role.$it") }}")
    say("asks: ${roles.createRequestRoleIntent(RoleManager.ROLE_SMS).run { "$action ${`package`} ${extras?.keySet()?.toList()}" }}")
    web = WebView(this)
    val getter = Regex("(get|is|allow|support|enable).*")
    web.settings.let { s ->
      for (m in WebSettings::class.java.methods.sortedBy { it.name }) {
        if (m.parameterCount != 0 || m.declaringClass != WebSettings::class.java || !getter.matches(m.name)) continue
        say("${m.name}: ${try { m.invoke(s) } catch (e: Exception) { (e.cause ?: e).javaClass.name }}")
      }
    }
    web.webChromeClient =
      object : WebChromeClient() {
        override fun onReceivedTitle(view: WebView, title: String?) = say("title: $title")
      }
    web.webViewClient =
      object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean = false.also { say("asked: ${request.url}") }
        override fun onPageStarted(view: WebView, url: String?, icon: Bitmap?) = say("started: $url $icon ${view.url} ${view.title}")
        override fun onPageCommitVisible(view: WebView, url: String?) = say("visible: $url")
        override fun onPageFinished(view: WebView, url: String?) = say("finished: $url ${view.url} ${view.originalUrl} ${view.title} ${view.progress}")
        override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) =
          say("error: ${request.url} ${request.isForMainFrame} ${request.method} ${error.errorCode} ${error.description}")
      }
    setContentView(
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        fitsSystemWindows = true
        addView(web, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 600))
        addView(view)
      }
    )
    val main = Handler(Looper.getMainLooper())
    val steps =
      listOf<() -> Unit>(
        { say("new: ${web.url} ${web.title} ${web.progress} ${web.canGoBack()} ${web.contentHeight} ${web.copyBackForwardList().size}") },
        { web.loadUrl("https://simee.invalid/page") },
        { web.loadUrl("about:blank") },
        { web.evaluateJavascript("1 + 1", object : ValueCallback<String> {
          override fun onReceiveValue(value: String?) = say("script: $value")
        }) },
        { web.loadUrl("file:///android_asset/none.html") },
        { say("list: ${web.copyBackForwardList().run { "$size $currentIndex ${currentItem?.url}" }} ${web.canGoBack()}") },
        {
          val c = CookieManager.getInstance()
          c.setCookie("https://a.example/x", "one=1; Path=/")
          c.setCookie("https://a.example/", "two=2")
          say("cookies: ${c.acceptCookie()} ${c.hasCookies()} ${c.getCookie("https://a.example/")} ${c.getCookie("https://b.example/")}")
        },
        { say(try { WebView.setDataDirectorySuffix("x"); "suffix" } catch (e: IllegalStateException) { "suffix: ${e.message}" }) },
        {
          thread {
            val told =
              java.net.DatagramSocket().use { s ->
                val sent = try { s.send(java.net.DatagramPacket(ByteArray(1), 1, java.net.InetAddress.getByName("192.0.2.1"), 9)).let { "sent" } } catch (e: java.io.IOException) { "${e.javaClass.simpleName} ${e.message}" }
                s.soTimeout = 50
                val got = try { s.receive(java.net.DatagramPacket(ByteArray(1), 1)).let { "got" } } catch (e: java.io.IOException) { e.javaClass.simpleName }
                "datagram: ${s.isBound} ${s.localPort > 1023} ${s.localAddress} $sent $got"
              }
            runOnUiThread { say(told) }
          }
        },
        { web.destroy(); say("over") },
      )
    steps.forEachIndexed { i, f -> main.postDelayed(f, 700L * (i + 1)) }
  }
}
