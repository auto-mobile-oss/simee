package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeNotificationLimits
import dev.jasonpearson.automobile.protocol.PrototypeNotificationsReport
import dev.jasonpearson.automobile.protocol.PrototypePlatformCalls
import dev.jasonpearson.automobile.protocol.PrototypePlatformReport
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import java.util.UUID
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.double
import kotlinx.serialization.json.put

/**
 * `notifications` on Android (#4092): posts through the app the prototype runs in, as the iOS
 * module does. The registered instance is a template; each runtime gets its own [session], which
 * only ever sees its own prototype's notifications.
 *
 * Android has no app badge a prototype can set: launchers count the posted notifications and the
 * `badge` each carries. So `notifications.setBadge` answers `unsupported`, and `/platform`'s badge
 * is the newest posted notification's.
 */
class PrototypeNotificationsModule
internal constructor(
  private val source: PrototypeNotificationSource,
  private val scope: CoroutineScope?,
  private val clock: () -> Long,
  private val io: CoroutineDispatcher,
  private val takesPushes: Boolean = false,
) :
  PrototypePlatformModule,
  PrototypePerRuntimeModule,
  PrototypeSpecAwareModule,
  PrototypeAssetAwareModule,
  PrototypePlatformModeSource,
  PrototypePlatformReportSource {
  /** [takesPushes] is whether a host can send this app a simulated push (#4093). */
  constructor(
    source: PrototypeNotificationSource,
    takesPushes: Boolean = false,
  ) : this(source, null, { System.nanoTime() / 1_000_000L }, Dispatchers.IO, takesPushes)

  companion object {
    const val CAPABILITY = "prototype_platform_notifications_v1"
    const val SCHEDULED_CAPABILITY = "prototype_platform_notifications_scheduled_v1"
    const val PUSH_CAPABILITY = "prototype_platform_push_v1"
    private const val EVENT_BUFFER = 64
    private const val SETTLE_MS = 300L
  }

  override val name = "notifications"
  override val capability = CAPABILITY
  override val callCapabilities =
    if (takesPushes) setOf(SCHEDULED_CAPABILITY, PUSH_CAPABILITY) else setOf(SCHEDULED_CAPABILITY)
  override val supportsSimulation = true
  override val platformMode = PrototypePlatformReport.Mode.REAL

  private val eventQueue = Channel<PlatformEvent>(EVENT_BUFFER, BufferOverflow.DROP_OLDEST)
  override val events: Flow<PlatformEvent> = eventQueue.receiveAsFlow()
  private val mutableState = MutableStateFlow(JsonObject(emptyMap()))
  override val state = mutableState.asStateFlow()

  private val mutex = Mutex()
  @Volatile private var assets: PrototypeAssetSource? = null
  @Volatile private var prototypeId: String? = null
  @Volatile private var channels: Map<String, PrototypeNotificationChannel> = emptyMap()
  @Volatile private var snapshot = PrototypeNotificationSnapshot()
  private var jobs: List<Job> = emptyList()
  private val updates = mutableMapOf<String, List<Long>>()

  override fun session(scope: CoroutineScope): PrototypePlatformModule =
    PrototypeNotificationsModule(source, scope, clock, io, takesPushes)

  override fun useAssets(source: PrototypeAssetSource?) {
    assets = source
  }

  override fun configure(spec: PrototypeSpec) {
    val declared = channels(spec.notifications)
    val known = channels
    channels = declared.associateBy { it.id }
    // A prototype without the block leaves the notification service alone.
    if (declared.isEmpty() && known.isEmpty()) {
      prototypeId = spec.id
      return
    }
    source.declare(spec.id, declared)
    if (prototypeId != spec.id || jobs.isEmpty()) listen(spec.id)
    prototypeId = spec.id
    refresh()
  }

  private fun channels(block: JsonObject?): List<PrototypeNotificationChannel> =
    block?.objects("channels").orEmpty().mapNotNull {
      PrototypeNotificationChannel(
        it.text("id") ?: return@mapNotNull null,
        it.text("name") ?: return@mapNotNull null,
        it.text("importance") ?: "default",
        it.text("description"),
        it.flag("showBadge") ?: true,
      )
    }

  private fun listen(id: String) {
    jobs.forEach { it.cancel() }
    val scope = scope ?: return
    jobs =
      listOf(
        scope.launch {
          source.responses(id).collect { response ->
            refresh()
            eventQueue.send(event(response))
          }
        },
        scope.launch { source.changes.collect { refresh() } },
      )
  }

  override fun availability() = PlatformAvailability.Ready

  override suspend fun call(call: PlatformCall): PlatformCallResult {
    PrototypePlatformCalls.argumentsError(call.call, call.args)?.let {
      return failure(PlatformErrorCode.INVALID_ARGS, it.message)
    }
    val id = prototypeId ?: return failure(PlatformErrorCode.UNAVAILABLE, "No prototype is shown")
    return when (call.call) {
      "notifications.post" -> mutex.withLock { post(id, call.args) }
      "notifications.schedule" -> mutex.withLock { post(id, call.args, delayMs(call.args)) }
      "notifications.cancel" -> mutex.withLock { cancel(id, call.args) }
      "notifications.setBadge" ->
        failure(
          PlatformErrorCode.UNSUPPORTED,
          "Android has no app badge to set: give a notification a badge instead",
        )
      else -> failure(PlatformErrorCode.UNSUPPORTED, "${call.call} is not available on Android")
    }
  }

  /** The contract has checked that `delaySeconds` is a whole number in range. */
  private fun delayMs(args: JsonObject): Long =
    (args.getValue("delaySeconds") as JsonPrimitive).double.toLong() * 1000

  /** The host stepped the prototype's clock (#4093). */
  internal suspend fun advance(ms: Long) = mutex.withLock {
    val id = prototypeId ?: return@withLock
    if (channels.isEmpty()) return@withLock
    withContext(io) { source.advance(id, ms) }
    settle()
  }

  /**
   * Posts the [alert] of a push no handler took (#4093), on its channel or the first declared one. A
   * tap on it reads the push's [data] as any notification's. Throws when it can't be posted.
   */
  internal suspend fun postPushed(alert: JsonObject, data: JsonElement?) = mutex.withLock {
    val id = checkNotNull(prototypeId) { "No prototype is shown" }
    val args = buildJsonObject {
      put("id", "push-${UUID.randomUUID()}")
      channels.keys.firstOrNull()?.let { put("channel", it) }
      alert.forEach { (name, value) -> put(name, value) }
      data?.let { put("data", it) }
    }
    val result = post(id, args)
    if (result is PlatformCallResult.Failure)
      error("the push's notification can't be posted: ${result.error.message}")
  }

  /** Posts now, or in [delayMs]. */
  private suspend fun post(
    prototypeId: String,
    args: JsonObject,
    delayMs: Long? = null,
  ): PlatformCallResult {
    refusal(args)?.let {
      return it
    }
    val request =
      PrototypeNotificationRequest.of(
        prototypeId,
        channels.getValue(checkNotNull(args.text("channel"))),
        args,
      )
    refresh()
    when (snapshot.permission) {
      PrototypePermissionState.GRANTED,
      PrototypePermissionState.LIMITED -> Unit
      PrototypePermissionState.UNAVAILABLE ->
        return failure(PlatformErrorCode.UNAVAILABLE, "Notifications are unavailable")
      else ->
        return failure(
          PlatformErrorCode.PERMISSION_DENIED,
          "Notification permission is required",
        )
    }
    if (request.channel.id in snapshot.blockedChannels)
      return failure(PlatformErrorCode.UNAVAILABLE, "Notification channel is blocked")
    limit(request.id)?.let {
      return it
    }
    val images =
      withContext(io) {
        request.images.mapNotNull { id -> assets?.read(id)?.let { id to it } }.toMap()
      }
    if (delayMs == null) source.post(request, images) else source.schedule(request, images, delayMs)
    settle()
    return PlatformCallResult.Success(JsonObject(emptyMap()))
  }

  /** What the contract leaves to the runtime once every binding has a value. */
  private fun refusal(args: JsonObject): PlatformCallResult? {
    if (args.text("channel") !in channels)
      return failure(PlatformErrorCode.INVALID_ARGS, "Undeclared notification channel")
    if (args.toString().encodeToByteArray().size > PrototypeNotificationLimits.maxBytes)
      return failure(
        PlatformErrorCode.INVALID_ARGS,
        "Resolved notification exceeds the size limit",
      )
    val actions = args.objects("actions").map { it.text("id") }
    if (actions.distinct().size != actions.size)
      return failure(PlatformErrorCode.INVALID_ARGS, "Duplicate notification action id")
    return null
  }

  private fun limit(id: String): PlatformCallResult? {
    // A scheduled one keeps its place, since it may come while the prototype is closed.
    val active = (snapshot.posted.map { it.id } + snapshot.pending.map { it.id }).toSet()
    if (id !in active && active.size >= PrototypeNotificationLimits.maxActive)
      return failure(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "Notification limit reached")
    val now = clock()
    updates.entries.removeAll { (_, times) -> times.all { now - it >= 1000 } }
    val recent = updates[id].orEmpty().filter { now - it < 1000 }
    if (recent.size >= PrototypeNotificationLimits.maxUpdatesPerSecond)
      return failure(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "Notification update limit reached")
    updates[id] = recent + now
    return null
  }

  private fun cancel(prototypeId: String, args: JsonObject): PlatformCallResult {
    if (listOf("id", "group", "all").count { it in args } != 1)
      return failure(
        PlatformErrorCode.INVALID_ARGS,
        "Choose exactly one notification id, group or all",
      )
    refresh()
    val id = args.text("id")
    val group = args.text("group")
    val ids =
      (snapshot.posted.map { it.id to it.group } + snapshot.pending.map { it.id to it.group })
        .filter { (id == null || it.first == id) && (group == null || it.second == group) }
        .map { it.first }
        .toSet()
    if (ids.isNotEmpty()) source.cancel(prototypeId, ids)
    settle(gone = ids)
    return PlatformCallResult.Success(JsonObject(emptyMap()))
  }

  /** The report `inspect` shows as `modules.notifications.report` (#14277). */
  override val platformReport: JsonObject?
    get() {
      if (channels.isEmpty()) return null
      refresh()
      val current = snapshot
      return PrototypeNotificationsReport.of(
        buildJsonObject {
          put("permission", current.permission.wire)
          put("badge", badge(current))
          put(
            "channels",
            JsonArray(
              channels.values.map {
                buildJsonObject {
                  put("id", it.id)
                  put("importance", it.importance)
                  put("blocked", it.id in current.blockedChannels)
                }
              },
            ),
          )
          put("posted", JsonArray(current.posted.map(::reported)))
          put(
            "pending",
            JsonArray(
              current.pending.map {
                buildJsonObject {
                  put("tag", PrototypeNotificationsReport.TAG_PREFIX + it.id)
                  put("fireAt", it.fireAt)
                }
              },
            ),
          )
        },
      )
    }

  private fun reported(entry: PrototypeNotificationEntry) = buildJsonObject {
    put("tag", PrototypeNotificationsReport.TAG_PREFIX + entry.id)
    put("channel", entry.channel)
    put("title", entry.title)
    entry.body?.let { put("body", it) }
    entry.group?.let { put("group", it) }
    put("ongoing", entry.ongoing)
    entry.progress?.let { progress ->
      put(
        "progress",
        buildJsonObject {
          if (progress.fraction == null) put("indeterminate", true)
          else put("value", progress.fraction)
        },
      )
    }
    if (entry.promoted) put("promoted", true)
    put("actions", JsonArray(entry.actions.map(::JsonPrimitive)))
    put("postedAt", entry.postedAt)
  }

  private fun badge(current: PrototypeNotificationSnapshot): Int =
    current.posted.filter { it.badge != null }.maxByOrNull { it.postedAt }?.badge ?: 0

  /** The system lists a post or a cancel a moment after it accepts it, so look again shortly. */
  private fun settle(gone: Set<String> = emptySet()) {
    refresh(gone)
    scope?.launch {
      delay(SETTLE_MS)
      refresh()
    }
  }

  private fun refresh(gone: Set<String> = emptySet()) {
    val id = prototypeId ?: return
    val listed = source.snapshot(id)
    val current = listed.copy(posted = listed.posted.filter { it.id !in gone })
    snapshot = current
    mutableState.value = buildJsonObject {
      put("authorization", current.permission.wire)
      put("badge", badge(current))
      put("active", current.posted.size.coerceAtMost(PrototypeNotificationLimits.maxActive))
      put("pending", current.pending.size)
      put(
        "channels",
        JsonObject(
          channels.keys.associateWith {
            buildJsonObject { put("blocked", it in current.blockedChannels) }
          },
        ),
      )
    }
  }

  /**
   * A tap, an action, a reply, a dismissal or a due time that didn't happen (#4049). Only the event is delivered:
   * a posted notification stays in the shade.
   */
  override suspend fun simulate(event: PlatformEvent): Boolean {
    val occurrence =
      PrototypeNotificationOccurrence.entries.firstOrNull { it.event == event.name } ?: return false
    require(event.data.text("notificationId") != null) {
      "invalid_args: ${event.name} needs notificationId, the notification's id"
    }
    val wanted =
      when (occurrence) {
        PrototypeNotificationOccurrence.ACTION -> listOf("actionId")
        PrototypeNotificationOccurrence.REPLY -> listOf("actionId", "reply")
        else -> emptyList()
      }
    val missing = wanted.filter { event.data.text(it) == null }
    require(missing.isEmpty()) { "invalid_args: ${event.name} needs ${missing.joinToString()}" }
    val unknown = event.data.keys - wanted - setOf("notificationId", "data")
    require(unknown.isEmpty()) { "invalid_args: ${event.name} has no ${unknown.joinToString()}" }
    return true
  }

  private fun event(response: PrototypeNotificationResponse) =
    PlatformEvent(
      response.occurrence.event,
      buildJsonObject {
        put("notificationId", response.notificationId)
        put("data", response.data)
        response.actionId?.let { put("actionId", it) }
        response.reply?.let {
          put("reply", truncateUtf8(it, PrototypeNotificationLimits.maxReplyBytes))
        }
      },
    )

  override fun detach() {
    jobs.forEach { it.cancel() }
    jobs = emptyList()
  }

  override fun close() {
    detach()
    source.close()
  }

  private fun failure(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))
}

/** The longest prefix of [text] that fits [limit] UTF-8 bytes without splitting a character. */
internal fun truncateUtf8(text: String, limit: Int): String {
  var bytes = 0
  var end = 0
  while (end < text.length) {
    val point = text.codePointAt(end)
    val width = Character.charCount(point)
    bytes += text.substring(end, end + width).encodeToByteArray().size
    if (bytes > limit) break
    end += width
  }
  return text.substring(0, end)
}
