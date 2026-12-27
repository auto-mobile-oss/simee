package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.service.chooser.ChooserResult
import androidx.annotation.RequiresApi
import androidx.core.content.FileProvider
import androidx.core.content.IntentCompat

/**
 * An activity with no UI that opens the share sheet for [ShareInProgress], because only an activity
 * learns that the sheet closed. Not exported. It ends as soon as the share does.
 */
class PrototypeShareActivity : Activity() {
  private var share: ShareInProgress? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    // No share when the process was restarted under the sheet: nothing waits for an answer.
    val share = ShareInProgress.find(intent.getStringExtra(EXTRA_SHARE_ID))
    val send = share?.send
    if (share == null || send == null || !share.attach(this)) {
      finishActivity(REQUEST)
      finish()
      return
    }
    this.share = share
    // A recreated activity still gets the result of the sheet the first one opened.
    if (savedInstanceState != null) return
    try {
      startActivityForResult(shareChooser(this, share.id, send), REQUEST)
    } catch (@Suppress("SwallowedException") error: ActivityNotFoundException) {
      share.reports.trySend(ShareReport.Ended(PrototypeShareOutcome.Unavailable))
    }
  }

  @Deprecated("The platform activity has no other result callback.")
  override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
    if (requestCode == REQUEST) share?.reports?.trySend(ShareReport.SheetClosed)
  }

  /**
   * The sheet is translucent, so this activity stays visible under it. It stops when the user
   * leaves the sheet for another app or the screen turns off; the sheet would otherwise wait, out
   * of recents, where nobody can reach it.
   */
  override fun onStop() {
    super.onStop()
    if (!isChangingConfigurations) share?.reports?.trySend(ShareReport.SheetClosed)
  }

  override fun onDestroy() {
    share?.detach(this)
    super.onDestroy()
  }

  internal companion object {
    const val EXTRA_SHARE_ID = "share"
    const val REQUEST = 1
  }
}

/** Hears from the system which target the user picked in the sheet. Not exported. */
class PrototypeShareReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val share = ShareInProgress.find(intent.getStringExtra(EXTRA_SHARE_ID)) ?: return
    share.reports.trySend(
      ShareReport.Ended(PrototypeShareOutcome.Shared(chosenComponent(intent)?.packageName)),
    )
  }

  /** Android 15 sends a [ChooserResult], with no component for the sheet's own Copy and Edit. */
  private fun chosenComponent(intent: Intent): ComponentName? =
    IntentCompat.getParcelableExtra(
      intent,
      Intent.EXTRA_CHOSEN_COMPONENT,
      ComponentName::class.java,
    ) ?: if (Build.VERSION.SDK_INT >= 35) resultComponent(intent) else null

  @RequiresApi(35)
  private fun resultComponent(intent: Intent): ComponentName? =
    intent
      .getParcelableExtra(Intent.EXTRA_CHOOSER_RESULT, ChooserResult::class.java)
      ?.selectedComponent

  internal companion object {
    const val ACTION = "dev.jasonpearson.automobile.prototype.SHARE_CHOSEN"
    const val EXTRA_SHARE_ID = "share"
  }
}

/**
 * Serves the temporary copies of shared files to the chosen target, read-only. A class of its own,
 * because an app that embeds the renderer may declare androidx's `FileProvider` itself and two
 * providers of one class do not merge.
 */
class PrototypeShareFileProvider : FileProvider() {
  internal companion object {
    /** Under the cache directory; `res/xml/prototype_share_paths.xml` names it too. */
    const val DIRECTORY = "prototype-share"

    /** The manifest declares it as `<package>.prototype.share`. */
    fun authority(context: Context) = "${context.packageName}.prototype.share"
  }
}
