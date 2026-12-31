package dev.jasonpearson.automobile.prototype.appshell

import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidBiometricSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidLocationPrompt
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidLocationSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidNotificationSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidPictureInPicture
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidPrototypeMicrophone
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidShareSheet
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAudioRecorderModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAuthModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeBiometricModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeBleModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeCastModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeCommerceModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeLocationModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeNotificationsModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePermissionsModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePromptSlot
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeRuntimePermission
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeSecureStorageModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeShareModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.androidPrototypeBluetoothPermission
import dev.jasonpearson.automobile.ctrlproxy.prototype.androidPrototypePermissionSources
import dev.jasonpearson.automobile.ctrlproxy.prototype.prototypeShaderCapabilities
import dev.jasonpearson.automobile.protocol.PrototypeOAuth
import dev.jasonpearson.automobile.prototype.PrototypePlatform
import dev.jasonpearson.automobile.prototype.video.media3.Media3PrototypeVideoEngine

/**
 * The platform modules the disposable shell registers (#14184), and its template's own. The caller
 * owns the result and closes its modules once the renderer detaches. Biometric prompts and
 * permission requests need the hosting activity. What `audioRecorder` records goes into [media],
 * and `media` plays it from there.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal fun appShellPlatform(
  activity: ComponentActivity,
  media: AppShellMedia = AppShellMedia.of(activity),
  oauth: AppShellOAuth? = null,
): PrototypePlatform {
  // An Activity shows one permission dialog at a time, whichever module asks.
  val prompts = PrototypePromptSlot()
  val bluetooth = androidPrototypeBluetoothPermission(activity, prompts)
  val permissions =
    androidPrototypePermissionSources(activity, prompts) +
      (PrototypeRuntimePermission.BLUETOOTH to bluetooth)
  return PrototypePlatform(
    listOf(
      PrototypeAuthModule.keystoreBacked(activity, oauth),
      PrototypeCommerceModule.keystoreBacked(activity),
      PrototypeLocationModule(
        AndroidLocationSource(activity, AndroidLocationPrompt(activity, prompts)),
      ),
      PrototypeBiometricModule(AndroidBiometricSource(activity)),
      PrototypeNotificationsModule(AndroidNotificationSource(activity), takesPushes = true),
      PrototypePermissionsModule(permissions),
      PrototypeSecureStorageModule.fileBacked(activity),
      PrototypeMediaModule(
        Media3PrototypeVideoEngine(activity),
        appShellMediaFiles(activity.assets, media),
        pictureInPicture = AndroidPictureInPicture(activity),
      ),
      // The simulated route only (#4091).
      PrototypeCastModule(),
      PrototypeAudioRecorderModule(
        AndroidPrototypeMicrophone(activity.applicationContext),
        media.recordings,
        { file, durationMs, id, wanted -> media.keep(file, durationMs, id, wanted) },
        media::lookup,
        permission = permissions.getValue(PrototypeRuntimePermission.MICROPHONE),
      ),
      PrototypeShareModule(AndroidShareSheet(activity)),
      // The one host with a BLE radio behind the module (#4095).
      PrototypeBleModule(
        AppShellBleRadio(
          AndroidBleStack(activity),
          androidPrototypeBluetoothPermission(activity, prompts),
        ),
      ),
    ) + templateModules(),
  )
}

/**
 * Renderer capabilities the shell does not wire: it passes the renderer no `PrototypeNetwork`
 * transport (nothing of the shell's makes HTTP requests; see each template's
 * `:dependency_boundary`), so a request would fail and a remote image would have no loader and
 * render only its error placeholder.
 */
val APP_SHELL_UNWIRED_CAPABILITIES: Set<String> =
  setOf(
    "prototype_network_v1",
    "prototype_network_device_v1",
    "prototype_network_upload_v1",
    "prototype_remote_image_v1",
  )

/** The deep-link gate the shell advertises because its manifest filter and activity route links. */
const val APP_SHELL_LINKS_CAPABILITY: String = "prototype_links_v1"

/** Real OAuth, which the shell's activity, Custom Tab and audience-bound transport provide. */
const val APP_SHELL_OAUTH_CAPABILITY: String = PrototypeOAuth.CAPABILITY

/**
 * What the packaged template's `capabilities.json` advertises to the host: the renderer's own
 * capabilities (core platform, clipboard, device and storage included) plus each registered
 * module's, without the SDK-gated renderer features a device at minSdk lacks and without
 * [APP_SHELL_UNWIRED_CAPABILITIES], plus [APP_SHELL_LINKS_CAPABILITY]: the shell's manifest and
 * activity deliver `amp-` links, so it advertises the gate the renderer cannot know about. The host
 * picks a template from this list, so it must never promise more than any install of the shell
 * provides.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
fun appShellTemplateCapabilities(platform: PrototypePlatform): Set<String> =
  (platform.capabilities -
      prototypeShaderCapabilities(Int.MAX_VALUE) -
      APP_SHELL_UNWIRED_CAPABILITIES + APP_SHELL_LINKS_CAPABILITY + APP_SHELL_OAUTH_CAPABILITY)
    .toSortedSet()
