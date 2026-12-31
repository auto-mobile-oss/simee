package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.content.Context
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.prototype.*
import dev.jasonpearson.automobile.prototype.video.media3.Media3PrototypeVideoEngine

/**
 * The haptics, sound, connectivity, links, settings, share and media player modules, the clipboard,
 * and the contract test module debug builds carry.
 */
internal fun prototypeRuntimePlatform(
  context: Context,
  clipboard: PrototypeClipboard? = null,
  /** What moves the overlay off the share sheet; an activity host is under the sheet already. */
  sheetGate: PrototypeSystemSheetGate = NoPrototypeSystemSheetGate,
  /** Where the media players find a file by its asset id. */
  media: PrototypeMediaUris = PrototypeMediaUris.None,
): PrototypePlatform {
  // A saved prototype's Activity can ask; the overlay has none. It shows one dialog at a time.
  val activity = context as? ComponentActivity
  val prompts = PrototypePromptSlot()
  return PrototypePlatform(
    PrototypeCaptureModules.retain(
      prototypeFeedbackModules(context) +
        listOfNotNull(
          TestPlatformModule(),
          clipboard?.let { PrototypeClipboardModule(it) },
        ) +
        listOfNotNull(
          (context as? Activity)?.let { PrototypeBiometricModule(AndroidBiometricSource(it)) },
          (context as? Activity)?.let { PrototypeSecureStorageModule.fileBacked(it) },
          activity?.let {
            PrototypePermissionsModule(androidPrototypePermissionSources(it, prompts))
          },
        ) +
        PrototypeMediaModule(
          Media3PrototypeVideoEngine(context),
          media,
          // Asked for at a download: the service has no cache directory while it is constructed.
          remote = { url -> PrototypeDeviceNetwork.media(context).fetch(url) },
        ) +
        PrototypeAuthModule.keystoreBacked(context) +
        PrototypeCommerceModule.keystoreBacked(context) +
        PrototypeLocationModule(
          AndroidLocationSource(context, activity?.let { AndroidLocationPrompt(it, prompts) }),
        ) +
        PrototypeNotificationsModule(AndroidNotificationSource(context), takesPushes = true) +
        PrototypeSensorsModule(AndroidSensorSource(context)) +
        PrototypeBleModule() +
        PrototypeCastModule() +
        PrototypeConnectivityModule(AndroidConnectivitySource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.BATTERY, AndroidBatteryStatusSource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.POWER, AndroidPowerStatusSource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.AUDIO, AndroidAudioStatusSource(context)) +
        PrototypeLinksModule(AndroidUrlOpener(SystemLinkGateway(context))) +
        PrototypeSettingsModule(AndroidSettingsOpener(SystemSettingsGateway(context))) +
        PrototypeShareModule(AndroidShareSheet(context, sheetGate)),
      AndroidPrototypeCaptureSupport(context),
    ),
  )
}
