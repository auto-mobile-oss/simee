package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.Person
import androidx.core.app.RemoteInput
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.json.Json

/**
 * Posts as the app [context] belongs to: a stamped app and ProtoViewer under their own name, the
 * overlay as CtrlProxy, which says which prototype it is posting for in the notification's header.
 * Tags are `proto:<prototype id>:<notification id>`.
 */
class AndroidNotificationSource
internal constructor(
  private val context: Context,
  private val hub: PrototypeNotificationHub,
  private val findWindow: () -> PrototypeNotificationWindow?,
) : PrototypeNotificationSource {
  constructor(
    context: Context,
  ) : this(
    context,
    PrototypeNotificationHub.shared,
    { (context as? Activity)?.let { PrototypeNotificationWindow(it.taskId) } },
  )

  private val activity = context as? Activity
  // Lazy: a host registers its modules before it has a usable context.
  private val manager by lazy { NotificationManagerCompat.from(context) }
  private val window by lazy { findWindow() }
  private val schedule = PrototypeNotificationSchedule(context)
  private val service by lazy { context.getSystemService(NotificationManager::class.java) }
  // A permission dialog, or a visit to the notification settings, ends with the Activity resuming.
  private val resumed = LifecycleEventObserver { _, event ->
    if (event == Lifecycle.Event.ON_RESUME) hub.changed()
  }

  init {
    (activity as? LifecycleOwner)?.lifecycle?.addObserver(resumed)
  }

  override val changes: Flow<Unit> = hub.changes

  override fun responses(prototypeId: String): Flow<PrototypeNotificationResponse> =
    hub.responses(prototypeId)

  override fun declare(prototypeId: String, channels: List<PrototypeNotificationChannel>) {
    val declared = channels.associateBy { PrototypeNotificationTags.of(prototypeId, it.id) }
    manager.notificationChannelsCompat
      .map { it.id }
      .filter { it.startsWith(PrototypeNotificationTags.prefix(prototypeId)) && it !in declared }
      .forEach(manager::deleteNotificationChannel)
    manager.createNotificationChannelsCompat(
      declared.map { (id, channel) ->
        NotificationChannelCompat.Builder(id, importance(channel.importance))
          .setName(channel.name)
          .setDescription(channel.description)
          .setShowBadge(channel.showBadge)
          .build()
      },
    )
    schedule.arm(prototypeId)
  }

  override fun snapshot(prototypeId: String): PrototypeNotificationSnapshot {
    val prefix = PrototypeNotificationTags.prefix(prototypeId)
    val blocked =
      manager.notificationChannelsCompat
        .filter {
          it.id.startsWith(prefix) && it.importance == NotificationManagerCompat.IMPORTANCE_NONE
        }
        .map { it.id.removePrefix(prefix) }
        .toSet()
    return PrototypeNotificationSnapshot(
      permission(),
      blocked,
      posted(prefix).mapNotNull { entry(it, it.tag.removePrefix(prefix)) },
      schedule.list(prototypeId).map {
        PrototypeNotificationPending(it.request.id, it.request.group, it.fireAt)
      },
    )
  }

  private fun posted(prefix: String): List<StatusBarNotification> =
    service.activeNotifications.filter { it.tag?.startsWith(prefix) == true }

  private fun entry(posted: StatusBarNotification, id: String): PrototypeNotificationEntry? {
    val extras = posted.notification.extras.getBundle(EXTRAS) ?: return null
    return PrototypeNotificationEntry(
      id = id,
      channel = extras.getString(CHANNEL) ?: return null,
      title = extras.getString(TITLE) ?: return null,
      body = extras.getString(BODY),
      group = extras.getString(GROUP),
      badge = if (extras.containsKey(BADGE)) extras.getInt(BADGE) else null,
      ongoing = posted.notification.flags and Notification.FLAG_ONGOING_EVENT != 0,
      progress =
        when {
          !extras.containsKey(PROGRESS) -> null
          else -> PrototypeNotificationProgress(extras.getDouble(PROGRESS).takeIf { it >= 0 })
        },
      actions = extras.getStringArrayList(ACTIONS).orEmpty(),
      postedAt = posted.postTime,
      promoted =
        Build.VERSION.SDK_INT >= 36 &&
          posted.notification.flags and Notification.FLAG_PROMOTED_ONGOING != 0,
    )
  }

  private fun permission(): PrototypePermissionState {
    val permission = PrototypeRuntimePermission.NOTIFICATIONS.manifests.single()
    val granted =
      Build.VERSION.SDK_INT < 33 ||
        context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
    return when {
      granted ->
        if (manager.areNotificationsEnabled()) PrototypePermissionState.GRANTED
        else PrototypePermissionState.BLOCKED
      activity?.shouldShowRequestPermissionRationale(permission) == false ->
        PrototypePermissionState.NOT_DETERMINED
      else -> PrototypePermissionState.DENIED
    }
  }

  // The module checks the permission before it posts; without it the system drops the post.
  @SuppressLint("MissingPermission")
  override fun post(request: PrototypeNotificationRequest, images: Map<String, ByteArray>) {
    schedule.remove(request.prototypeId, request.id)
    val tag = PrototypeNotificationTags.of(request.prototypeId, request.id)
    manager.notify(tag, NOTIFICATION_ID, build(request, images))
    syncGroups(request.prototypeId, request)
  }

  override fun schedule(
    request: PrototypeNotificationRequest,
    images: Map<String, ByteArray>,
    delayMs: Long,
  ) = schedule.add(request, images, window, delayMs)

  override fun advance(prototypeId: String, ms: Long) = schedule.advance(prototypeId, ms)

  override fun cancel(prototypeId: String, ids: Set<String>) {
    ids.forEach { schedule.remove(prototypeId, it) }
    ids.forEach { manager.cancel(PrototypeNotificationTags.of(prototypeId, it), NOTIFICATION_ID) }
    syncGroups(prototypeId, null, gone = ids)
  }

  /**
   * Android shows notifications of one group as a group only under a summary. Two or more get one,
   * which stays while any is left: removing a summary removes its notifications too.
   */
  @SuppressLint("MissingPermission")
  private fun syncGroups(
    prototypeId: String,
    latest: PrototypeNotificationRequest?,
    gone: Set<String> = emptySet(),
  ) {
    val prefix = PrototypeNotificationTags.prefix(prototypeId)
    val groups =
      posted(prefix)
        .mapNotNull { entry(it, it.tag.removePrefix(prefix)) }
        .filter { it.id !in gone && it.id != latest?.id && it.group != null }
        .groupBy({ it.group }, { it.id })
        .toMutableMap()
    latest?.group?.let { groups[it] = groups[it].orEmpty() + latest.id }
    val summaries = PrototypeNotificationTags.summaryPrefix(prototypeId)
    service.activeNotifications
      .mapNotNull { it.tag }
      .filter { it.startsWith(summaries) }
      .filter { groups[it.removePrefix(summaries)].isNullOrEmpty() }
      .forEach { manager.cancel(it, NOTIFICATION_ID) }
    val group = latest?.group ?: return
    if (groups[group].orEmpty().size < 2) return
    manager.notify(summaries + group, NOTIFICATION_ID, summary(latest, group))
  }

  private fun summary(request: PrototypeNotificationRequest, group: String): Notification =
    builder(request)
      .setGroup(groupKey(request.prototypeId, group))
      .setGroupSummary(true)
      // The children alert for themselves.
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .setAutoCancel(true)
      .build()

  private fun builder(request: PrototypeNotificationRequest) =
    NotificationCompat.Builder(
        context,
        PrototypeNotificationTags.of(request.prototypeId, request.channel.id),
      )
      .setSmallIcon(android.R.drawable.ic_popup_reminder)
      .setPriority(priority(request.channel.importance))
      .apply { if (window == null) setSubText("Prototype ${request.prototypeId}") }

  private fun build(
    request: PrototypeNotificationRequest,
    images: Map<String, ByteArray>,
  ): Notification {
    val bitmaps = images.mapNotNull { (id, bytes) -> decode(bytes)?.let { id to it } }.toMap()
    val opened = Response(request, PrototypeNotificationOccurrence.OPENED)
    val builder =
      builder(request)
        .setContentTitle(request.title)
        .setContentText(request.body)
        .setOngoing(request.ongoing)
        .setAutoCancel(!request.ongoing)
        // Progress updates the notification many times; only the first post may alert.
        .setOnlyAlertOnce(request.progress != null)
        .setSilent(request.silent)
        .setContentIntent(pending(opened, opensApp = true))
        .setDeleteIntent(
          pending(Response(request, PrototypeNotificationOccurrence.DISMISSED), opensApp = false),
        )
        .addExtras(Bundle().apply { putBundle(EXTRAS, extras(request)) })
    request.largeImage?.let { bitmaps[it] }?.let(builder::setLargeIcon)
    request.group?.let { builder.setGroup(groupKey(request.prototypeId, it)) }
    request.badge?.let(builder::setNumber)
    request.progress?.let {
      builder.setProgress(
        PROGRESS_STEPS,
        ((it.fraction ?: 0.0) * PROGRESS_STEPS).toInt(),
        it.fraction == null,
      )
      if (it.promote) builder.setRequestPromotedOngoing(true)
    }
    style(request, bitmaps)?.let(builder::setStyle)
    request.actions.forEach { builder.addAction(action(request, it)) }
    return builder.build()
  }

  private fun extras(request: PrototypeNotificationRequest) =
    Bundle().apply {
      putString(CHANNEL, request.channel.id)
      putString(TITLE, request.title)
      request.body?.let { putString(BODY, it) }
      request.group?.let { putString(GROUP, it) }
      request.badge?.let { putInt(BADGE, it) }
      request.progress?.let { putDouble(PROGRESS, it.fraction ?: INDETERMINATE) }
      putStringArrayList(ACTIONS, ArrayList(request.actions.map { it.id }))
    }

  private fun style(
    request: PrototypeNotificationRequest,
    bitmaps: Map<String, Bitmap>,
  ): NotificationCompat.Style? =
    when (val style = request.style) {
      null -> request.progress?.takeIf { it.promote && Build.VERSION.SDK_INT >= 36 }?.let(::live)
      PrototypeNotificationStyle.BigText -> NotificationCompat.BigTextStyle().bigText(request.body)
      // A picture that isn't uploaded leaves the plain notification.
      is PrototypeNotificationStyle.BigPicture ->
        bitmaps[style.image]?.let { NotificationCompat.BigPictureStyle().bigPicture(it) }
      is PrototypeNotificationStyle.Inbox ->
        NotificationCompat.InboxStyle().also { inbox ->
          style.lines.forEach(inbox::addLine)
          style.summary?.let(inbox::setSummaryText)
        }
      is PrototypeNotificationStyle.Messaging -> messaging(request, style)
    }

  /** The template of a live update: the bar Android 16 draws for a progress. */
  private fun live(progress: PrototypeNotificationProgress): NotificationCompat.Style =
    NotificationCompat.ProgressStyle()
      .addProgressSegment(NotificationCompat.ProgressStyle.Segment(PROGRESS_STEPS))
      .setProgress(((progress.fraction ?: 0.0) * PROGRESS_STEPS).toInt())
      .setProgressIndeterminate(progress.fraction == null)

  private fun messaging(
    request: PrototypeNotificationRequest,
    style: PrototypeNotificationStyle.Messaging,
  ): NotificationCompat.Style {
    val messaging =
      NotificationCompat.MessagingStyle(Person.Builder().setName(style.self).build())
        .setConversationTitle(style.conversationTitle)
        // Android shows the conversation's title only for a group conversation.
        .setGroupConversation(style.conversationTitle != null)
    val now = System.currentTimeMillis()
    style.messages.forEachIndexed { index, message ->
      val from = message.from?.takeIf { it != style.self }
      messaging.addMessage(
        message.text,
        // Messages carry no time of their own; keep them in the order written.
        now - (style.messages.size - 1 - index),
        from?.let { Person.Builder().setName(it).setKey("${request.prototypeId}:$it").build() },
      )
    }
    return messaging
  }

  private fun action(
    request: PrototypeNotificationRequest,
    action: PrototypeNotificationAction,
  ): NotificationCompat.Action {
    val reply = action.replyPlaceholder
    if (reply == null) {
      val response = Response(request, PrototypeNotificationOccurrence.ACTION, action.id)
      return NotificationCompat.Action.Builder(
          0,
          action.label,
          pending(response, action.opensApp),
        )
        .build()
    }
    // A reply stays in the tray, whatever opensApp says.
    val response = Response(request, PrototypeNotificationOccurrence.REPLY, action.id)
    return NotificationCompat.Action.Builder(
        0,
        action.label,
        pending(response, opensApp = false, mutable = true),
      )
      .addRemoteInput(
        RemoteInput.Builder(PrototypeNotificationIntents.REPLY)
          .setLabel(reply.ifEmpty { action.label })
          .build(),
      )
      .setSemanticAction(NotificationCompat.Action.SEMANTIC_ACTION_REPLY)
      .build()
  }

  private class Response(
    val request: PrototypeNotificationRequest,
    val occurrence: PrototypeNotificationOccurrence,
    val actionId: String? = null,
  )

  /**
   * Android 12 lets a notification open an app only through an Activity, so a response that opens
   * the prototype goes through [PrototypeNotificationActivity] and the rest through the receiver.
   * The overlay has no window to come back to: its responses all go through the receiver.
   */
  private fun pending(
    response: Response,
    opensApp: Boolean,
    mutable: Boolean = false,
  ): PendingIntent {
    val opens = opensApp && window != null
    val request = response.request
    val target =
      if (opens) PrototypeNotificationActivity::class.java
      else PrototypeNotificationReceiver::class.java
    val intent =
      PrototypeNotificationIntents.write(
        Intent(context, target),
        PrototypeNotificationResponse(
          request.prototypeId,
          request.id,
          response.occurrence,
          response.actionId,
          data = request.data,
        ),
        window?.taskId,
      )
    // Only the reply's text is filled in by the system; everything else stays as written here.
    val change =
      when {
        !mutable -> PendingIntent.FLAG_IMMUTABLE
        Build.VERSION.SDK_INT >= 31 -> PendingIntent.FLAG_MUTABLE
        else -> 0
      }
    val flags = PendingIntent.FLAG_UPDATE_CURRENT or change
    return if (opens) {
      intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      PendingIntent.getActivity(context, 0, intent, flags)
    } else PendingIntent.getBroadcast(context, 0, intent, flags)
  }

  override fun close() {
    (activity as? LifecycleOwner)?.lifecycle?.removeObserver(resumed)
  }

  private companion object {
    const val NOTIFICATION_ID = 0
    const val PROGRESS_STEPS = 1000
    const val INDETERMINATE = -1.0
    const val MAX_IMAGE_SIDE = 1024
    const val EXTRAS = "automobile.prototype"
    const val CHANNEL = "channel"
    const val TITLE = "title"
    const val BODY = "body"
    const val GROUP = "group"
    const val BADGE = "badge"
    const val PROGRESS = "progress"
    const val ACTIONS = "actions"

    fun groupKey(prototypeId: String, group: String) =
      PrototypeNotificationTags.of(prototypeId, group)

    fun importance(name: String) =
      when (name) {
        "min" -> NotificationManagerCompat.IMPORTANCE_MIN
        "low" -> NotificationManagerCompat.IMPORTANCE_LOW
        "high" -> NotificationManagerCompat.IMPORTANCE_HIGH
        else -> NotificationManagerCompat.IMPORTANCE_DEFAULT
      }

    /** Before Android 8 there are no channels, and a notification carries its own priority. */
    fun priority(name: String) =
      when (name) {
        "min" -> NotificationCompat.PRIORITY_MIN
        "low" -> NotificationCompat.PRIORITY_LOW
        "high" -> NotificationCompat.PRIORITY_HIGH
        else -> NotificationCompat.PRIORITY_DEFAULT
      }

    /** Decoded small enough for the notification's parcel. */
    fun decode(bytes: ByteArray): Bitmap? {
      val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
      BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
      val side = maxOf(bounds.outWidth, bounds.outHeight)
      if (side <= 0) return null
      var sample = 1
      while (side / sample > MAX_IMAGE_SIDE) sample *= 2
      return BitmapFactory.decodeByteArray(
        bytes,
        0,
        bytes.size,
        BitmapFactory.Options().apply { inSampleSize = sample },
      )
    }
  }
}

/** `proto:<prototype id>:<name>`, the prototype id escaped so that its own `:` cannot alias. */
internal object PrototypeNotificationTags {
  fun prefix(prototypeId: String) = "proto:${escape(prototypeId)}:"

  fun of(prototypeId: String, name: String) = prefix(prototypeId) + name

  /** Not `proto:`, so a group's summary is never reported as one of the prototype's. */
  fun summaryPrefix(prototypeId: String) = "proto-group:${escape(prototypeId)}:"

  private fun escape(id: String) = id.replace("%", "%25").replace(":", "%3A")
}

/** A response as the intent the system hands back when the user acts. */
internal object PrototypeNotificationIntents {
  const val REPLY = "reply"
  private const val PROTOTYPE = "automobile.prototype.id"
  private const val NOTIFICATION = "automobile.prototype.notification"
  private const val OCCURRENCE = "automobile.prototype.occurrence"
  private const val ACTION = "automobile.prototype.action"
  private const val DATA = "automobile.prototype.data"
  private const val TASK = "automobile.prototype.task"

  fun write(intent: Intent, response: PrototypeNotificationResponse, taskId: Int?): Intent =
    intent
      // Extras don't distinguish pending intents, so the data names the notification and action.
      .setData(
        Uri.Builder()
          .scheme("automobile-notification")
          .authority(response.occurrence.name.lowercase())
          .appendPath(response.prototypeId)
          .appendPath(response.notificationId)
          .appendPath(response.actionId.orEmpty())
          .build(),
      )
      .putExtra(PROTOTYPE, response.prototypeId)
      .putExtra(NOTIFICATION, response.notificationId)
      .putExtra(OCCURRENCE, response.occurrence.name)
      .putExtra(ACTION, response.actionId)
      .putExtra(DATA, response.data.toString())
      .apply { taskId?.let { putExtra(TASK, it) } }

  fun read(intent: Intent): PrototypeNotificationResponse? {
    val occurrence =
      PrototypeNotificationOccurrence.entries.firstOrNull {
        it.name == intent.getStringExtra(OCCURRENCE)
      }
    return PrototypeNotificationResponse(
      intent.getStringExtra(PROTOTYPE) ?: return null,
      intent.getStringExtra(NOTIFICATION) ?: return null,
      occurrence ?: return null,
      intent.getStringExtra(ACTION),
      RemoteInput.getResultsFromIntent(intent)?.getCharSequence(REPLY)?.toString(),
      Json.parseToJsonElement(intent.getStringExtra(DATA) ?: "null"),
    )
  }

  /** The task that showed the prototype when it posted, or null for the overlay. */
  fun task(intent: Intent): Int? = intent.getIntExtra(TASK, -1).takeIf { it >= 0 }
}
