package dev.jasonpearson.automobile.prototype

import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePerRuntimeModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePlatformModeSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeSpecAwareModule
import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import dev.jasonpearson.automobile.protocol.PrototypeFakeMediaEngine
import dev.jasonpearson.automobile.protocol.PrototypePlatformReport
import dev.jasonpearson.automobile.protocol.PrototypeQueue
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * The `media` module debug builds carry (#14257), absent from release artifacts. Players run on the
 * deterministic [PrototypeFakeMediaEngine], so a host can drive `media.*` calls and `prototype
 * simulate` media events before a real player exists. Nothing decodes: every player loads paused at
 * 0 with a fixed [FAKE_DURATION_MS] length (a queue's items their own `durationMs`), and time moves
 * only through a simulated event's `advanceMs`.
 *
 * The registered value is a template; each runtime gets its own [Session], loaded with its spec's
 * `media.players`, so two shown prototypes never share a player.
 */
class FakeMediaPlatformModule :
  PrototypePlatformModule, PrototypePlatformModeSource, PrototypePerRuntimeModule {
  override val name = NAME
  override val capability = CAPABILITY
  override val callCapabilities = CALL_CAPABILITIES
  override val platformMode = PrototypePlatformReport.Mode.FAKE

  override fun availability() = PlatformAvailability.Ready

  override val events = emptyFlow<PlatformEvent>()
  override val state = MutableStateFlow(JsonObject(emptyMap())).asStateFlow()

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    failure(PlatformErrorCode.UNAVAILABLE, "media calls run on a prototype runtime's session")

  override fun session(scope: CoroutineScope): PrototypePlatformModule = Session()

  override fun close() = Unit

  /** One runtime's players. Engine access is serialized: calls and simulation may race. */
  class Session : PrototypePlatformModule, PrototypePlatformModeSource, PrototypeSpecAwareModule {
    override val name = NAME
    override val capability = CAPABILITY
    override val callCapabilities = CALL_CAPABILITIES
    override val platformMode = PrototypePlatformReport.Mode.FAKE
    override val supportsSimulation = true

    override fun availability() = PlatformAvailability.Ready

    private val lock = Any()
    private val engine = PrototypeFakeMediaEngine()
    /** Engine events already turned into platform events (or swallowed by a simulation). */
    private var reported = 0
    private val captions = mutableMapOf<String, String>()
    /** Each queued player's items as last given to the engine. */
    private val queues = mutableMapOf<String, List<PrototypeFakeMediaEngine.Item>>()
    private val mutableEvents = MutableSharedFlow<PlatformEvent>(extraBufferCapacity = EVENT_BUFFER)
    override val events = mutableEvents.asSharedFlow()
    private val mutableState = MutableStateFlow(JsonObject(emptyMap()))
    override val state = mutableState.asStateFlow()

    /**
     * Loads the spec's players that are new, releases the ones it no longer declares, and gives a
     * queued player the items its `/data` array has now.
     */
    override fun configure(spec: PrototypeSpec) {
      val declared = (spec.media?.get("players") as? JsonObject).orEmpty()
      synchronized(lock) {
          for (id in engine.snapshot().keys - declared.keys) {
            engine.release(id)
            captions.remove(id)
            queues.remove(id)
          }
          for ((id, player) in declared) {
            val declaration = player as? JsonObject ?: continue
            val items = declaration.text("queue")?.let { queueItems(spec, it) }
            val loaded = engine.snapshot()[id]
            when {
              loaded == null || (loaded.queue == null) != (items == null) -> {
                if (items != null) engine.loadQueue(id, items)
                else {
                  val loop = (declaration["loop"] as? JsonPrimitive)?.booleanOrNull
                  engine.load(id, FAKE_DURATION_MS, loop == true)
                }
                reported = engine.events.size
              }
              items != null && items != queues[id] -> engine.syncQueue(id, items)
            }
            if (items == null) queues.remove(id) else queues[id] = items
          }
          publish()
          drain()
        }
        .forEach { mutableEvents.tryEmit(it) }
    }

    /**
     * The items at [pointer] (`/data/...`); one without a `durationMs` lasts [FAKE_DURATION_MS].
     */
    private fun queueItems(
      spec: PrototypeSpec,
      pointer: String,
    ): List<PrototypeFakeMediaEngine.Item> {
      val items = PrototypeDataPointer.resolve(spec.data, pointer.removePrefix("/data"))
      return (items as? JsonArray).orEmpty().mapNotNull { item ->
        val fields = item as? JsonObject ?: return@mapNotNull null
        val duration = (fields["durationMs"] as? JsonPrimitive)?.longOrNull ?: FAKE_DURATION_MS
        fields.text("id")?.let { PrototypeFakeMediaEngine.Item(it, duration) }
      }
    }

    override suspend fun call(call: PlatformCall): PlatformCallResult {
      val player = call.args.text("player") ?: return invalid("media calls require player")
      val (result, emitted) = synchronized(lock) { apply(call.call, player, call.args) to drain() }
      emitted.forEach { mutableEvents.tryEmit(it) }
      return result
    }

    /**
     * `prototype simulate` of `media.statusChanged | ended | error {player, status?, code?,
     * advanceMs?}`; a `media.statusChanged` with `advanceMs` and no `status` only moves the clock.
     * The runtime delivers the simulated event itself, so what the engine reports for it is not
     * emitted. What it causes besides is: an item change, or a player that ends as the clock moves.
     */
    override suspend fun simulate(event: PlatformEvent): Boolean {
      val caused = synchronized(lock) { simulated(event) } ?: return false
      caused.forEach { mutableEvents.tryEmit(it) }
      return true
    }

    /** The events a simulated one caused besides itself, or null when it is refused. */
    private fun simulated(event: PlatformEvent): List<PlatformEvent>? {
      val player = event.data.text("player") ?: return null
      val request =
        PrototypeFakeMediaEngine.SimRequest(
          event = event.name,
          player = player,
          status = event.data.text("status"),
          code = event.data.text("code"),
          advanceMs = (event.data["advanceMs"] as? JsonPrimitive)?.longOrNull,
        )
      val from = reported
      if (engine.simulate(request) != null) return null
      publish()
      val byClock = engine.clockEvents - from
      return drain().filterIndexed { index, caused ->
        caused.name == "media.itemChanged" || (index < byClock && caused.name != event.name)
      }
    }

    private fun apply(call: String, player: String, args: JsonObject): PlatformCallResult {
      val state = engine.snapshot()[player] ?: return invalid("unknown_player: $player")
      val result =
        FakeMediaCalls.playback(engine, call, player, state)
          ?: FakeMediaCalls.seek(engine, call, player, state, args)
          ?: FakeMediaCalls.queue(engine, call, player, args)
          ?: FakeMediaCalls.setting(captions, call, player, args)
      publish()
      return result
    }

    /** Engine events since the last drain, as platform events. */
    private fun drain(): List<PlatformEvent> {
      val events = engine.events
      val fresh = events.drop(reported)
      reported = events.size
      return fresh.map { PlatformEvent(it.name, it.payload.toJson()) }
    }

    /** `/platform/media`: `{players: {<id>: {playing, positionMs, …}}}`. */
    private fun publish() {
      mutableState.value = buildJsonObject {
        put(
          "players",
          buildJsonObject {
            for ((id, player) in engine.snapshot()) {
              put(
                id,
                buildJsonObject {
                  put("playing", player.playing)
                  put("positionMs", player.positionMs)
                  put("durationMs", player.durationMs)
                  put("buffering", player.buffering)
                  put("status", player.status)
                  player.error?.let { put("error", it) }
                  put("captionTrack", captions[id] ?: "")
                  put("rate", player.rate)
                  player.queue?.let { queue ->
                    put("currentItemId", queue.currentItemId)
                    put("currentIndex", queue.currentIndex)
                    put("shuffle", queue.shuffle)
                    put("repeat", queue.repeat)
                    put("sleepRemainingMs", queue.sleepRemainingMs ?: 0)
                  }
                },
              )
            }
          },
        )
      }
    }

    override fun close() = Unit
  }

  companion object {
    const val NAME = "media"
    const val CAPABILITY = "prototype_platform_media_v1"
    private val CALL_CAPABILITIES = setOf("prototype_platform_media_queue_v1")

    /** Every fake player's length, so `advanceMs` can play it to its end. */
    const val FAKE_DURATION_MS = 60_000L
    private const val EVENT_BUFFER = 64

    private fun failure(code: PlatformErrorCode, message: String) =
      PlatformCallResult.Failure(PlatformError(code, message))

    private fun invalid(message: String) = failure(PlatformErrorCode.INVALID_ARGS, message)

    private fun JsonObject.text(key: String): String? =
      (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull

    private fun Map<String, Any>.toJson(): JsonObject =
      JsonObject(mapValues { (_, value) -> value.toJsonElement() })

    private fun Any.toJsonElement(): JsonElement =
      when (this) {
        is Boolean -> JsonPrimitive(this)
        is Number -> JsonPrimitive(this)
        else -> JsonPrimitive(toString())
      }
  }
}

/** The fake player's `media.*` calls, kept apart so the session stays a thin locked shell. */
private object FakeMediaCalls {
  private val SUCCESS = PlatformCallResult.Success(JsonObject(emptyMap()))

  /** `play`, `pause`, `toggle` and `stop`, or null for any other call. */
  fun playback(
    engine: PrototypeFakeMediaEngine,
    call: String,
    player: String,
    state: PrototypeFakeMediaEngine.State,
  ): PlatformCallResult? =
    when (call) {
      "media.play" -> engine.play(player)
      "media.pause" -> engine.pause(player)
      "media.toggle" -> if (state.playing) engine.pause(player) else engine.play(player)
      "media.stop" -> engine.pause(player) ?: engine.seek(player, 0)
      else -> return null
    }.toResult()

  /** `seek` and `seekBy`, or null for any other call. */
  fun seek(
    engine: PrototypeFakeMediaEngine,
    call: String,
    player: String,
    state: PrototypeFakeMediaEngine.State,
    args: JsonObject,
  ): PlatformCallResult? {
    val target =
      when (call) {
        "media.seek" -> args.long("positionMs") ?: return missing("positionMs")
        "media.seekBy" -> state.positionMs + (args.long("deltaMs") ?: return missing("deltaMs"))
        else -> return null
      }
    return engine.seek(player, target).toResult()
  }

  /** The queue's calls and `setRate`, or null for any other call. */
  fun queue(
    engine: PrototypeFakeMediaEngine,
    call: String,
    player: String,
    args: JsonObject,
  ): PlatformCallResult? {
    val op =
      when (call) {
        "media.setRate" -> {
          val rate = (args["rate"] as? JsonPrimitive)?.doubleOrNull ?: return missing("rate")
          return engine.setRate(player, rate).toResult()
        }
        "media.next" -> PrototypeQueue.Op.Next
        "media.previous" -> PrototypeQueue.Op.Previous
        "media.skipTo" -> PrototypeQueue.Op.SkipTo(args.text("itemId") ?: return missing("itemId"))
        "media.setShuffle" -> {
          val shuffle = (args["shuffle"] as? JsonPrimitive)?.booleanOrNull
          PrototypeQueue.Op.SetShuffle(shuffle ?: return missing("shuffle"))
        }
        "media.setRepeat" -> {
          val repeat = args.text("repeat")?.let(PrototypeQueue.Repeat::fromWire)
          PrototypeQueue.Op.SetRepeat(repeat ?: return missing("repeat"))
        }
        "media.setSleepTimer" -> {
          val timer = args["timer"] as? JsonObject ?: return missing("timer")
          PrototypeQueue.Op.SetSleepTimer(timer.long("ms") ?: 0, "endOfItem" in timer)
        }
        else -> return null
      }
    return engine.queue(player, op).toResult()
  }

  fun setting(
    captions: MutableMap<String, String>,
    call: String,
    player: String,
    args: JsonObject,
  ): PlatformCallResult =
    when (call) {
      "media.setCaptions" -> {
        val track = args.text("track") ?: return missing("track")
        captions[player] = track
        SUCCESS
      }
      // Accepted so specs exercise them; the fake has no volume, mute or loop output.
      "media.setVolume",
      "media.setMuted",
      "media.setLoop" -> SUCCESS
      else ->
        PlatformCallResult.Failure(
          PlatformError(PlatformErrorCode.UNSUPPORTED, "$call is not a media call here"),
        )
    }

  private fun missing(arg: String) =
    PlatformCallResult.Failure(
      PlatformError(PlatformErrorCode.INVALID_ARGS, "media calls require $arg"),
    )

  private fun PrototypeFakeMediaEngine.Failure?.toResult(): PlatformCallResult =
    this?.let {
      PlatformCallResult.Failure(PlatformError(PlatformErrorCode.INVALID_ARGS, it.code))
    } ?: SUCCESS

  private fun JsonObject.text(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull

  private fun JsonObject.long(key: String): Long? = (get(key) as? JsonPrimitive)?.longOrNull
}
