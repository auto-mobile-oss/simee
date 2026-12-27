package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.content.Context
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.prototype.*
import dev.jasonpearson.automobile.prototype.video.media3.Media3PrototypeVideoEngine

/**
 * Haptics, sound, media players, the clipboard, connectivity, outbound links, settings deep links
 * and the share sheet need no runtime permission the overlay would have to request.
 */
internal fun prototypeRuntimePlatform(
  context: Context,
  clipboard: PrototypeClipboard? = null,
  /** What moves the overlay off the share sheet; an activity host is under the sheet already. */
  sheetGate: PrototypeSystemSheetGate = NoPrototypeSystemSheetGate,
  /** Where the media players find a file by its asset id. */
  media: PrototypeMediaUris = PrototypeMediaUris.None,
): PrototypePlatform =
  PrototypePlatform(
    PrototypeCaptureModules.retain(
      prototypeFeedbackModules(context) +
        listOfNotNull(clipboard?.let { PrototypeClipboardModule(it) }) +
        listOfNotNull(
          (context as? Activity)?.let { PrototypeBiometricModule(AndroidBiometricSource(it)) },
          (context as? Activity)?.let { PrototypeSecureStorageModule.fileBacked(it) },
          (context as? ComponentActivity)?.let {
            PrototypePermissionsModule(androidPrototypePermissionSources(it))
          },
        ) +
        PrototypeMediaModule(Media3PrototypeVideoEngine(context), media) +
        PrototypeAuthModule.keystoreBacked(context) +
        PrototypeLocationModule(AndroidLocationSource(context)) +
        PrototypeNotificationsModule(AndroidNotificationSource(context)) +
        PrototypeSensorsModule(AndroidSensorSource(context)) +
        PrototypeBleModule() +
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
