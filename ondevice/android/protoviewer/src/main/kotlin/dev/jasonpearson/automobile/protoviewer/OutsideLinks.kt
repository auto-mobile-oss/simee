package dev.jasonpearson.automobile.protoviewer

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.util.Log
import androidx.core.net.toUri
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeOutsideLinks

/** Opens a web page in the user's browser; false when nothing can show it. */
internal fun launchWebPage(context: Context, url: String): Boolean =
  try {
    context.startActivity(
      Intent(Intent.ACTION_VIEW, url.toUri()).addCategory(Intent.CATEGORY_BROWSABLE),
    )
    true
  } catch (error: ActivityNotFoundException) {
    Log.w("ProtoViewerLinks", "No app can open a web page", error)
    false
  }

/**
 * Where a prototype's web view sends its links. A release (non-debuggable) build has a destination,
 * which pins each page to the URL its spec authored; a debug build has none, and its pages keep the
 * spec's allowedOrigins (#4065).
 */
internal fun webViewOutsideLinks(context: Context): PrototypeOutsideLinks? =
  if (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) null
  else PrototypeOutsideLinks { launchWebPage(context, it) }
