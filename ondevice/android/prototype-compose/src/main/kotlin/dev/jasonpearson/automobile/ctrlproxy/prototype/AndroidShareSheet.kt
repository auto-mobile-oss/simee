package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.app.PendingIntent
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Keeps whatever draws above other apps out of a system sheet's way while [around]'s block runs.
 * CtrlProxy's overlay needs it: it sits above every activity, the share sheet included. A prototype
 * hosted by an activity is already below the sheet.
 */
interface PrototypeSystemSheetGate {
  suspend fun <T> around(block: suspend () -> T): T
}

/** For a prototype hosted by an activity. */
object NoPrototypeSystemSheetGate : PrototypeSystemSheetGate {
  override suspend fun <T> around(block: suspend () -> T): T = block()
}

/**
 * Starts [PrototypeShareActivity] for one share; throws [ActivityNotFoundException] if it can't.
 */
internal fun interface ShareActivityStarter {
  fun start(shareId: String)
}

/**
 * The system share sheet (`Intent.createChooser`) for `share.open`, one at a time in the process.
 *
 * Android has no callback for a closed sheet, so [PrototypeShareActivity], which has no UI, starts
 * the chooser for a result and this waits for whichever comes:
 * - the chooser's `IntentSender` fires when the user picks a target, and names it;
 * - the chooser finishes, or the user leaves it (Home, another app, screen off). It finishes after
 *   a choice too and the two reports race, so a choice may still arrive for [CHOICE_GRACE_MS];
 *   after that the share is cancelled.
 *
 * What Android does not say:
 * - `shared` means a target was chosen. The target may still be backed out of without sending.
 * - The sheet's own Copy and Edit buttons name no app. From Android 15 they count as shared with no
 *   target; before that nothing is sent for them, so the share reads as cancelled.
 *
 * Files are copied under the cache directory and offered through [PrototypeShareFileProvider] with
 * a read grant. They go away at once when nothing was shared, else after [KEEP_SHARED_MS]: the
 * target reads them in its own time and never says when it is done.
 */
class AndroidShareSheet
internal constructor(
  private val gate: PrototypeSystemSheetGate,
  private val files: ShareFiles,
  private val starter: ShareActivityStarter,
  private val main: CoroutineDispatcher,
  private val io: CoroutineDispatcher,
  private val background: CoroutineScope,
) : PrototypeShareSheet {
  /** [context] is only used once a share starts: an overlay registers modules before it has one. */
  constructor(
    context: Context,
    gate: PrototypeSystemSheetGate = NoPrototypeSystemSheetGate,
  ) : this(
    gate,
    ProviderShareFiles(context),
    { context.startActivity(shareActivityIntent(context, it)) },
    Dispatchers.Main,
    Dispatchers.IO,
    CoroutineScope(SupervisorJob() + Dispatchers.IO),
  )

  override suspend fun open(content: PrototypeShareContent): PrototypeShareOutcome {
    val share = ShareInProgress(UUID.randomUUID().toString())
    if (!ShareInProgress.current.compareAndSet(null, share)) return PrototypeShareOutcome.Busy
    var outcome: PrototypeShareOutcome? = null
    try {
      share.send =
        withContext(io) { prepare(share.id, content) } ?: return PrototypeShareOutcome.Failed
      outcome = gate.around { show(share) }
      return outcome
    } finally {
      withContext(NonCancellable) { finish(share, outcome is PrototypeShareOutcome.Shared) }
    }
  }

  private fun prepare(shareId: String, content: PrototypeShareContent): Intent? =
    try {
      files.deleteOlderThan(KEEP_SHARED_MS)
      shareIntent(content, files.write(shareId, content.streams))
    } catch (@Suppress("SwallowedException") error: IOException) {
      null // The message would name a shared file.
    } catch (@Suppress("SwallowedException") error: IllegalArgumentException) {
      null // FileProvider refused a path; the same.
    }

  private suspend fun show(share: ShareInProgress): PrototypeShareOutcome {
    try {
      withContext(main) { starter.start(share.id) }
    } catch (@Suppress("SwallowedException") error: ActivityNotFoundException) {
      return PrototypeShareOutcome.Unavailable
    } catch (@Suppress("SwallowedException") error: SecurityException) {
      return PrototypeShareOutcome.Unavailable
    }
    // Android drops an activity start it doesn't allow without telling the caller.
    withTimeoutOrNull(START_TIMEOUT_MS) { share.started.receive() }
      ?: return PrototypeShareOutcome.Unavailable
    val first = share.reports.receive()
    if (first is ShareReport.Ended) return first.outcome
    return withTimeoutOrNull(CHOICE_GRACE_MS) { nextEnd(share) } ?: PrototypeShareOutcome.Cancelled
  }

  private suspend fun nextEnd(share: ShareInProgress): PrototypeShareOutcome {
    while (true) {
      val report = share.reports.receive()
      if (report is ShareReport.Ended) return report.outcome
    }
  }

  private suspend fun finish(share: ShareInProgress, shared: Boolean) {
    withContext(main) { share.end(closeSheet = !shared) }
    ShareInProgress.current.compareAndSet(share, null)
    if (shared) {
      background.launch {
        delay(KEEP_SHARED_MS)
        files.delete(share.id)
      }
    } else withContext(io) { files.delete(share.id) }
  }

  internal companion object {
    /** How long the choice may trail the sheet's own closing. */
    const val CHOICE_GRACE_MS = 1_000L

    /** How long the sheet has to come up. */
    const val START_TIMEOUT_MS = 5_000L

    /** How long a chosen target has to read the files. */
    const val KEEP_SHARED_MS = 10 * 60 * 1_000L
  }
}

/** What the activity and the receiver tell the waiting call. */
internal sealed interface ShareReport {
  /** The chooser is gone; a choice may still be on its way. */
  data object SheetClosed : ShareReport

  class Ended(val outcome: PrototypeShareOutcome) : ShareReport
}

/** The one share in the process, where the activity and the receiver find it by [id]. */
internal class ShareInProgress(val id: String) {
  @Volatile var send: Intent? = null
  val started = Channel<Unit>(Channel.CONFLATED)
  val reports = Channel<ShareReport>(Channel.UNLIMITED)

  // Main thread only.
  private var activity: Activity? = null
  private var ended = false

  /** False when the share is over, so its activity must not open a sheet. */
  fun attach(activity: Activity): Boolean {
    if (ended) return false
    this.activity = activity
    started.trySend(Unit)
    return true
  }

  fun detach(activity: Activity) {
    if (this.activity === activity) this.activity = null
  }

  /**
   * Ends the invisible activity. [closeSheet] also takes down a sheet that is still up; after a
   * choice that could close the target instead, when it runs in the same task.
   */
  fun end(closeSheet: Boolean) {
    ended = true
    activity?.let {
      if (closeSheet) it.finishActivity(PrototypeShareActivity.REQUEST)
      it.finish()
    }
    activity = null
  }

  companion object {
    val current = AtomicReference<ShareInProgress?>()

    fun find(id: String?): ShareInProgress? = current.get()?.takeIf { it.id == id }
  }
}

/** The temporary copies of what is shared. */
internal interface ShareFiles {
  /** Writes [streams] and returns the `content:` address of each. */
  @Throws(IOException::class)
  fun write(shareId: String, streams: List<PrototypeShareStream>): List<Uri>

  fun delete(shareId: String)

  /** Removes what a process that ended left behind. */
  fun deleteOlderThan(ageMs: Long)
}

internal class ProviderShareFiles(
  private val context: Context,
  private val now: () -> Long = System::currentTimeMillis,
  private val address: (File) -> Uri = {
    FileProvider.getUriForFile(context, PrototypeShareFileProvider.authority(context), it)
  },
) : ShareFiles {
  private val root
    get() = File(context.cacheDir, PrototypeShareFileProvider.DIRECTORY)

  override fun write(shareId: String, streams: List<PrototypeShareStream>): List<Uri> =
    streams.mapIndexed { index, stream ->
      // A directory each: two files may have the same name, and the target shows that name.
      val directory = File(File(root, shareId), index.toString())
      if (!directory.isDirectory && !directory.mkdirs()) throw IOException("No share directory")
      val file = File(directory, stream.name)
      file.writeBytes(stream.bytes)
      address(file)
    }

  override fun delete(shareId: String) {
    File(root, shareId).deleteRecursively()
  }

  override fun deleteOlderThan(ageMs: Long) {
    root
      .listFiles()
      .orEmpty()
      .filter { now() - it.lastModified() > ageMs }
      .forEach {
        it.deleteRecursively()
      }
  }
}

/** The `ACTION_SEND` (or `_MULTIPLE`) intent for [content], whose streams are at [uris]. */
internal fun shareIntent(content: PrototypeShareContent, uris: List<Uri>): Intent =
  Intent(if (uris.size > 1) Intent.ACTION_SEND_MULTIPLE else Intent.ACTION_SEND).apply {
    type = shareMimeType(content.streams.map { it.mimeType })
    // Android has no extra for a link: it is shared as text, as browsers do.
    listOfNotNull(content.text, content.url)
      .filter { it.isNotEmpty() }
      .takeIf { it.isNotEmpty() }
      ?.let { putExtra(Intent.EXTRA_TEXT, it.joinToString("\n")) }
    content.subject?.let {
      putExtra(Intent.EXTRA_SUBJECT, it)
      putExtra(Intent.EXTRA_TITLE, it)
    }
    if (uris.isEmpty()) return@apply
    if (uris.size == 1) putExtra(Intent.EXTRA_STREAM, uris.single())
    else putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
    // The grant covers the clip data, not the extras.
    clipData =
      ClipData(
          null,
          content.streams.map { it.mimeType }.distinct().toTypedArray(),
          ClipData.Item(uris.first()),
        )
        .apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
  }

/** The narrowest type that covers every one of [types]. */
internal fun shareMimeType(types: List<String>): String {
  val distinct = types.map { it.lowercase() }.distinct()
  if (distinct.isEmpty()) return "text/plain"
  distinct.singleOrNull()?.let {
    return it
  }
  return distinct.map { it.substringBefore('/') }.distinct().singleOrNull()?.let { "$it/*" }
    ?: "*/*"
}

/** The chooser for [send]; [PrototypeShareReceiver] hears which target the user picked. */
internal fun shareChooser(context: Context, shareId: String, send: Intent): Intent {
  val report =
    Intent(context, PrototypeShareReceiver::class.java)
      .setAction(PrototypeShareReceiver.ACTION)
      .putExtra(PrototypeShareReceiver.EXTRA_SHARE_ID, shareId)
  // The system adds the chosen component to the intent, which an immutable one would drop. The
  // receiver is named explicitly and not exported.
  val mutable = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
  val sender =
    PendingIntent.getBroadcast(context, 0, report, PendingIntent.FLAG_UPDATE_CURRENT or mutable)
      .intentSender
  return Intent.createChooser(send, null, sender)
}

internal fun shareActivityIntent(context: Context, shareId: String): Intent =
  Intent(context, PrototypeShareActivity::class.java)
    .putExtra(PrototypeShareActivity.EXTRA_SHARE_ID, shareId)
    .apply { if (context !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
