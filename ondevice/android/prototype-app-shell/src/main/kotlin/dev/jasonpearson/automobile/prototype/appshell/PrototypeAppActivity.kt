package dev.jasonpearson.automobile.prototype.appshell

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.LocalPrototypePage
import dev.jasonpearson.automobile.ctrlproxy.prototype.LocalPrototypeRootBack
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeEventSink
import dev.jasonpearson.automobile.protocol.PrototypeAssetContract
import dev.jasonpearson.automobile.protocol.PrototypeOAuth
import dev.jasonpearson.automobile.prototype.AutoMobilePrototype
import dev.jasonpearson.automobile.prototype.EmbeddedPrototypeHost
import dev.jasonpearson.automobile.prototype.PrototypeAssets
import dev.jasonpearson.automobile.prototype.PrototypeNetwork
import dev.jasonpearson.automobile.prototype.PrototypeStorage
import dev.jasonpearson.automobile.prototype.ProvideEmbeddedPrototypeHost
import java.io.IOException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject

@OptIn(InternalAutoMobilePrototypeApi::class)
class PrototypeAppActivity : ComponentActivity() {
  private val links = AppShellLinkInbox()
  private val attachScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
  private val embeddedHost = EmbeddedPrototypeHost(attachScope, Mutex())
  private lateinit var attachTarget: RuntimeAttachTarget
  private var detachAttachTarget: (() -> Unit)? = null
  private val generation = mutableIntStateOf(0)
  private var lightPage: Boolean? = null
  private val remountGate = ResumedRemountGate { generation.intValue++ }
  private lateinit var oauth: AppShellOAuth
  /** Whether the stamped spec signs in for real, which makes its redirect this app's own. */
  private val signsInForReal by lazy {
    ApkPrototypeSource(assets).readSpec()?.let(::appShellOAuthConfig) != null
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    installSplashScreen()
    super.onCreate(savedInstanceState)
    drawBehindBars(light = true)
    lifecycle.addObserver(remountGate)
    val metadata =
      packageManager.getActivityInfo(componentName, PackageManager.GET_META_DATA).metaData
    val linkSchemes = metadata?.getString("automobile.prototype.linkSchemes")?.split(',').orEmpty()
    oauth =
      AppShellOAuth(
        PrototypeOAuth.redirectUri(linkSchemes.firstOrNull().orEmpty()),
        browser = { openCustomTab(this, it) },
      )
    takeOAuthRedirect(intent)
    val process = AndroidAppAttachProcess.get(applicationContext)
    attachTarget =
      RuntimeAttachTarget(embeddedHost, process) {
        resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK ==
          Configuration.UI_MODE_NIGHT_YES
      }
    detachAttachTarget = process.bind(attachTarget)
    embeddedHost.onRuntime = { attachTarget.runtime = it }
    embeddedHost.initializeRuntime = { runtime ->
      runtime.registeredLinkSchemes = linkSchemes
      links.attach(runtime::openLink)
    }
    // Main.immediate queues the launch URL under the interaction lock before composition starts.
    if (!openedBefore(intent)) deliverLink(intent, savedInstanceState)
    embeddedHost.nextSequence = { attachTarget.nextSequence() }
    embeddedHost.eventSink = PrototypeEventSink { process.agent.emit(it) }
    val source = ApkPrototypeSource(assets)
    val loader = AppShellLoader(source, PrototypeStorage.fileBacked(this))
    val media = AppShellMedia.of(this)
    val prototypeAssets =
      PrototypeAssets(
        image = {
          if (PrototypeAssetContract.isMediaId(it)) media.image(it) else source.readAsset(it)
        },
        font = source::readAsset,
      )
    setContent {
      MaterialTheme {
        AppContent(loader, prototypeAssets, media)
      }
    }
  }

  /**
   * The app draws to the window's edges on every Android version, with no band of Android's own
   * behind the navigation buttons, and with bar icons that show on a [light] or a dark page.
   */
  private fun drawBehindBars(light: Boolean) {
    if (lightPage == light) return
    lightPage = light
    val style =
      if (light) SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
      else SystemBarStyle.dark(Color.TRANSPARENT)
    enableEdgeToEdge(style, style)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    takeOAuthRedirect(intent)
    setIntent(intent)
    deliverLink(intent, null)
  }

  /** The provider's redirect carries a code: it goes to the sign-in and leaves the Intent. */
  private fun takeOAuthRedirect(intent: Intent?) {
    val url = intent?.dataString ?: return
    if (!PrototypeOAuth.isRedirect(url, oauth.redirectUri) || !signsInForReal) return
    // A redirect replayed from the task's history answers no sign-in.
    if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0) oauth.redirect(url)
    intent.data = null
  }

  override fun onResume() {
    super.onResume()
    oauth.returned()
  }

  /** Whether the version before followed the link that opened this task; else remembers it. */
  private fun openedBefore(intent: Intent): Boolean {
    val url = intent.dataString ?: return false
    val kept = getSharedPreferences("app-shell-link", MODE_PRIVATE)
    val installed = packageManager.getPackageInfo(packageName, 0).lastUpdateTime
    val opened = AppShellOpenedLink(taskId, url, installed)
    if (opened.repeats(AppShellOpenedLink.saved(kept))) return true
    opened.save(kept)
    return false
  }

  private fun deliverLink(intent: Intent?, savedInstanceState: Bundle?) {
    intent?.takePrototypeLaunchLink(savedInstanceState)?.let { url ->
      attachScope.launch { embeddedHost.interactions.withLock { links.receive(url) } }
    }
  }

  private fun flushRuntime() {
    val runtime = attachTarget.runtime
    attachScope.launch {
      withContext(NonCancellable) {
        embeddedHost.interactions.withLock {
          try {
            runtime?.flushStorage()
          } catch (error: IOException) {
            Log.w("PrototypeAppShell", "Cannot flush prototype storage", error)
          }
        }
      }
    }
  }

  override fun onStop() {
    oauth.covered()
    flushRuntime()
    super.onStop()
  }

  override fun onDestroy() {
    links.detach()
    detachAttachTarget?.invoke()
    flushRuntime()
    attachTarget.runtime?.close()
    attachScope.cancel()
    super.onDestroy()
  }

  @Composable
  private fun AppContent(
    loader: AppShellLoader,
    prototypeAssets: PrototypeAssets,
    media: AppShellMedia,
    ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
  ) {
    val state by
      produceState<AppShellState>(AppShellState.Loading, loader) {
        value =
          withContext(ioDispatcher) {
            try {
              loader.load()
            } catch (error: IOException) {
              Log.w("PrototypeAppShell", "Cannot read stamped prototype spec", error)
              AppShellState.CorruptSpec
            }
          }
      }
    val platform = remember(this) { appShellPlatform(this, media, oauth) }
    DisposableEffect(platform) {
      onDispose { platform.registry.modules.forEach { it.close() } }
    }
    Surface(Modifier.fillMaxSize()) {
      val current = state
      if (current is AppShellState.Ready) {
        // Root Back only backgrounds the task, so the renderer and its unsaved state stay alive.
        CompositionLocalProvider(
          LocalPrototypeRootBack provides { moveTaskToBack(true) },
          LocalPrototypePage provides { drawBehindBars(light = it.luminance() > 0.5f) },
        ) {
          val network = remember(current.spec) { appShellNetwork(this, current.spec) }
          key(generation.intValue) {
            ProvideEmbeddedPrototypeHost(embeddedHost) {
              DisposableEffect(generation.intValue) {
                onDispose {
                  flushRuntime()
                  // Compose disposes the prototype below first, so its recorder is closed by now.
                  media.clear()
                }
              }
              AutoMobilePrototype(
                platform = platform,
                network = network,
                spec = current.spec,
                assets = prototypeAssets,
                storage = loader.storage,
                handleBack = true,
                onDismiss = {
                  links.detach()
                  // Any other user dismissal ends the session; remount so returning is not blank,
                  // but
                  // only once the activity resumes so onAppear never runs while backgrounding.
                  if (appShellBackAction(depth = 1) == AppShellBackAction.MOVE_TASK_TO_BACK) {
                    if (moveTaskToBack(true)) remountGate.requestAfterBackgrounding()
                    else generation.intValue++
                  }
                },
              )
            }
          }
        }
      } else AppShellStatus(current) { moveTaskToBack(true) }
    }
  }
}

/**
 * The stamped spec's real provider, or null: the spec was validated when it was loaded or stamped.
 */
internal fun appShellOAuthConfig(spec: String): PrototypeOAuth.Config? =
  (runCatching { Json.parseToJsonElement(spec) }.getOrNull() as? JsonObject)
    ?.get("auth")
    ?.let { it as? JsonObject }
    ?.let(PrototypeOAuth.Config::of)

/** No transport, unless the spec signs in for real: then one, to its `tokenAudience` alone. */
private fun appShellNetwork(context: Context, spec: String): PrototypeNetwork {
  val config = appShellOAuthConfig(spec) ?: return PrototypeNetwork()
  return PrototypeNetwork(AppShellOAuthHttpClient(config, appShellBearer(context, config)))
}

/** Consume the Intent itself so a later recreation or history launch cannot replay it. */
internal fun Intent.takePrototypeLaunchLink(savedInstanceState: Bundle?): String? {
  if (
    savedInstanceState != null ||
      flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0 ||
      getBooleanExtra("automobile.prototype.linkConsumed", false)
  )
    return null
  val url = dataString ?: return null
  putExtra("automobile.prototype.linkConsumed", true)
  return url
}
