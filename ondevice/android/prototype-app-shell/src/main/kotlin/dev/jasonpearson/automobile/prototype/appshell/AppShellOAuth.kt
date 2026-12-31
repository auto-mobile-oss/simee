package dev.jasonpearson.automobile.prototype.appshell

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeOAuthFlow
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeOAuthResult
import dev.jasonpearson.automobile.protocol.PrototypeOAuth
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import java.io.IOException
import java.security.SecureRandom
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** The extra that makes a browser show a URL as a Custom Tab; AndroidX Browser sends the same. */
private const val CUSTOM_TABS_SESSION = "android.support.customtabs.extra.SESSION"

/** Opens [url] in a Custom Tab of the user's browser, over this task; false without a browser. */
internal fun openCustomTab(activity: ComponentActivity, url: String): Boolean {
  val intent =
    Intent(Intent.ACTION_VIEW, Uri.parse(url))
      .addCategory(Intent.CATEGORY_BROWSABLE)
      .putExtras(Bundle().apply { putBinder(CUSTOM_TABS_SESSION, null) })
  return try {
    activity.startActivity(intent)
    true
  } catch (_: ActivityNotFoundException) {
    false
  }
}

/**
 * One sign-in at a time with a real provider (#4094): the authorization page in [browser], the
 * redirect that comes back through [redirect], and the token request. The verifier and the state
 * live only while it waits, so a sign-in doesn't outlive the process. Called on the main thread.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal class AppShellOAuth(
  val redirectUri: String,
  private val browser: (String) -> Boolean,
  private val exchange: (PrototypeOAuth.Config, String) -> Pair<Int, String> = ::postToken,
  private val random: () -> String = ::randomValue,
  private val io: CoroutineDispatcher = Dispatchers.IO,
) : PrototypeOAuthFlow {
  private class Waiting(val state: String) {
    /** Null when the user came back without a redirect. */
    val answer = CompletableDeferred<PrototypeOAuth.Redirect?>()
    var covered = false
  }

  private var waiting: Waiting? = null

  override suspend fun signIn(config: PrototypeOAuth.Config): PrototypeOAuthResult {
    if (waiting != null)
      return failed(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "A sign-in is already open")
    val verifier = random()
    val current = Waiting(random())
    waiting = current
    val redirect =
      try {
        val url = PrototypeOAuth.authorizationUrl(config, redirectUri, current.state, verifier)
        if (!browser(url))
          return failed(PlatformErrorCode.UNAVAILABLE, "No browser can show the sign-in page")
        current.answer.await()
      } finally {
        if (waiting === current) waiting = null
      }
    return when (redirect) {
      is PrototypeOAuth.Redirect.Code -> token(config, redirect.code, verifier)
      is PrototypeOAuth.Redirect.Refused ->
        failed(PlatformErrorCode.PLATFORM_ERROR, redirect.message)
      else -> failed(PlatformErrorCode.CANCELLED, "Sign-in cancelled")
    }
  }

  /**
   * Takes [url] when it is this app's redirect, whether or not a sign-in waits for it: it carries a
   * code and must not reach the prototype's links.
   */
  fun redirect(url: String): Boolean {
    if (!PrototypeOAuth.isRedirect(url, redirectUri)) return false
    val current = waiting ?: return true
    val redirect = PrototypeOAuth.redirect(url, redirectUri, current.state)
    if (redirect != PrototypeOAuth.Redirect.Unrelated) current.answer.complete(redirect)
    return true
  }

  /** The browser covered the app. */
  fun covered() {
    waiting?.covered = true
  }

  /** The app is in front again; without a redirect by now the user closed the page. */
  fun returned() {
    waiting?.takeIf { it.covered }?.answer?.complete(null)
  }

  private suspend fun token(
    config: PrototypeOAuth.Config,
    code: String,
    verifier: String,
  ): PrototypeOAuthResult {
    val form = PrototypeOAuth.tokenRequest(config, redirectUri, code, verifier)
    val (status, body) =
      try {
        withContext(io) { exchange(config, form) }
      } catch (error: IOException) {
        // Only the type: a transport's message may quote the request.
        return failed(
          PlatformErrorCode.PLATFORM_ERROR,
          "The token endpoint can't be reached (${error.javaClass.simpleName})",
        )
      }
    return PrototypeOAuth.token(status, body)?.let(PrototypeOAuthResult::SignedIn)
      ?: failed(
        PlatformErrorCode.PLATFORM_ERROR,
        "The token endpoint gave no bearer token (HTTP $status)",
      )
  }

  private fun failed(code: PlatformErrorCode, message: String) =
    PrototypeOAuthResult.Failed(code, message)
}

private fun randomValue() = PrototypeOAuth.base64Url(ByteArray(32).also(SecureRandom()::nextBytes))
