package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.content.Context
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.prototype.*
import dev.jasonpearson.automobile.prototype.video.media3.Media3PrototypeVideoEngine

/**
 * The haptics, sound, connectivity, links, settings and media player modules, the clipboard, and
 * the contract test module debug builds carry.
 */
internal fun prototypeRuntimePlatform(
  context: Context,
  clipboard: PrototypeClipboard? = null,
  media: PrototypeMediaUris = PrototypeMediaUris.None,
): PrototypePlatform =
  PrototypePlatform(
    PrototypeCaptureModules.retain(
      prototypeFeedbackModules(context) +
        listOfNotNull(
          TestPlatformModule(),
          clipboard?.let { PrototypeClipboardModule(it) },
        ) +
        listOfNotNull(
          (context as? Activity)?.let { PrototypeBiometricModule(AndroidBiometricSource(it)) },
          (context as? Activity)?.let { PrototypeSecureStorageModule.fileBacked(it) },
          (context as? ComponentActivity)?.let {
            PrototypePermissionsModule(androidPrototypePermissionSources(it))
          },
        ) +
        PrototypeMediaModule(Media3PrototypeVideoEngine(context), media) +
        PrototypeLocationModule(AndroidLocationSource(context)) +
        PrototypeNotificationsModule(AndroidNotificationSource(context)) +
        PrototypeSensorsModule(AndroidSensorSource(context)) +
        PrototypeConnectivityModule(AndroidConnectivitySource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.BATTERY, AndroidBatteryStatusSource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.POWER, AndroidPowerStatusSource(context)) +
        PrototypeDeviceStatusModule(DeviceStatusKind.AUDIO, AndroidAudioStatusSource(context)) +
        PrototypeLinksModule(AndroidUrlOpener(SystemLinkGateway(context))) +
        PrototypeSettingsModule(AndroidSettingsOpener(SystemSettingsGateway(context))),
      AndroidPrototypeCaptureSupport(context),
    ),
  )
