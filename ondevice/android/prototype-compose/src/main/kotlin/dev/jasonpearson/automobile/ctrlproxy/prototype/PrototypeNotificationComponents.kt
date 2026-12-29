package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.app.ActivityManager
import android.app.Notification
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.util.Log

/**
 * Responses that don't open the prototype, scheduled notifications that are due, and the system's
 * word that a channel was blocked.
 */
class PrototypeNotificationReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (PrototypeNotificationSchedule.receive(context, intent)) return
    PrototypeNotificationIntents.read(intent)?.let { respond(context, it) }
    PrototypeNotificationHub.shared.changed()
  }
}

/**
 * Brings the prototype's own task back and leaves at once. It never shows a window, so the user
 * goes from the tray straight to the prototype.
 */
class PrototypeNotificationActivity : Activity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val response = PrototypeNotificationIntents.read(intent)
    if (response != null) {
      show(PrototypeNotificationIntents.task(intent))
      respond(this, response)
    }
    finish()
  }

  private fun show(taskId: Int?) {
    val task =
      getSystemService(ActivityManager::class.java).appTasks.firstOrNull {
        taskId != null && it.id() == taskId
      }
    if (task != null) {
      try {
        task.moveToFront()
        return
      } catch (error: IllegalArgumentException) {
        Log.w("PrototypeNotifications", "The prototype's task has gone", error)
      }
    }
    // The response waits in the hub until the user shows the prototype again.
    packageManager.getLaunchIntentForPackage(packageName)?.let(::startActivity)
  }

  @Suppress("DEPRECATION")
  private fun ActivityManager.AppTask.id(): Int? = taskInfo?.let {
    if (Build.VERSION.SDK_INT >= 29) it.taskId else it.id
  }
}

private fun respond(context: Context, response: PrototypeNotificationResponse) {
  val manager = context.getSystemService(NotificationManager::class.java)
  val tag = PrototypeNotificationTags.of(response.prototypeId, response.notificationId)
  val posted = manager.activeNotifications.firstOrNull { it.tag == tag }
  when (response.occurrence) {
    // The system shows a spinner on the reply until the notification is posted again.
    PrototypeNotificationOccurrence.REPLY ->
      posted?.let {
        manager.notify(
          tag,
          it.id,
          Notification.Builder.recoverBuilder(context, it.notification)
            .setRemoteInputHistory(arrayOf(response.reply.orEmpty()))
            .setOnlyAlertOnce(true)
            .build(),
        )
      }
    // A tap removes the notification by itself; an action has to ask for it, as on iOS.
    PrototypeNotificationOccurrence.ACTION ->
      posted?.takeIf { it.isClearable }?.let { manager.cancel(tag, it.id) }
    else -> Unit
  }
  PrototypeNotificationHub.shared.deliver(response)
}
