package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.app.Application
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Looper
import androidx.core.content.IntentCompat
import java.io.File
import java.io.IOException
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config

@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [26, 33, 35])
class AndroidShareSheetTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val shares = File(context.cacheDir, PrototypeShareFileProvider.DIRECTORY)
  private val steps = mutableListOf<String>()
  private var activity: ActivityController<PrototypeShareActivity>? = null

  private val gate =
    object : PrototypeSystemSheetGate {
      override suspend fun <T> around(block: suspend () -> T): T {
        steps += "aside"
        try {
          return block()
        } finally {
          steps += "back"
        }
      }
    }

  @After
  fun noShareIsLeft() {
    assertNull(ShareInProgress.current.get())
  }

  /**
   * Real files at plain addresses. FileProvider keeps the first cache directory it saw for the
   * whole process, and Robolectric gives each test its own, so only one test here can use the
   * provider.
   */
  private val plainFiles = ProviderShareFiles(context, address = Uri::fromFile)

  private fun TestScope.sheet(
    files: ShareFiles = plainFiles,
    starter: ShareActivityStarter = ShareActivityStarter { id ->
      steps += "sheet"
      activity =
        Robolectric.buildActivity(
            PrototypeShareActivity::class.java,
            shareActivityIntent(context, id),
          )
          .setup()
    },
  ): AndroidShareSheet {
    val dispatcher = StandardTestDispatcher(testScheduler)
    return AndroidShareSheet(gate, files, starter, dispatcher, dispatcher, backgroundScope)
  }

  private fun TestScope.open(
    sheet: AndroidShareSheet = sheet(),
    content: PrototypeShareContent = PrototypeShareContent(text = "Hi"),
  ): Deferred<PrototypeShareOutcome> = async { sheet.open(content) }.also { runCurrent() }

  private fun chooser(): Intent =
    shadowOf(activity!!.get()).peekNextStartedActivityForResult().intent

  private fun sendIntent(): Intent =
    IntentCompat.getParcelableExtra(chooser(), Intent.EXTRA_INTENT, Intent::class.java)!!

  /** What the system does when the user picks [component]. */
  private fun choose(component: ComponentName?) {
    val report =
      Intent(context, PrototypeShareReceiver::class.java)
        .putExtra(PrototypeShareReceiver.EXTRA_SHARE_ID, ShareInProgress.current.get()!!.id)
    component?.let { report.putExtra(Intent.EXTRA_CHOSEN_COMPONENT, it) }
    PrototypeShareReceiver().onReceive(context, report)
  }

  private fun closeSheet() {
    val started = shadowOf(activity!!.get()).peekNextStartedActivityForResult()
    shadowOf(activity!!.get()).receiveResult(started.intent, Activity.RESULT_CANCELED, null)
  }

  private fun pdf(name: String = "r.pdf") =
    PrototypeShareStream(name, "application/pdf", byteArrayOf(1, 2, 3))

  private val mail = ComponentName("com.example.mail", "com.example.mail.Compose")

  @Test
  fun `the chosen target ends the share and its invisible activity`() = runTest {
    val result = open()
    assertFalse(result.isCompleted)
    assertEquals(Intent.ACTION_CHOOSER, chooser().action)
    assertEquals(Intent.ACTION_SEND, sendIntent().action)
    assertEquals("Hi", sendIntent().getStringExtra(Intent.EXTRA_TEXT))
    choose(mail)
    runCurrent()
    assertEquals(PrototypeShareOutcome.Shared("com.example.mail"), result.await())
    assertTrue(activity!!.get().isFinishing)
    assertEquals("the overlay leaves first", listOf("aside", "sheet", "back"), steps)
  }

  @Test
  fun `a sheet closed with no choice is cancelled after the grace period`() = runTest {
    val result = open()
    closeSheet()
    advanceTimeBy(AndroidShareSheet.CHOICE_GRACE_MS - 1)
    runCurrent()
    assertFalse(result.isCompleted)
    advanceTimeBy(2)
    runCurrent()
    assertEquals(PrototypeShareOutcome.Cancelled, result.await())
    assertTrue(activity!!.get().isFinishing)
  }

  @Test
  fun `a choice that trails the closing sheet still counts`() = runTest {
    val result = open()
    closeSheet()
    advanceTimeBy(100)
    choose(null)
    runCurrent()
    assertEquals(PrototypeShareOutcome.Shared(null), result.await())
  }

  @Test
  fun `leaving the sheet for another app cancels it`() = runTest {
    val result = open()
    activity!!.pause().stop()
    advanceTimeBy(AndroidShareSheet.CHOICE_GRACE_MS + 1)
    runCurrent()
    assertEquals(PrototypeShareOutcome.Cancelled, result.await())
  }

  @Test
  fun `a second share while a sheet is up is busy, from any instance`() = runTest {
    val first = open()
    val shown = activity
    assertEquals(PrototypeShareOutcome.Busy, open(sheet()).await())
    assertSame(shown, activity)
    assertFalse(first.isCompleted)
    choose(mail)
    runCurrent()
    first.await()
    val next = open()
    assertNotSame(shown, activity)
    choose(mail)
    runCurrent()
    next.await()
  }

  @Test
  fun `cancelling the call closes the sheet and deletes the files`() = runTest {
    val result = open(content = PrototypeShareContent(streams = listOf(pdf())))
    assertEquals(1, shares.list()!!.size)
    result.cancelAndJoin()
    assertTrue(activity!!.get().isFinishing)
    assertEquals(0, shares.list()!!.size)
    assertEquals("back", steps.last())
  }

  @Test
  fun `files go through the provider with a read grant and nothing else`() = runTest {
    val content = PrototypeShareContent(streams = listOf(pdf(), pdf()))
    val result = open(sheet(ProviderShareFiles(context)), content)
    val send = sendIntent()
    assertEquals(Intent.ACTION_SEND_MULTIPLE, send.action)
    assertEquals("application/pdf", send.type)
    val uris =
      IntentCompat.getParcelableArrayListExtra(send, Intent.EXTRA_STREAM, Uri::class.java)!!
    assertEquals(2, uris.toSet().size)
    for (uri in uris) {
      assertEquals("content", uri.scheme)
      assertEquals("${context.packageName}.prototype.share", uri.authority)
      assertEquals("r.pdf", uri.lastPathSegment)
      val bytes = context.contentResolver.openInputStream(uri)!!.use { it.readBytes() }
      assertArrayEquals(byteArrayOf(1, 2, 3), bytes)
    }
    assertEquals(
      uris,
      (0 until send.clipData!!.itemCount).map { send.clipData!!.getItemAt(it).uri },
    )
    val grants =
      Intent.FLAG_GRANT_READ_URI_PERMISSION or
        Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
        Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
        Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
    assertEquals(Intent.FLAG_GRANT_READ_URI_PERMISSION, send.flags and grants)
    choose(mail)
    runCurrent()
    result.await()
  }

  @Test
  fun `shared files outlive the sheet, then go`() = runTest {
    val result = open(content = PrototypeShareContent(streams = listOf(pdf())))
    choose(mail)
    runCurrent()
    result.await()
    assertEquals("the target may still be reading", 1, shares.list()!!.size)
    advanceTimeBy(AndroidShareSheet.KEEP_SHARED_MS + 1)
    runCurrent()
    assertEquals(0, shares.list()!!.size)
  }

  @Test
  fun `files an ended process left behind go with the next share`() {
    val old = File(shares, "old").apply { mkdirs() }
    ProviderShareFiles(context, { old.lastModified() + 5 }).deleteOlderThan(10)
    assertTrue(old.exists())
    ProviderShareFiles(context, { old.lastModified() + 50 }).deleteOlderThan(10)
    assertFalse(old.exists())
  }

  @Test
  fun `a sheet that cannot start or never comes up is unavailable`() = runTest {
    val missing = sheet { throw ActivityNotFoundException("no") }
    assertEquals(PrototypeShareOutcome.Unavailable, open(missing).await())
    // The system drops a start it does not allow without saying so.
    val dropped = open(sheet {})
    advanceTimeBy(AndroidShareSheet.START_TIMEOUT_MS + 1)
    runCurrent()
    assertEquals(PrototypeShareOutcome.Unavailable, dropped.await())
  }

  @Test
  fun `files that cannot be written fail before the overlay moves`() = runTest {
    val broken =
      object : ShareFiles {
        override fun write(shareId: String, streams: List<PrototypeShareStream>): List<Uri> =
          throw IOException("full")

        override fun delete(shareId: String) = Unit

        override fun deleteOlderThan(ageMs: Long) = Unit
      }
    assertEquals(PrototypeShareOutcome.Failed, open(sheet(broken)).await())
    assertTrue(steps.isEmpty())
  }

  @Test
  fun `an activity whose share is over closes without a sheet`() {
    val late =
      Robolectric.buildActivity(
          PrototypeShareActivity::class.java,
          shareActivityIntent(context, "gone"),
        )
        .create()
        .get()
    assertTrue(late.isFinishing)
    assertNull(shadowOf(late).peekNextStartedActivityForResult())
  }

  @Test
  fun `the chooser reports to a receiver of this app that others cannot name`() {
    val chooser = shareChooser(context, "id", Intent(Intent.ACTION_SEND))
    val sender =
      listOf(
          Intent.EXTRA_CHOSEN_COMPONENT_INTENT_SENDER,
          "android.intent.extra.CHOOSER_RESULT_INTENT_SENDER",
        )
        .firstNotNullOf {
          IntentCompat.getParcelableExtra(
            chooser,
            it,
            android.content.IntentSender::class.java,
          )
        }
    sender.sendIntent(context, 0, null, null, null)
    shadowOf(Looper.getMainLooper()).idle()
    val sent = shadowOf(context as Application).broadcastIntents.single()
    // Robolectric doesn't know a sender's creator, so what it sends is checked instead.
    assertEquals(ComponentName(context, PrototypeShareReceiver::class.java), sent.component)
    assertEquals("id", sent.getStringExtra(PrototypeShareReceiver.EXTRA_SHARE_ID))
    val info =
      context.packageManager.getReceiverInfo(
        ComponentName(context, PrototypeShareReceiver::class.java),
        0,
      )
    assertFalse(info.exported)
  }

  @Test
  fun `an activity host keeps the sheet in its own task and the overlay starts one`() {
    val host = Robolectric.buildActivity(Activity::class.java).get()
    assertEquals(0, shareActivityIntent(host, "a").flags and Intent.FLAG_ACTIVITY_NEW_TASK)
    assertNotEquals(0, shareActivityIntent(context, "a").flags and Intent.FLAG_ACTIVITY_NEW_TASK)
  }

  @Test
  fun `the intent carries text, link and subject and the narrowest type`() {
    val send =
      shareIntent(
        PrototypeShareContent("Hi", "https://example.com/", "Look", emptyList()),
        emptyList(),
      )
    assertEquals("Hi\nhttps://example.com/", send.getStringExtra(Intent.EXTRA_TEXT))
    assertEquals("Look", send.getStringExtra(Intent.EXTRA_SUBJECT))
    assertEquals("text/plain", send.type)
    assertNull(send.clipData)
    assertEquals(0, send.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION)
    assertEquals("image/png", shareMimeType(listOf("image/png", "image/PNG")))
    assertEquals("image/*", shareMimeType(listOf("image/png", "image/jpeg")))
    assertEquals("*/*", shareMimeType(listOf("image/png", "text/x-vcard")))
  }
}
