package dev.jasonpearson.automobile.playground

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.os.Build
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.Person
import androidx.core.app.RemoteInput
import androidx.core.content.pm.ShortcutInfoCompat
import androidx.core.content.pm.ShortcutManagerCompat
import androidx.core.graphics.createBitmap
import androidx.core.graphics.drawable.IconCompat
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * The notifications [NotificationsActivity] posts, and what came back from them: a plain one, and
 * conversations (`MessagingStyle` with a long-lived shortcut and a Reply action) from one person,
 * in a group with a title, and with a bubble.
 */
object NotificationFixture {
  enum class Kind(
    val id: Int,
    val shortcut: String? = null,
    /** The group's title; a one-to-one conversation has none. */
    val conversation: String? = null,
    val messages: List<Pair<String, String>>,
  ) {
    PLAIN(41, messages = listOf("Build finished" to "All checks passed")),
    MESSAGE(42, "playground_ada", messages = listOf("Ada" to "Lunch at noon?")),
    GROUP(
      43,
      "playground_lunch_club",
      "Lunch club",
      listOf("Ada" to "Where to?", "Grace" to "Booked a table"),
    ),
    BUBBLE(44, "playground_grace", messages = listOf("Grace" to "Pop this open")),
  }

  /** What the screen shows: the last post, the last text a Reply sent, the last one tapped. */
  data class State(
    val posted: String = NONE,
    val reply: String = NONE,
    val opened: String = NONE,
  )

  const val NONE = "none"
  const val EXTRA_KIND = "dev.jasonpearson.automobile.playground.NOTIFICATION"
  const val KEY_REPLY = "reply"
  private const val UPDATES = "playground_updates"
  private const val MESSAGES = "playground_messages"
  private const val AVATAR_PX = 192

  private val mutableState = MutableStateFlow(State())
  val state: StateFlow<State> = mutableState.asStateFlow()

  /** Posts [kind], with [reply] after its messages once it was answered. */
  @SuppressLint("MissingPermission") // Checked by areNotificationsEnabled.
  fun post(context: Context, kind: Kind, reply: String? = null) {
    val manager = NotificationManagerCompat.from(context)
    if (!manager.areNotificationsEnabled()) {
      mutableState.update { it.copy(posted = "not allowed") }
      return
    }
    for ((id, name) in listOf(UPDATES to "Updates", MESSAGES to "Messages")) {
      manager.createNotificationChannel(
        NotificationChannelCompat.Builder(id, NotificationManagerCompat.IMPORTANCE_DEFAULT)
          .setName(name)
          .build(),
      )
    }
    manager.notify(
      kind.id,
      if (kind.shortcut == null) plain(context, kind) else conversation(context, kind, reply),
    )
    mutableState.update { it.copy(posted = kind.name.lowercase()) }
  }

  fun replied(context: Context, kind: Kind, text: String) {
    mutableState.update { it.copy(reply = text) }
    // Posted again with the answer in it, as a messaging app does: the row's spinner waits for that.
    post(context, kind, text)
  }

  fun opened(kind: Kind) = mutableState.update { it.copy(opened = kind.name.lowercase()) }

  /** Takes back what this screen posted and forgets what came of it. */
  fun clear(context: Context) {
    val manager = NotificationManagerCompat.from(context)
    Kind.entries.forEach { manager.cancel(it.id) }
    ShortcutManagerCompat.removeLongLivedShortcuts(context, Kind.entries.mapNotNull { it.shortcut })
    mutableState.value = State()
  }

  fun kind(intent: Intent?): Kind? =
    intent?.getStringExtra(EXTRA_KIND)?.let { name -> Kind.entries.find { it.name == name } }

  private fun plain(context: Context, kind: Kind) =
    NotificationCompat.Builder(context, UPDATES)
      .setSmallIcon(R.drawable.ic_launcher_monochrome)
      .setContentTitle(kind.messages.last().first)
      .setContentText(kind.messages.last().second)
      .setContentIntent(open(context, kind))
      .setAutoCancel(true)
      .build()

  private fun conversation(context: Context, kind: Kind, reply: String?) =
    NotificationCompat.Builder(context, MESSAGES)
      .setSmallIcon(R.drawable.ic_launcher_monochrome)
      .setCategory(NotificationCompat.CATEGORY_MESSAGE)
      .setStyle(style(kind, reply))
      .setShortcutInfo(publishShortcut(context, kind))
      .setContentIntent(open(context, kind))
      .setAutoCancel(true)
      .setOnlyAlertOnce(true)
      .addAction(replyAction(context, kind))
      .apply { if (kind == Kind.BUBBLE) setBubbleMetadata(bubble(context, kind)) }
      .build()

  private fun style(kind: Kind, reply: String?): NotificationCompat.MessagingStyle {
    val now = System.currentTimeMillis()
    val style = NotificationCompat.MessagingStyle(Person.Builder().setName("You").build())
    kind.messages.forEachIndexed { i, (sender, text) ->
      style.addMessage(text, now - (kind.messages.size - i) * 1_000L, person(sender))
    }
    if (reply != null) style.addMessage(reply, now, null as Person?)
    return style
      .setConversationTitle(kind.conversation)
      .setGroupConversation(kind.conversation != null)
  }

  /** What puts a notification among the conversations: a shortcut that outlives its launcher entry. */
  private fun publishShortcut(context: Context, kind: Kind): ShortcutInfoCompat {
    val name = kind.conversation ?: kind.messages.last().first
    val shortcut =
      ShortcutInfoCompat.Builder(context, checkNotNull(kind.shortcut))
        .setShortLabel(name)
        .setLongLived(true)
        .setIcon(avatar(name))
        .setPerson(person(kind.messages.last().first))
        .setIntent(screen(context, NotificationsActivity::class.java, kind))
        .build()
    ShortcutManagerCompat.pushDynamicShortcut(context, shortcut)
    return shortcut
  }

  private fun replyAction(context: Context, kind: Kind): NotificationCompat.Action {
    val intent =
      Intent(context, NotificationReplyReceiver::class.java).putExtra(EXTRA_KIND, kind.name)
    val pending = PendingIntent.getBroadcast(context, kind.id, intent, mutable())
    return NotificationCompat.Action.Builder(null, "Reply", pending)
      .addRemoteInput(RemoteInput.Builder(KEY_REPLY).setLabel("Message").build())
      .setSemanticAction(NotificationCompat.Action.SEMANTIC_ACTION_REPLY)
      .setAllowGeneratedReplies(false)
      .build()
  }

  private fun bubble(context: Context, kind: Kind): NotificationCompat.BubbleMetadata {
    val intent = screen(context, NotificationBubbleActivity::class.java, kind)
    val pending = PendingIntent.getActivity(context, kind.id, intent, mutable())
    return NotificationCompat.BubbleMetadata.Builder(pending, avatar(kind.messages.last().first))
      .setDesiredHeight(480)
      .build()
  }

  private fun open(context: Context, kind: Kind): PendingIntent =
    PendingIntent.getActivity(
      context,
      kind.id,
      screen(context, NotificationsActivity::class.java, kind),
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )

  private fun screen(context: Context, activity: Class<*>, kind: Kind): Intent =
    Intent(context, activity)
      .setAction(Intent.ACTION_VIEW)
      .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
      .putExtra(EXTRA_KIND, kind.name)

  /** The system fills in a reply's text and a bubble's display, so theirs can't be immutable. */
  private fun mutable(): Int =
    PendingIntent.FLAG_UPDATE_CURRENT or
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0

  private fun person(name: String): Person =
    Person.Builder().setName(name).setKey(name).setIcon(avatar(name)).build()

  /** The first letter of [name] on a color of its own. */
  private fun avatar(name: String): IconCompat {
    val bitmap: Bitmap = createBitmap(AVATAR_PX, AVATAR_PX)
    val canvas = Canvas(bitmap)
    canvas.drawColor(Color.HSVToColor(floatArrayOf((name.first().code * 47 % 360).toFloat(), 0.7f, 0.6f)))
    val paint =
      Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        textAlign = Paint.Align.CENTER
        textSize = AVATAR_PX * 0.45f
      }
    val baseline = AVATAR_PX / 2f - (paint.ascent() + paint.descent()) / 2f
    canvas.drawText(name.take(1), AVATAR_PX / 2f, baseline, paint)
    return IconCompat.createWithAdaptiveBitmap(bitmap)
  }
}
