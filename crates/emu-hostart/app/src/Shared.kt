// What a phone keeps for all apps, and this process for its one: the clipboard, and who watches which content.
package simee.host

import android.content.ClipData
import android.content.IOnPrimaryClipChangedListener
import android.database.IContentObserver
import android.net.Uri

/** The clipboard, empty at first. */
class Clipboard {
  private var clip: ClipData? = null
  private val listeners = ArrayList<IOnPrimaryClipChangedListener>()

  private fun put(c: ClipData?) {
    synchronized(this) { clip = c; listeners.toList() }.forEach { it.dispatchPrimaryClipChanged() }
  }

  val answers: Map<String, Answer> =
    mapOf(
      "setPrimaryClip" to { a -> put(a[0] as ClipData?) },
      "clearPrimaryClip" to { _ -> put(null) },
      "getPrimaryClip" to { _ -> clip },
      "getPrimaryClipDescription" to { _ -> clip?.description },
      "hasPrimaryClip" to { _ -> clip != null },
      "hasClipboardText" to { _ -> clip?.getItemAt(0)?.text?.isNotEmpty() ?: false },
      "addPrimaryClipChangedListener" to { a -> synchronized(this) { listeners += a[0] as IOnPrimaryClipChangedListener }; null },
      "removePrimaryClipChangedListener" to { a -> synchronized(this) { listeners.removeAll { it.asBinder() === (a[0] as IOnPrimaryClipChangedListener).asBinder() } }; null },
    )
}

/** Who watches which content, and telling them: the app's own providers' too. */
class Observers {
  private class Entry(val uri: Uri, val below: Boolean, val to: IContentObserver)

  private val entries = ArrayList<Entry>()

  private fun path(u: Uri) = listOf(u.authority) + u.pathSegments

  /** As ContentService's tree of them has it: a change of a folder is one of all in it, and of what is in it only for who asked. */
  private fun Entry.sees(changed: Uri, flags: Int): Boolean {
    val mine = path(uri)
    val its = path(changed)
    return if (mine.size < its.size) below && its.subList(0, mine.size) == mine
    else mine.subList(0, its.size) == its && !(below && flags and SKIP_BELOW != 0)
  }

  private fun changed(uris: List<Uri>, by: IContentObserver?, selfToo: Boolean, flags: Int, user: Int) {
    val told = synchronized(this) { entries.toList() }
    for (e in told.distinctBy { it.to.asBinder() }) {
      val self = by != null && by.asBinder() === e.to.asBinder()
      if (self && !selfToo) continue
      val seen = uris.filter { u -> told.any { it.to.asBinder() === e.to.asBinder() && it.sees(u, flags) } }
      if (seen.isNotEmpty()) e.to.onChangeEtc(self, seen.toTypedArray(), flags, user)
    }
  }

  val answers: Map<String, Answer> =
    mapOf(
      "registerContentObserver" to { a -> synchronized(this) { entries += Entry(a[0] as Uri, a[1] as Boolean, a[2] as IContentObserver) }; null },
      "unregisterContentObserver" to { a -> synchronized(this) { entries.removeAll { it.to.asBinder() === (a[0] as IContentObserver).asBinder() } }; null },
      "notifyChange" to { a -> changed((a[0] as Array<*>).map { it as Uri }, a[1] as IContentObserver?, a[2] as Boolean, a[3] as Int, a[4] as Int) },
    )

  private companion object {
    /** ContentResolver.NOTIFY_SKIP_NOTIFY_FOR_DESCENDANTS. */
    const val SKIP_BELOW = 2
  }
}
