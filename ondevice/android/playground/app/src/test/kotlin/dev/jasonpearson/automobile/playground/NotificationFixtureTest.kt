package dev.jasonpearson.automobile.playground

import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Button
import android.widget.TextView
import androidx.core.app.NotificationCompat
import androidx.core.app.RemoteInput
import dev.jasonpearson.automobile.playground.NotificationFixture.Kind
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper.idleMainLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class NotificationFixtureTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val manager = context.getSystemService(NotificationManager::class.java)

  @After fun forget() = NotificationFixture.clear(context)

  private fun posted(kind: Kind): Notification =
    checkNotNull(shadowOf(manager).getNotification(kind.id)) { "$kind isn't posted" }

  private fun extra(kind: Kind, key: String): String? =
    posted(kind).extras.getCharSequence(key)?.toString()

  @Test
  fun aConversationIsTitledByItsSenderAndAGroupByBoth() {
    Kind.entries.forEach { NotificationFixture.post(context, it) }
    assertEquals("Build finished", extra(Kind.PLAIN, Notification.EXTRA_TITLE))
    assertEquals("Ada", extra(Kind.MESSAGE, Notification.EXTRA_TITLE))
    assertEquals("Lunch at noon?", extra(Kind.MESSAGE, Notification.EXTRA_TEXT))
    assertEquals("playground_ada", posted(Kind.MESSAGE).shortcutId)
    assertEquals("Lunch club: Grace", extra(Kind.GROUP, Notification.EXTRA_TITLE))
    assertEquals("Lunch club", extra(Kind.GROUP, Notification.EXTRA_CONVERSATION_TITLE))
    assertEquals("Booked a table", extra(Kind.GROUP, Notification.EXTRA_TEXT))
    assertNotNull(posted(Kind.BUBBLE).bubbleMetadata)
  }

  @Test
  fun aReplyIsShownAndPostedBackIntoTheConversation() {
    NotificationFixture.post(context, Kind.MESSAGE)
    val action = checkNotNull(NotificationCompat.getAction(posted(Kind.MESSAGE), 0))
    assertEquals("Reply", action.title.toString())
    val intent =
      Intent(context, NotificationReplyReceiver::class.java)
        .putExtra(NotificationFixture.EXTRA_KIND, Kind.MESSAGE.name)
    val typed = Bundle().apply { putCharSequence(NotificationFixture.KEY_REPLY, "At noon") }
    RemoteInput.addResultsToIntent(checkNotNull(action.remoteInputs), intent, typed)
    NotificationReplyReceiver().onReceive(context, intent)
    assertEquals("At noon", NotificationFixture.state.value.reply)
    assertEquals("Lunch at noon?", extra(Kind.MESSAGE, Notification.EXTRA_TEXT))
    val style =
      NotificationCompat.MessagingStyle.extractMessagingStyleFromNotification(posted(Kind.MESSAGE))
    assertEquals(listOf("Lunch at noon?", "At noon"), style?.messages?.map { it.text.toString() })
  }

  @Test
  fun theScreenPostsShowsWhatWasOpenedAndClears() {
    val link = Intent(Intent.ACTION_VIEW, Uri.parse("automobile://notifications"))
    val resolved = context.packageManager.queryIntentActivities(link.setPackage(context.packageName), 0)
    assertEquals(
      listOf(NotificationsActivity::class.java.name),
      resolved.map { it.activityInfo.name },
    )
    val controller = Robolectric.buildActivity(NotificationsActivity::class.java, link).setup()
    val activity = controller.get()
    fun shows(id: Int): String {
      idleMainLooper()
      return activity.findViewById<TextView>(id).text.toString()
    }
    assertEquals("Opened: none", shows(R.id.notifications_opened))
    activity.findViewById<Button>(R.id.notifications_post_message).performClick()
    assertEquals("Posted: message", shows(R.id.notifications_posted))
    controller.newIntent(
      Intent().putExtra(NotificationFixture.EXTRA_KIND, Kind.MESSAGE.name),
    )
    assertEquals("Opened: message", shows(R.id.notifications_opened))
    activity.findViewById<Button>(R.id.notifications_clear).performClick()
    assertEquals("Opened: none", shows(R.id.notifications_opened))
    assertTrue(shadowOf(manager).allNotifications.isEmpty())
  }
}
