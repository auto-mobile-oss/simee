package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.AtomicFile
import android.util.Base64
import android.util.Log
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * The app window a notification belongs to: a tap brings its task back. The overlay has none.
 */
internal data class PrototypeNotificationWindow(val taskId: Int)

/** One scheduled notification as it is kept until it is due. */
internal data class PrototypeScheduledNotification(
  val request: PrototypeNotificationRequest,
  val window: PrototypeNotificationWindow?,
  /** Milliseconds since the epoch. */
  val fireAt: Long,
  /** Tells this schedule's alarms from those of an earlier one with the same id. */
  val token: String,
)

/**
 * `notifications.schedule` (#4092). A scheduled notification waits in a file, because Android may
 * end the app's process before it is due, and two alarms wake it:
 * - an exact one with a listener, which needs no permission but only lives while the app is in use;
 * - an inexact one with a broadcast, which starts the app again. Android may deliver it late, by up
 *   to three quarters of the delay and at most an hour.
 *
 * Whichever comes first posts it. Android forgets alarms when the device restarts or the app is
 * stopped by force; [arm] sets them again when the prototype is next shown.
 */
internal class PrototypeNotificationSchedule(
  private val context: Context,
  private val now: () -> Long = System::currentTimeMillis,
) {
  private val directory by lazy { File(context.noBackupFilesDir, "prototype-notifications") }
  private val alarms by lazy { context.getSystemService(AlarmManager::class.java) }

  fun list(prototypeId: String): List<PrototypeScheduledNotification> =
    synchronized(lock) {
      directory
        .listFiles { file -> file.name.endsWith(REQUEST) }
        .orEmpty()
        .mapNotNull { read(it) }
        .filter { it.request.prototypeId == prototypeId }
        .sortedBy { it.fireAt }
    }

  fun add(
    request: PrototypeNotificationRequest,
    images: Map<String, ByteArray>,
    window: PrototypeNotificationWindow?,
    delayMs: Long,
  ) {
    val scheduled =
      PrototypeScheduledNotification(
        request,
        window,
        now() + delayMs,
        UUID.randomUUID().toString(),
      )
    synchronized(lock) {
      remove(request.prototypeId, request.id)
      directory.mkdirs()
      val key = key(request.prototypeId, request.id)
      if (images.isNotEmpty()) {
        val encoded = images.mapValues { (_, bytes) ->
          JsonPrimitive(Base64.encodeToString(bytes, Base64.NO_WRAP))
        }
        write(File(directory, key + IMAGES), JsonObject(encoded))
      }
      write(File(directory, key + REQUEST), PrototypeScheduledNotificationJson.write(scheduled))
      arm(scheduled)
    }
  }

  /** Forgets one scheduled notification, if there is one. */
  fun remove(prototypeId: String, id: String) {
    synchronized(lock) {
      val key = key(prototypeId, id)
      val file = File(directory, key + REQUEST)
      if (!file.exists()) return
      AtomicFile(file).delete()
      AtomicFile(File(directory, key + IMAGES)).delete()
      listeners.remove(key)?.let { alarms.cancel(it.second) }
      alarms.cancel(broadcast(prototypeId, id, token = ""))
    }
  }

  /** Sets the alarms that this process hasn't set yet; what is overdue comes at once. */
  fun arm(prototypeId: String) {
    synchronized(lock) {
      list(prototypeId)
        .filter { listeners[key(prototypeId, it.request.id)]?.first != it.token }
        .forEach(::arm)
    }
  }

  /** Brings what [prototypeId] scheduled closer by [ms] and posts what is due by then, in order. */
  fun advance(prototypeId: String, ms: Long) {
    val (due, later) =
      synchronized(lock) {
        val (due, later) =
          list(prototypeId).map { it.copy(fireAt = it.fireAt - ms) }.partition { it.fireAt <= now() }
        later.forEach {
          val file = File(directory, key(prototypeId, it.request.id) + REQUEST)
          write(file, PrototypeScheduledNotificationJson.write(it))
          arm(it)
        }
        due to later
      }
    due.forEach { fire(context, prototypeId, it.request.id, it.token) }
    if (later.isNotEmpty()) PrototypeNotificationHub.shared.changed()
  }

  private fun arm(scheduled: PrototypeScheduledNotification) {
    val (prototypeId, id) = scheduled.request
    val at = SystemClock.elapsedRealtime() + (scheduled.fireAt - now()).coerceAtLeast(0)
    alarms.setAndAllowWhileIdle(
      AlarmManager.ELAPSED_REALTIME_WAKEUP,
      at,
      broadcast(prototypeId, id, scheduled.token),
    )
    val key = key(prototypeId, id)
    val app = context.applicationContext ?: context
    val listener = AlarmManager.OnAlarmListener { fire(app, prototypeId, id, scheduled.token) }
    listeners.put(key, scheduled.token to listener)?.let { alarms.cancel(it.second) }
    alarms.setExact(
      AlarmManager.ELAPSED_REALTIME_WAKEUP,
      at,
      "prototype notification",
      listener,
      Handler(Looper.getMainLooper()),
    )
  }

  /** Takes the notification [token] scheduled, with its images, so that only one alarm posts it. */
  fun take(
    prototypeId: String,
    id: String,
    token: String,
  ): Pair<PrototypeScheduledNotification, Map<String, ByteArray>>? =
    synchronized(lock) {
      val key = key(prototypeId, id)
      val scheduled = read(File(directory, key + REQUEST))?.takeIf { it.token == token }
      if (scheduled == null) return null
      val images =
        (json(File(directory, key + IMAGES)) as? JsonObject).orEmpty().mapValues { (_, bytes) ->
          Base64.decode((bytes as JsonPrimitive).content, Base64.NO_WRAP)
        }
      remove(prototypeId, id)
      scheduled to images
    }

  private fun broadcast(prototypeId: String, id: String, token: String): PendingIntent =
    PendingIntent.getBroadcast(
      context,
      0,
      Intent(context, PrototypeNotificationReceiver::class.java)
        .setData(
          Uri.Builder().scheme(SCHEME).authority(DUE).appendPath(prototypeId).appendPath(id).build(),
        )
        .putExtra(TOKEN, token),
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )

  private fun read(file: File): PrototypeScheduledNotification? =
    (json(file) as? JsonObject)?.let(PrototypeScheduledNotificationJson::read)

  private fun json(file: File): JsonElement? =
    try {
      if (file.exists()) Json.parseToJsonElement(AtomicFile(file).readFully().decodeToString())
      else null
    } catch (error: IOException) {
      unreadable(file, error)
    } catch (error: SerializationException) {
      unreadable(file, error)
    }

  private fun unreadable(file: File, error: Exception): JsonElement? {
    Log.w(TAG, "Can't read the scheduled notification ${file.name}", error)
    return null
  }

  private fun write(file: File, value: JsonObject) {
    val atomic = AtomicFile(file)
    val stream = atomic.startWrite()
    try {
      stream.write(value.toString().encodeToByteArray())
      atomic.finishWrite(stream)
    } catch (error: IOException) {
      atomic.failWrite(stream)
      throw error
    }
  }

  companion object {
    private const val TAG = "PrototypeNotifications"
    private const val SCHEME = "automobile-notification"
    private const val DUE = "due"
    private const val TOKEN = "automobile.prototype.token"
    private const val REQUEST = ".json"
    private const val IMAGES = ".images"
    private val lock = Any()
    /** The exact alarms this process set, by the notification's key. */
    private val listeners = ConcurrentHashMap<String, Pair<String, AlarmManager.OnAlarmListener>>()

    /** A file name for any prototype and notification id. */
    private fun key(prototypeId: String, id: String): String =
      MessageDigest.getInstance("SHA-256")
        .digest(PrototypeNotificationTags.of(prototypeId, id).encodeToByteArray())
        .joinToString("") { "%02x".format(it) }

    /** Leaves this process as a new one is, with no alarm of its own: for a test of a restart. */
    internal fun forgetListeners() = listeners.clear()

    /** Whether [intent] is a schedule's alarm; posts what is due if so. */
    fun receive(context: Context, intent: Intent): Boolean {
      val token = intent.getStringExtra(TOKEN) ?: return false
      val path = intent.data?.pathSegments.orEmpty()
      if (path.size == 2) fire(context.applicationContext ?: context, path[0], path[1], token)
      return true
    }

    private fun fire(context: Context, prototypeId: String, id: String, token: String) {
      val (scheduled, images) =
        PrototypeNotificationSchedule(context).take(prototypeId, id, token) ?: return
      AndroidNotificationSource(context, PrototypeNotificationHub.shared) { scheduled.window }
        .post(scheduled.request, images)
      PrototypeNotificationHub.shared.deliver(
        PrototypeNotificationResponse(
          prototypeId,
          id,
          PrototypeNotificationOccurrence.SCHEDULED_FIRED,
          data = scheduled.request.data,
        ),
      )
      PrototypeNotificationHub.shared.changed()
    }
  }
}

/** The file format: the call's resolved arguments, with what they don't say beside them. */
internal object PrototypeScheduledNotificationJson {
  fun write(scheduled: PrototypeScheduledNotification): JsonObject = buildJsonObject {
    val request = scheduled.request
    put("prototype", request.prototypeId)
    put("args", request.args)
    put(
      "channel",
      buildJsonObject {
        put("id", request.channel.id)
        put("name", request.channel.name)
        put("importance", request.channel.importance)
        put("description", request.channel.description)
        put("showBadge", request.channel.showBadge)
      },
    )
    put("task", scheduled.window?.taskId)
    put("fireAt", scheduled.fireAt)
    put("token", scheduled.token)
  }

  fun read(value: JsonObject): PrototypeScheduledNotification? {
    val channel = value["channel"] as? JsonObject ?: return null
    return PrototypeScheduledNotification(
      PrototypeNotificationRequest.of(
        value.text("prototype") ?: return null,
        PrototypeNotificationChannel(
          channel.text("id") ?: return null,
          channel.text("name") ?: return null,
          channel.text("importance") ?: return null,
          channel.text("description"),
          channel.flag("showBadge") ?: true,
        ),
        value["args"] as? JsonObject ?: return null,
      ),
      (value["task"] as? JsonPrimitive)
        ?.takeIf { it != JsonNull }
        ?.intOrNull
        ?.let(::PrototypeNotificationWindow),
      (value["fireAt"] as? JsonPrimitive)?.longOrNull ?: return null,
      value.text("token") ?: return null,
    )
  }
}
