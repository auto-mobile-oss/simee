package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.PictureInPictureParams
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import android.util.Rational
import androidx.activity.ComponentActivity
import androidx.annotation.ChecksSdkIntAtLeast
import androidx.annotation.RequiresApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** The small window of a host that is an Activity of its own; an overlay has none (#4078). */
@InternalAutoMobilePrototypeApi
interface PrototypePictureInPicture {
  /** Whether the device has such windows; Android 7 and some small devices don't. */
  val available: Boolean

  /** Whether the host is in the small window now. */
  val active: StateFlow<Boolean>

  /** Asks for the small window, for a picture of [aspect]; false when the system refuses. */
  fun enter(aspect: Float?): Boolean

  /** Whether leaving the app now puts a picture of [aspect] in the small window. */
  fun follow(aspect: Float?, onLeave: Boolean)
}

/** [activity]'s small window. Its manifest entry declares `supportsPictureInPicture`. */
@InternalAutoMobilePrototypeApi
class AndroidPictureInPicture(private val activity: ComponentActivity) : PrototypePictureInPicture {
  override val available =
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
      activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
  private val mutableActive = MutableStateFlow(activity.isInPictureInPictureMode)
  override val active = mutableActive.asStateFlow()
  private var followed: Pair<Rational?, Boolean> = null to false

  init {
    activity.addOnPictureInPictureModeChangedListener {
      mutableActive.value = it.isInPictureInPictureMode
    }
    // From API 31 the system does this itself, in time for its own animation.
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S)
      activity.addOnUserLeaveHintListener {
        val (ratio, onLeave) = followed
        if (onLeave) ask { activity.enterPictureInPictureMode(params(ratio, true)) }
      }
  }

  override fun enter(aspect: Float?): Boolean = ask {
    activity.enterPictureInPictureMode(params(pictureInPictureRatio(aspect), followed.second))
  }

  override fun follow(aspect: Float?, onLeave: Boolean) {
    val next = pictureInPictureRatio(aspect) to onLeave
    if (next == followed) return
    followed = next
    ask {
      activity.setPictureInPictureParams(params(next.first, onLeave))
      true
    }
  }

  @RequiresApi(Build.VERSION_CODES.O)
  private fun params(ratio: Rational?, onLeave: Boolean): PictureInPictureParams {
    val builder = PictureInPictureParams.Builder().setAspectRatio(ratio)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) builder.setAutoEnterEnabled(onLeave)
    return builder.build()
  }

  /** The system throws where the activity may not: a locked task, or no such window here. */
  @ChecksSdkIntAtLeast(api = Build.VERSION_CODES.O, lambda = 0)
  private inline fun ask(window: () -> Boolean): Boolean =
    try {
      available && window()
    } catch (error: IllegalStateException) {
      Log.w(TAG, "Picture-in-picture refused", error)
      false
    }

  companion object {
    private const val TAG = "PrototypePip"
  }
}

/** [aspect] within what the system takes, which is from 1:2.39 to 2.39:1; null leaves it alone. */
internal fun pictureInPictureRatio(aspect: Float?): Rational? {
  if (aspect == null || !aspect.isFinite() || aspect <= 0f) return null
  return Rational((aspect.coerceIn(1 / MAX_RATIO, MAX_RATIO) * RATIO_UNIT).toInt(), RATIO_UNIT)
}

private const val MAX_RATIO = 2.38f
private const val RATIO_UNIT = 1000
