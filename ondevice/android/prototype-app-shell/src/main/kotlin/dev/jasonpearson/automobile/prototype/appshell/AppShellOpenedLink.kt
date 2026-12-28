package dev.jasonpearson.automobile.prototype.appshell

import android.content.SharedPreferences

/**
 * The link that opened the app's task. Since API 37 a task outlives an update of its app: opened
 * from the launcher, it creates the activity again with the intent it began with, and no saved
 * state (#4050). The link in that intent was followed by the version before.
 */
internal data class AppShellOpenedLink(
  val task: Int,
  val url: String,
  /** When the version that followed it was installed. */
  val installed: Long,
) {
  /** Whether this one is [before], come back with a new version of the app. */
  fun repeats(before: AppShellOpenedLink?): Boolean =
    before != null &&
      before.task == task &&
      before.url == url &&
      before.installed != installed

  fun save(to: SharedPreferences) =
    to.edit().putInt("task", task).putString("url", url).putLong("installed", installed).apply()

  companion object {
    fun saved(from: SharedPreferences): AppShellOpenedLink? {
      val url = from.getString("url", null) ?: return null
      return AppShellOpenedLink(from.getInt("task", 0), url, from.getLong("installed", 0))
    }
  }
}
