package dev.jasonpearson.automobile.ctrlproxy.prototype

import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull

/** One declared channel of the spec's `notifications` block (#4092). */
data class PrototypeNotificationChannel(
  val id: String,
  val name: String,
  val importance: String,
  val description: String? = null,
  val showBadge: Boolean = true,
)

data class PrototypeNotificationAction(
  val id: String,
  val label: String,
  val opensApp: Boolean = true,
  /** A non-null placeholder, the empty string included, denotes an inline reply. */
  val replyPlaceholder: String? = null,
)

data class PrototypeNotificationMessage(val from: String?, val text: String, val image: String?)

sealed interface PrototypeNotificationStyle {
  data object BigText : PrototypeNotificationStyle

  data class BigPicture(val image: String) : PrototypeNotificationStyle

  data class Inbox(val lines: List<String>, val summary: String?) : PrototypeNotificationStyle

  data class Messaging(
    val self: String,
    val conversationTitle: String?,
    val messages: List<PrototypeNotificationMessage>,
  ) : PrototypeNotificationStyle
}

/**
 * A null [fraction] is indeterminate. [promote] asks Android 16 for a live update: a chip in the
 * status bar and a place at the top of the shade and on the lock screen.
 */
data class PrototypeNotificationProgress(val fraction: Double?, val promote: Boolean = false)

/** One `notifications.post` or `.schedule` with its arguments resolved. */
data class PrototypeNotificationRequest(
  val prototypeId: String,
  val id: String,
  val channel: PrototypeNotificationChannel,
  val title: String,
  val body: String? = null,
  val largeImage: String? = null,
  val style: PrototypeNotificationStyle? = null,
  val group: String? = null,
  val badge: Int? = null,
  val data: JsonElement = JsonNull,
  val actions: List<PrototypeNotificationAction> = emptyList(),
  val progress: PrototypeNotificationProgress? = null,
  val silent: Boolean = false,
  val ongoing: Boolean = false,
  /** The arguments this was read from; a scheduled notification is kept as these. */
  val args: JsonObject = JsonObject(emptyMap()),
) {
  /** The asset ids this notification shows. */
  val images: Set<String>
    get() = buildSet {
      largeImage?.let(::add)
      when (style) {
        is PrototypeNotificationStyle.BigPicture -> add(style.image)
        is PrototypeNotificationStyle.Messaging -> style.messages.forEach { it.image?.let(::add) }
        else -> Unit
      }
    }

  companion object {
    /** Reads arguments the contract already validated. */
    fun of(
      prototypeId: String,
      channel: PrototypeNotificationChannel,
      args: JsonObject,
    ): PrototypeNotificationRequest =
      PrototypeNotificationRequest(
        prototypeId = prototypeId,
        id = checkNotNull(args.text("id")),
        channel = channel,
        title = checkNotNull(args.text("title")),
        body = args.text("body"),
        largeImage = args.text("largeImage"),
        style = (args["style"] as? JsonObject)?.let(::style),
        group = args.text("group"),
        badge = (args["badge"] as? JsonPrimitive)?.intOrNull,
        data = args["data"] ?: JsonNull,
        actions = args.objects("actions").map(::action),
        progress =
          (args["progress"] as? JsonObject)?.let {
            PrototypeNotificationProgress(
              (it["value"] as? JsonPrimitive)?.doubleOrNull,
              it.flag("promote") == true,
            )
          },
        silent = args.flag("silent") == true,
        // Android promotes only what is ongoing.
        ongoing =
          args.flag("ongoing") == true ||
            (args["progress"] as? JsonObject)?.flag("promote") == true,
        args = args,
      )

    private fun action(entry: JsonObject) =
      PrototypeNotificationAction(
        checkNotNull(entry.text("id")),
        checkNotNull(entry.text("label")),
        entry.flag("opensApp") ?: true,
        (entry["reply"] as? JsonObject)?.let { it.text("placeholder").orEmpty() },
      )

    private fun style(style: JsonObject): PrototypeNotificationStyle? =
      when (style.text("type")) {
        "bigText" -> PrototypeNotificationStyle.BigText
        "bigPicture" -> PrototypeNotificationStyle.BigPicture(checkNotNull(style.text("image")))
        "inbox" ->
          PrototypeNotificationStyle.Inbox(
            (style["lines"] as? JsonArray).orEmpty().mapNotNull {
              (it as? JsonPrimitive)?.contentOrNull
            },
            style.text("summary"),
          )
        "messaging" ->
          PrototypeNotificationStyle.Messaging(
            checkNotNull(style.text("self")),
            style.text("conversationTitle"),
            style.objects("messages").map {
              PrototypeNotificationMessage(
                it.text("from"),
                it.text("text").orEmpty(),
                it.text("image"),
              )
            },
          )
        else -> null
      }
  }
}

/** One posted notification as the system still lists it. */
data class PrototypeNotificationEntry(
  val id: String,
  val channel: String,
  val title: String,
  val body: String? = null,
  val group: String? = null,
  val badge: Int? = null,
  val ongoing: Boolean = false,
  val progress: PrototypeNotificationProgress? = null,
  val actions: List<String> = emptyList(),
  /** Milliseconds since the epoch. */
  val postedAt: Long = 0,
  /** The system shows it as a live update. */
  val promoted: Boolean = false,
)

/** One scheduled notification that isn't due yet. */
data class PrototypeNotificationPending(
  val id: String,
  val group: String?,
  /** Milliseconds since the epoch. */
  val fireAt: Long,
)

data class PrototypeNotificationSnapshot(
  val permission: PrototypePermissionState = PrototypePermissionState.UNAVAILABLE,
  val blockedChannels: Set<String> = emptySet(),
  val posted: List<PrototypeNotificationEntry> = emptyList(),
  val pending: List<PrototypeNotificationPending> = emptyList(),
)

/** What the user did with a notification, or that a scheduled one came. */
enum class PrototypeNotificationOccurrence(val event: String) {
  OPENED("notifications.opened"),
  ACTION("notifications.action"),
  REPLY("notifications.reply"),
  DISMISSED("notifications.dismissed"),
  SCHEDULED_FIRED("notifications.scheduledFired"),
}

data class PrototypeNotificationResponse(
  val prototypeId: String,
  val notificationId: String,
  val occurrence: PrototypeNotificationOccurrence,
  val actionId: String? = null,
  val reply: String? = null,
  val data: JsonElement = JsonNull,
)

/** The system's notification service, narrowed to one prototype's notifications per call. */
interface PrototypeNotificationSource {
  /** Emits when the posted set, a channel's setting or the permission may have changed. */
  val changes: Flow<Unit>

  /** Responses for [prototypeId], those from before the collection included. */
  fun responses(prototypeId: String): Flow<PrototypeNotificationResponse>

  /** Creates [channels] and removes this prototype's channels that are no longer declared. */
  fun declare(prototypeId: String, channels: List<PrototypeNotificationChannel>)

  fun snapshot(prototypeId: String): PrototypeNotificationSnapshot

  /**
   * [images] holds the encoded bytes of the request's assets that exist. A scheduled notification
   * with the same id is forgotten.
   */
  fun post(request: PrototypeNotificationRequest, images: Map<String, ByteArray>)

  /** Posts [request] in [delayMs], also when the app's process has ended by then. */
  fun schedule(
    request: PrototypeNotificationRequest,
    images: Map<String, ByteArray>,
    delayMs: Long,
  )

  /** Brings scheduled notifications closer by [ms]; what is due by then is posted. */
  fun advance(prototypeId: String, ms: Long)

  /** Removes posted and scheduled notifications. */
  fun cancel(prototypeId: String, ids: Set<String>)

  fun close()
}

internal fun JsonObject.text(key: String): String? =
  (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

internal fun JsonObject.flag(key: String): Boolean? = (this[key] as? JsonPrimitive)?.booleanOrNull

internal fun JsonObject.objects(key: String): List<JsonObject> =
  (this[key] as? JsonArray).orEmpty().filterIsInstance<JsonObject>()
