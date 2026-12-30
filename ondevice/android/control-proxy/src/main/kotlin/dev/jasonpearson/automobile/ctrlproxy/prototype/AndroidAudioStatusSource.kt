package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import android.database.ContentObserver
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.media.MediaRouter
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings

internal class AndroidAudioStatusSource(context: Context) :
  PrototypeDeviceStatusSource by AndroidDeviceStatusSource(AndroidAudioStatusGateway(context))

private class AndroidAudioStatusGateway(private val context: Context) : AndroidStatusGateway {
  private val manager by lazy { context.getSystemService(AudioManager::class.java) }

  override fun read() =
    PrototypeDeviceStatus.audio(
      AudioStatusReading(
        manager.getStreamVolume(AudioManager.STREAM_MUSIC),
        manager.getStreamMaxVolume(AudioManager.STREAM_MUSIC),
        manager.isStreamMute(AudioManager.STREAM_MUSIC),
        outputs().map { route(it.type) }.toSet(),
        manager.ringerMode,
      ),
    )

  /**
   * The outputs media plays through. Below API 33 nothing says which connected output is routed, so
   * every connected one is listed, and also where the system names none.
   */
  private fun outputs(): List<AudioDeviceInfo> {
    val routed =
      if (Build.VERSION.SDK_INT >= 33) manager.getAudioDevicesForAttributes(media) else emptyList()
    return routed.ifEmpty { manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).toList() }
  }

  override fun observe(changed: () -> Unit, retain: (() -> Unit) -> Unit) {
    val handler = Handler(Looper.getMainLooper())
    val observer =
      object : ContentObserver(handler) {
        override fun onChange(selfChange: Boolean) = changed()
      }
    context.contentResolver.registerContentObserver(Settings.System.CONTENT_URI, true, observer)
    retain { context.contentResolver.unregisterContentObserver(observer) }
    val callback =
      object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(addedDevices: Array<AudioDeviceInfo>) = changed()

        override fun onAudioDevicesRemoved(removedDevices: Array<AudioDeviceInfo>) = changed()
      }
    manager.registerAudioDeviceCallback(callback, handler)
    retain { manager.unregisterAudioDeviceCallback(callback) }
    observeStatusBroadcast(context, AudioManager.RINGER_MODE_CHANGED_ACTION, changed, retain)
    // Muting a stream writes no setting and connects no device.
    observeStatusBroadcast(context, STREAM_MUTE_CHANGED_ACTION, changed, retain)
    // Nor does moving playback to another output that was already connected.
    val router = context.getSystemService(MediaRouter::class.java)
    val routes =
      object : MediaRouter.SimpleCallback() {
        override fun onRouteSelected(
          router: MediaRouter,
          type: Int,
          info: MediaRouter.RouteInfo,
        ) = changed()

        override fun onRouteChanged(router: MediaRouter, info: MediaRouter.RouteInfo) = changed()
      }
    router.addCallback(MediaRouter.ROUTE_TYPE_LIVE_AUDIO, routes)
    retain { router.removeCallback(routes) }
  }

  private fun route(type: Int): String =
    when (type) {
      AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "speaker"
      AudioDeviceInfo.TYPE_WIRED_HEADSET,
      AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
      AudioDeviceInfo.TYPE_LINE_ANALOG -> "wired"
      AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
      AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
      AudioDeviceInfo.TYPE_BLE_HEADSET,
      AudioDeviceInfo.TYPE_BLE_SPEAKER,
      AudioDeviceInfo.TYPE_BLE_BROADCAST -> "bluetooth"
      AudioDeviceInfo.TYPE_USB_DEVICE,
      AudioDeviceInfo.TYPE_USB_ACCESSORY,
      AudioDeviceInfo.TYPE_USB_HEADSET -> "usb"
      else -> "other"
    }

  // Made at the first read, like all else here: registering the source touches no framework class.
  private val media: AudioAttributes by lazy {
    AudioAttributes.Builder()
      .setUsage(AudioAttributes.USAGE_MEDIA)
      .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
      .build()
  }
}

/** `AudioManager.STREAM_MUTE_CHANGED_ACTION`, which the SDK hides; the system alone may send it. */
internal const val STREAM_MUTE_CHANGED_ACTION = "android.media.STREAM_MUTE_CHANGED_ACTION"
