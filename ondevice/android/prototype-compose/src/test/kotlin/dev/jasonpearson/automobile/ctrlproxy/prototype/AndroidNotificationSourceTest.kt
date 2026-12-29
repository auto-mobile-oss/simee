package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.core.app.NotificationCompat
import androidx.core.app.RemoteInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [33])
class AndroidNotificationSourceTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val manager = context.getSystemService(NotificationManager::class.java)
  private val overlay = AndroidNotificationSource(context)
  private val messages =
    PrototypeNotificationChannel("messages", "Messages", "high", "Direct messages")
  private val promos = PrototypeNotificationChannel("promos", "Offers", "min", showBadge = false)

  private fun request(id: String, group: String? = null, prototype: String = "p") =
    PrototypeNotificationRequest(prototype, id, messages, "Ada", "Hi", group = group)

  private fun posted(tag: String): Notification? =
    manager.activeNotifications.firstOrNull { it.tag == tag }?.notification

  @Test
  fun `channels carry their settings and undeclared ones go`() {
    overlay.declare("other", listOf(messages))
    overlay.declare("p", listOf(messages, promos))
    val created = manager.getNotificationChannel("proto:p:messages")
    assertEquals("Messages", created.name)
    assertEquals("Direct messages", created.description)
    assertEquals(NotificationManager.IMPORTANCE_HIGH, created.importance)
    assertFalse(manager.getNotificationChannel("proto:p:promos").canShowBadge())

    overlay.declare("p", listOf(promos))
    assertEquals(
      setOf("proto:other:messages", "proto:p:promos"),
      manager.notificationChannels.map { it.id }.toSet(),
    )
  }

  @Test
  fun `a post is listed for its own prototype only`() {
    overlay.declare("p", listOf(messages))
    overlay.post(request("a:b"), emptyMap())
    overlay.post(
      request("c").copy(badge = 4, ongoing = true, progress = PrototypeNotificationProgress(0.5)),
      emptyMap(),
    )
    overlay.post(request("x", prototype = "p:a"), emptyMap())

    val entries = overlay.snapshot("p").posted.associateBy { it.id }
    assertEquals(setOf("a:b", "c"), entries.keys)
    assertEquals("Hi", entries.getValue("a:b").body)
    assertTrue(entries.getValue("c").ongoing)
    assertEquals(4, entries.getValue("c").badge)
    assertEquals(PrototypeNotificationProgress(0.5), entries.getValue("c").progress)
    assertEquals(listOf("x"), overlay.snapshot("p:a").posted.map { it.id })

    overlay.cancel("p", setOf("a:b"))
    assertEquals(listOf("c"), overlay.snapshot("p").posted.map { it.id })
  }

  @Test
  fun `two notifications of a group get a summary that goes with the last one`() {
    overlay.post(request("a", "g"), emptyMap())
    assertNull(posted("proto-group:p:g"))
    overlay.post(request("b", "g"), emptyMap())
    val summary = checkNotNull(posted("proto-group:p:g"))
    assertTrue(summary.flags and Notification.FLAG_GROUP_SUMMARY != 0)
    assertEquals(posted("proto:p:a")?.group, summary.group)
    assertEquals(2, overlay.snapshot("p").posted.size)

    // Android removes what is left of a group with its summary, so that stays for b.
    overlay.cancel("p", setOf("a"))
    overlay.post(request("c"), emptyMap())
    assertNotNull(posted("proto-group:p:g"))
    assertNotNull(posted("proto:p:b"))
    overlay.cancel("p", setOf("b"))
    assertNull(posted("proto-group:p:g"))
  }

  @Test
  fun `styles use the platform's templates`() {
    fun template(style: PrototypeNotificationStyle): Bundle {
      overlay.post(request("s").copy(style = style), emptyMap())
      return checkNotNull(posted("proto:p:s")).extras
    }
    fun name(extras: Bundle) = extras.getString(Notification.EXTRA_TEMPLATE).orEmpty()
    assertTrue(name(template(PrototypeNotificationStyle.BigText)).endsWith("BigTextStyle"))
    val inbox = template(PrototypeNotificationStyle.Inbox(listOf("1", "2"), "+1"))
    assertTrue(name(inbox).endsWith("InboxStyle"))
    assertEquals(2, inbox.getCharSequenceArray(Notification.EXTRA_TEXT_LINES)?.size)
    val messaging =
      template(
        PrototypeNotificationStyle.Messaging(
          "Me",
          "#design",
          listOf(PrototypeNotificationMessage("Ada", "Hi", null)),
        ),
      )
    assertTrue(name(messaging).endsWith("MessagingStyle"))
    assertEquals("#design", messaging.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE))
    // The picture was never uploaded, so the notification stays plain.
    assertEquals("", name(template(PrototypeNotificationStyle.BigPicture("missing"))))
  }

  @Test
  fun `only a promoted progress asks for a live update`() {
    fun asks(progress: PrototypeNotificationProgress): Boolean {
      overlay.post(request("p").copy(progress = progress, ongoing = true), emptyMap())
      return checkNotNull(posted("proto:p:p"))
        .extras
        .getBoolean(NotificationCompat.EXTRA_REQUEST_PROMOTED_ONGOING)
    }
    assertTrue(asks(PrototypeNotificationProgress(0.5, promote = true)))
    assertFalse(asks(PrototypeNotificationProgress(0.5)))
  }

  @Test
  fun `the overlay names the prototype and answers by broadcast`() {
    overlay.post(request("a"), emptyMap())
    val notification = checkNotNull(posted("proto:p:a"))
    assertEquals("Prototype p", notification.extras.getCharSequence(Notification.EXTRA_SUB_TEXT))
    assertTrue(notification.contentIntent.isBroadcast)
    assertTrue(notification.deleteIntent.isBroadcast)
  }

  @Test
  fun `an activity's notification opens its task`() {
    val activity = Robolectric.buildActivity(Activity::class.java).setup().get()
    val source = AndroidNotificationSource(activity)
    source.post(
      request("a")
        .copy(
          actions =
            listOf(
              PrototypeNotificationAction("open", "Open"),
              PrototypeNotificationAction("like", "Like", opensApp = false),
              PrototypeNotificationAction("reply", "Reply", replyPlaceholder = "Message"),
            ),
        ),
      emptyMap(),
    )
    val notification = checkNotNull(posted("proto:p:a"))
    assertNull(notification.extras.getCharSequence(Notification.EXTRA_SUB_TEXT))
    assertTrue(notification.contentIntent.isActivity)
    assertEquals(
      listOf(true, false, false),
      notification.actions.map { it.actionIntent.isActivity },
    )
    val input = notification.actions[2].remoteInputs.single()
    assertEquals("Message", input.label)
    val opened = shadowOf(notification.contentIntent).savedIntent
    assertEquals(activity.taskId, PrototypeNotificationIntents.task(opened))
    assertEquals(
      PrototypeNotificationResponse("p", "a", PrototypeNotificationOccurrence.OPENED),
      PrototypeNotificationIntents.read(opened),
    )
    source.close()
  }

  @Test
  fun `a typed reply is read back from the intent`() {
    overlay.post(
      request("a")
        .copy(actions = listOf(PrototypeNotificationAction("r", "Reply", replyPlaceholder = ""))),
      emptyMap(),
    )
    val action = checkNotNull(posted("proto:p:a")).actions.single()
    val intent = Intent(shadowOf(action.actionIntent).savedIntent)
    RemoteInput.addResultsToIntent(
      arrayOf(RemoteInput.Builder(PrototypeNotificationIntents.REPLY).build()),
      intent,
      Bundle().apply { putCharSequence(PrototypeNotificationIntents.REPLY, "On my way") },
    )
    val response = checkNotNull(PrototypeNotificationIntents.read(intent))
    assertEquals(PrototypeNotificationOccurrence.REPLY, response.occurrence)
    assertEquals("r", response.actionId)
    assertEquals("On my way", response.reply)
    assertNull(PrototypeNotificationIntents.task(intent))
    assertNull(PrototypeNotificationIntents.read(Intent()))
  }
}
