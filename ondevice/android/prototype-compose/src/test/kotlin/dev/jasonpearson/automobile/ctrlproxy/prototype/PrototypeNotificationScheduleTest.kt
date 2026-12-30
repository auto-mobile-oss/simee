package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.AlarmManager
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import java.io.File
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [33])
class PrototypeNotificationScheduleTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val notifications = context.getSystemService(NotificationManager::class.java)
  private val alarms = context.getSystemService(AlarmManager::class.java)
  private val channel = PrototypeNotificationChannel("messages", "Messages", "high")
  private var now = 10_000L
  private val schedule = PrototypeNotificationSchedule(context) { now }

  private fun request(id: String, prototype: String = "p", title: String = "Ada") =
    PrototypeNotificationRequest.of(
      prototype,
      channel,
      Json.parseToJsonElement(
          """{"id":"$id","channel":"messages","title":"$title","body":"Hi","group":"g",
          "data":"thread","delaySeconds":60,"actions":[{"id":"like","label":"Like"}]}""",
        )
        .jsonObject,
    )

  private fun tags() = notifications.activeNotifications.map { it.tag }

  /** The broadcast the system sends when the inexact alarm is due. */
  private fun broadcast(): Intent =
    shadowOf(alarms)
      .scheduledAlarms
      .mapNotNull { it.operation }
      .single()
      .let { Intent(shadowOf(it).savedIntent) }

  @Test
  fun `a scheduled notification is read back as it was written`() {
    val window = PrototypeNotificationWindow(7)
    schedule.add(request("a:b/c"), emptyMap(), window, 60_000)
    schedule.add(request("later"), emptyMap(), null, 90_000)
    schedule.add(request("a", prototype = "other"), emptyMap(), null, 1_000)

    val (first, second) = schedule.list("p")
    assertEquals(request("a:b/c"), first.request)
    assertEquals(window, first.window)
    assertEquals(70_000L, first.fireAt)
    assertEquals("later", second.request.id)
    assertNull(second.window)
  }

  @Test
  fun `the broadcast posts it once and reports it`() = runTest {
    val image = byteArrayOf(1, 2, 3)
    schedule.add(request("a", "due"), mapOf("photo" to image), null, 60_000)
    val intent = broadcast()
    PrototypeNotificationReceiver().onReceive(context, intent)

    assertEquals(listOf("proto:due:a"), tags())
    assertTrue(schedule.list("due").isEmpty())
    assertEquals(
      PrototypeNotificationResponse(
        "due",
        "a",
        PrototypeNotificationOccurrence.SCHEDULED_FIRED,
        data = JsonPrimitive("thread"),
      ),
      PrototypeNotificationHub.shared.responses("due").first(),
    )
    // The other alarm of the two, or a late one, finds nothing left.
    notifications.cancelAll()
    PrototypeNotificationReceiver().onReceive(context, intent)
    assertTrue(tags().isEmpty())
    assertTrue(File(context.noBackupFilesDir, "prototype-notifications").list().orEmpty().isEmpty())
  }

  @Test
  fun `its images come back`() {
    schedule.add(request("a"), mapOf("photo" to byteArrayOf(1, -2, 3)), null, 60_000)
    val token = schedule.list("p").single().token
    assertNull(schedule.take("p", "a", "another"))
    val images = checkNotNull(schedule.take("p", "a", token)).second
    assertEquals(listOf<Byte>(1, -2, 3), images.getValue("photo").toList())
  }

  @Test
  fun `the exact alarm posts it while the app is in use`() {
    schedule.add(request("a"), emptyMap(), null, 60_000)
    shadowOf(alarms).scheduledAlarms.firstNotNullOf { it.onAlarmListener }.onAlarm()
    assertEquals(listOf("proto:p:a"), tags())
  }

  @Test
  fun `scheduling the same id again replaces it`() {
    schedule.add(request("a", title = "Old"), emptyMap(), null, 60_000)
    val old = broadcast()
    schedule.add(request("a", title = "New"), emptyMap(), null, 90_000)
    assertEquals(listOf("New"), schedule.list("p").map { it.request.title })
    assertEquals(2, shadowOf(alarms).scheduledAlarms.size)

    PrototypeNotificationReceiver().onReceive(context, old)
    assertTrue(tags().isEmpty())
  }

  @Test
  fun `a post or a cancel with its id removes it and its alarms`() {
    val source = AndroidNotificationSource(context)
    source.schedule(request("a"), emptyMap(), 60_000)
    source.schedule(request("b"), emptyMap(), 60_000)
    assertEquals(setOf("a", "b"), source.snapshot("p").pending.map { it.id }.toSet())

    source.post(request("a"), emptyMap())
    source.cancel("p", setOf("b"))
    assertTrue(source.snapshot("p").pending.isEmpty())
    assertTrue(shadowOf(alarms).scheduledAlarms.isEmpty())
    assertEquals(listOf("a"), source.snapshot("p").posted.map { it.id })
  }

  @Test
  fun `a clock step posts what is due by then and keeps the rest`() = runTest {
    schedule.add(request("soon", "ff"), mapOf("photo" to byteArrayOf(1)), null, 60_000)
    schedule.add(request("later", "ff"), emptyMap(), null, 90_000)
    schedule.add(request("a", "another"), emptyMap(), null, 60_000)
    // A process that starts after the one that scheduled them ended reads them from the files.
    PrototypeNotificationSchedule(context) { now }.advance("ff", 60_000)

    assertEquals(listOf("proto:ff:soon"), tags())
    assertEquals(listOf("later" to 40_000L), schedule.list("ff").map { it.request.id to it.fireAt })
    assertEquals(70_000L, schedule.list("another").single().fireAt)
    assertEquals("soon", PrototypeNotificationHub.shared.responses("ff").first().notificationId)
    // Two alarms for each that is left.
    assertEquals(4, shadowOf(alarms).scheduledAlarms.size)

    schedule.advance("ff", 30_000)
    // Two of one group come with a summary.
    assertEquals(setOf("proto:ff:soon", "proto:ff:later", "proto-group:ff:g"), tags().toSet())
    assertEquals(2, shadowOf(alarms).scheduledAlarms.size)
  }

  @Test
  fun `after a restart the next start arms them again and posts what is overdue`() {
    schedule.add(request("due"), emptyMap(), null, 1_000)
    schedule.add(request("later"), emptyMap(), null, 90_000)
    // A restarted device has forgotten every alarm; the files are still there.
    shadowOf(alarms).scheduledAlarms.toList().forEach { alarm ->
      alarm.operation?.let(alarms::cancel)
      alarm.onAlarmListener?.let(alarms::cancel)
    }
    assertTrue(shadowOf(alarms).scheduledAlarms.isEmpty())
    PrototypeNotificationSchedule.forgetListeners()
    now += 5_000

    PrototypeNotificationSchedule(context) { now }.arm("p")

    assertTrue(tags().isEmpty())
    assertEquals(listOf("due", "later"), schedule.list("p").map { it.request.id })
    assertEquals(4, shadowOf(alarms).scheduledAlarms.size)
    // The overdue one's alarm is for now, the other's for when it was due.
    shadowOf(alarms).scheduledAlarms.filter { it.onAlarmListener != null }
      .minBy { it.triggerAtMs }
      .onAlarmListener!!
      .onAlarm()
    assertEquals(listOf("proto:p:due"), tags())
  }

  @Test
  fun `a file that can't be read is left out`() {
    schedule.add(request("a"), emptyMap(), null, 60_000)
    val directory = File(context.noBackupFilesDir, "prototype-notifications")
    File(directory, "broken.json").writeText("{")
    File(directory, "empty.json").writeText("{}")
    assertEquals(listOf("a"), schedule.list("p").map { it.request.id })
  }

  @Test
  fun `other broadcasts are not a schedule's`() {
    assertFalse(PrototypeNotificationSchedule.receive(context, Intent()))
  }
}
