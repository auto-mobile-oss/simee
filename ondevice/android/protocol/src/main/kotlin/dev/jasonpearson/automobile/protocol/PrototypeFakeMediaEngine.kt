package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypePlatformModules.member
import dev.jasonpearson.automobile.protocol.PrototypePlatformModules.strings
import kotlin.math.ceil
import kotlin.math.floor

/**
 * The deterministic fake media engine (#14257), the twin of TypeScript's and Swift's
 * `PrototypeFakeMediaEngine`. All three replay `test/fixtures/prototype-media-sim`.
 *
 * Nothing decodes. Time is virtual: it moves only when the runtime's injected clock calls
 * [advance], so a playing player's position, end of media and looping are exact. [simulate] applies
 * a `media.*` event from `prototype simulate`. Events are reported only on status or `playing`
 * transitions, never on position ticks, and `buffering` stalls the playhead without one.
 *
 * A player with a queue plays its items by [PrototypeQueue]'s rules: an item that ends moves to the
 * next one and reports `media.itemChanged`, and only the last one ends the player. The playhead
 * moves at the player's rate; a sleep timer counts the clock itself.
 */
class PrototypeFakeMediaEngine(
  private val random: PrototypeQueue.Random = PrototypeQueue.Random { 0 },
) {
  /** One player's `/platform/media/players/<id>` state; [error] is set only in `error`. */
  data class State(
    val playing: Boolean,
    val positionMs: Long,
    val durationMs: Long,
    val buffering: Boolean,
    val status: String,
    val error: String? = null,
    val rate: Double = 1.0,
    /** Set only for a player with a queue. */
    val queue: Queue? = null,
  )

  /** A queued player's part of its state; [currentItemId] is empty when the queue is. */
  data class Queue(
    val currentItemId: String,
    val currentIndex: Int,
    val shuffle: Boolean,
    val repeat: String,
    val sleepRemainingMs: Long?,
  )

  /** One queue item; [durationMs] is `-1` when its source has no known end. */
  data class Item(val id: String, val durationMs: Long)

  data class Event(val name: String, val payload: Map<String, Any>)

  data class SimRequest(
    val event: String,
    val player: String,
    /** `media.statusChanged` only; without one, a request with [advanceMs] only moves the clock. */
    val status: String? = null,
    /** Required when the event drives the player into `error`. */
    val code: String? = null,
    /** Advance the virtual clock by this much before applying the event. */
    val advanceMs: Long? = null,
  )

  /** `null` on success. */
  enum class Failure(val code: String) {
    UNKNOWN_PLAYER("unknown_player"),
    INVALID_ARGS("invalid_args"),
    /** A queue call on a player whose spec gives it one `source`. */
    NO_QUEUE("no_queue"),
    ITEM_NOT_FOUND(PrototypeQueue.ITEM_NOT_FOUND),
  }

  private class Player(
    var state: State,
    val loop: Boolean,
    var queue: PrototypeQueue.State? = null,
    var durations: Map<String, Long> = emptyMap(),
  )

  private val players = LinkedHashMap<String, Player>()
  private val log = PrototypeMediaEventLog()

  /** How many of [events] there were once the last [simulate] had moved the clock. */
  var clockEvents = 0
    private set

  /** Every event reported so far, oldest first. */
  val events: List<Event>
    get() = log.events

  /** `/platform/media/players`: every loaded player's state, in load order. */
  fun snapshot(): Map<String, State> = players.mapValues { it.value.state }

  /** Load a player paused at 0; [durationMs] is `-1` when the source has no known end. */
  fun load(player: String, durationMs: Long, loop: Boolean = false) {
    val state = State(false, 0, durationMs, false, READY)
    players[player] = Player(state, loop)
    log.statusChanged(player, state)
  }

  /** Load a queued player paused at 0 on its first item. */
  fun loadQueue(player: String, items: List<Item>) {
    val queue = PrototypeQueue.start(items.map { it.id })
    val entry = Player(State(false, 0, 0, false, READY), loop = false, queue)
    players[player] = entry
    entry.durations = items.associate { it.id to it.durationMs }
    entry.show(queue)
    log.statusChanged(player, entry.state)
  }

  /** A data action edited the queue: keep playing the current item, or move on if it is gone. */
  fun syncQueue(player: String, items: List<Item>): Failure? {
    val entry = players[player] ?: return Failure.UNKNOWN_PLAYER
    if (entry.queue == null) return Failure.NO_QUEUE
    entry.durations = items.associate { it.id to it.durationMs }
    return queue(player, PrototypeQueue.Op.Sync(items.map { it.id }))
  }

  /** `media.next`, `previous`, `skipTo`, `setShuffle`, `setRepeat` and `setSleepTimer`. */
  fun queue(player: String, op: PrototypeQueue.Op): Failure? {
    val entry = players[player] ?: return Failure.UNKNOWN_PLAYER
    val queue = entry.queue ?: return Failure.NO_QUEUE
    val before = entry.state
    val result =
      PrototypeQueue.apply(
        queue.copy(playing = before.playing, positionMs = before.positionMs),
        op,
        random,
      )
    if (result.error != null) return Failure.ITEM_NOT_FOUND
    entry.show(result.state, itemChanged = result.itemChanged)
    val after = entry.state
    if (before.status != after.status || before.playing != after.playing) {
      log.statusChanged(player, after)
    }
    if (result.itemChanged) log.itemChanged(player, after)
    return null
  }

  /** Playback speed; the playhead moves by this much of the clock. */
  fun setRate(player: String, rate: Double): Failure? {
    if (rate.isNaN() || rate <= 0) return Failure.INVALID_ARGS
    return update(player) { it.copy(rate = rate) }
  }

  /** Mirror [queue] into the player's state; a new item starts ready, with its own length. */
  private fun Player.show(queue: PrototypeQueue.State, itemChanged: Boolean = false) {
    this.queue = queue
    val moved =
      if (itemChanged) state.copy(buffering = false, status = READY, error = null) else state
    // Restarting an item that had ended makes it playable again.
    val restarted = moved.status == ENDED && queue.positionMs < moved.positionMs
    state =
      moved.copy(
        playing = queue.playing,
        positionMs = queue.positionMs,
        durationMs = queue.currentItemId?.let { durations[it] ?: -1L } ?: 0L,
        status = if (restarted) READY else moved.status,
        queue =
          Queue(
            currentItemId = queue.currentItemId.orEmpty(),
            currentIndex = queue.currentIndex,
            shuffle = queue.shuffle,
            repeat = queue.repeat.wire,
            sleepRemainingMs = queue.sleepRemainingMs,
          ),
      )
  }

  fun play(player: String): Failure? =
    update(player) {
      when (it.status) {
        ERROR -> it
        ENDED -> it.copy(positionMs = 0, status = READY, playing = true)
        else -> it.copy(playing = true)
      }
    }

  fun pause(player: String): Failure? = update(player) { it.copy(playing = false) }

  fun seek(player: String, positionMs: Long): Failure? =
    update(player) {
      if (it.status == ERROR) return@update it
      val end = if (it.durationMs >= 0) it.durationMs else Long.MAX_VALUE
      val position = positionMs.coerceIn(0, end)
      it.copy(
        positionMs = position,
        status = if (it.status == ENDED && position < end) READY else it.status,
      )
    }

  /**
   * Move the virtual clock: playing, ready, non-buffering players advance, end or loop, and sleep
   * timers count down.
   */
  fun advance(ms: Long) {
    for ((id, player) in players) {
      if (player.queue == null) advanceSource(id, player, ms) else advanceQueue(id, player, ms)
    }
  }

  private fun advanceSource(id: String, player: Player, ms: Long) {
    val state = player.state
    if (!state.running()) return
    val position = state.positionMs + state.played(ms)
    when {
      state.durationMs < 0 || position < state.durationMs ->
        player.state = state.copy(positionMs = position)
      player.loop ->
        player.state =
          state.copy(positionMs = if (state.durationMs == 0L) 0L else position % state.durationMs)
      else -> {
        player.state = state.copy(positionMs = position)
        settle(id, error = null)
      }
    }
  }

  /**
   * Play through as many items as [ms] covers, stopping where the sleep timer runs out. At most
   * [MAX_ENDS_PER_ADVANCE] items end in one call, so a queue of very short items that repeats can't
   * hold the caller; the time left over isn't played.
   */
  private fun advanceQueue(id: String, player: Player, ms: Long) {
    var left = ms
    var ends = 0
    while (ends < MAX_ENDS_PER_ADVANCE) {
      val state = player.state
      val toEnd = if (state.running()) state.untilEnd() else null
      val step = listOfNotNull(left, toEnd, state.queue?.sleepRemainingMs).min()
      if (state.running()) {
        val position = state.positionMs + state.played(step)
        player.state = state.copy(positionMs = if (step == toEnd) state.durationMs else position)
      }
      if (step > 0) queue(id, PrototypeQueue.Op.Advance(step))
      left -= step
      // The timer wins when it runs out as the item ends: the player is paused at the end.
      if (step == toEnd && player.state.playing) {
        endItem(id, player)
        ends++
      } else if (left == 0L) return
    }
  }

  /** The current item played to its end: the queue moves on, repeats it, pauses or is over. */
  private fun endItem(id: String, player: Player) {
    val queue = player.queue ?: return
    val playing = queue.copy(playing = true)
    val stops = !PrototypeQueue.apply(playing, PrototypeQueue.Op.Ended, random).state.playing
    if (stops && queue.sleep != PrototypeQueue.Sleep.EndOfItem) settle(id, error = null)
    else queue(id, PrototypeQueue.Op.Ended)
  }

  fun simulate(request: SimRequest): Failure? {
    if (request.player !in players) return Failure.UNKNOWN_PLAYER
    if ((request.advanceMs ?: 0) < 0) return Failure.INVALID_ARGS
    if (request.movesClockOnly()) {
      advance(request.advanceMs ?: 0)
      clockEvents = events.size
      return null
    }
    val status = simStatus(request) ?: return Failure.INVALID_ARGS
    val error =
      if (status == ERROR) errorCode(request.code) ?: return Failure.INVALID_ARGS else null
    request.advanceMs?.let(::advance)
    clockEvents = events.size
    applySimStatus(request.player, status, error)
    return null
  }

  /** Drive [player] into [status]; [error] is the code when [status] is `error`. */
  private fun applySimStatus(player: String, status: String, error: String?) {
    when (status) {
      BUFFERING -> players.getValue(player).let { it.state = it.state.copy(buffering = true) }
      READY -> update(player) { it.copy(buffering = false, status = READY, error = null) }
      ENDED -> {
        val entry = players.getValue(player)
        if (entry.queue == null || entry.state.status == ENDED) settle(player, error = null)
        else {
          // The host ends the current item, playing or not.
          val state = entry.state
          val end = if (state.durationMs >= 0) state.durationMs else state.positionMs
          entry.state = state.copy(positionMs = end)
          endItem(player, entry)
        }
      }
      else -> settle(player, error)
    }
  }

  fun release(player: String): Failure? =
    if (players.remove(player) != null) null else Failure.UNKNOWN_PLAYER

  private fun update(player: String, change: (State) -> State): Failure? {
    val entry = players[player] ?: return Failure.UNKNOWN_PLAYER
    val before = entry.state
    val after = change(before)
    entry.state = after
    if (before.status != after.status || before.playing != after.playing) {
      log.statusChanged(player, after)
    }
    return null
  }

  /**
   * Stop [player] in a terminal state: `ended` when [error] is null, else `error` with that code.
   * The matching `media.ended` / `media.error` event fires only when the terminal state changes.
   */
  private fun settle(player: String, error: String?) {
    val status = if (error == null) ENDED else ERROR
    val before = players.getValue(player).state
    val unchanged = before.status == status && before.error == error
    update(player) {
      it.copy(
        playing = false,
        buffering = false,
        positionMs = if (error == null && it.durationMs >= 0) it.durationMs else it.positionMs,
        status = status,
        error = error,
      )
    }
    if (!unchanged) log.terminal(player, error)
  }

  companion object {
    /** How many queue items one [advance] can end. */
    const val MAX_ENDS_PER_ADVANCE = 64

    private fun SimRequest.movesClockOnly() =
      event == "media.statusChanged" && status == null && code == null && advanceMs != null

    private fun State.running() = playing && !buffering && status == READY

    /** How far the playhead moves in [ms] of the clock. */
    private fun State.played(ms: Long): Long = floor(ms * rate).toLong()

    /** The clock time to the end of the item, or `null` when it has none. */
    private fun State.untilEnd(): Long? =
      if (durationMs < 0) null else ceil((durationMs - positionMs).coerceAtLeast(0) / rate).toLong()

    /** The status a `media.*` event drives its player into, or `null` when the event is invalid. */
    private fun simStatus(request: SimRequest): String? =
      when (request.event) {
        "media.ended" -> ENDED
        "media.error" -> ERROR
        "media.statusChanged" -> request.status?.takeIf { it in SIM_STATUSES }
        else -> null
      }

    /** [code] when it is one of the contract's media error codes, else `null`. */
    private fun errorCode(code: String?): String? = code?.takeIf { it in ERROR_CODES }

    private const val BUFFERING = "buffering"
    private const val READY = "ready"
    private const val ENDED = "ended"
    private const val ERROR = "error"

    /** The statuses `media.statusChanged` can drive a fake player into. */
    val SIM_STATUSES: List<String> = listOf(BUFFERING, READY, ENDED, ERROR)

    /** The media module's stable error codes, from the contract's `/platform/media` state. */
    val ERROR_CODES: List<String> =
      PrototypePlatformModules.module("media")
        ?.member("state")
        ?.member("error")
        ?.member("value")
        ?.strings("values")
        .orEmpty()
  }
}

/** The engine's reported `media.*` events, built from player state and kept oldest first. */
private class PrototypeMediaEventLog {
  private val emitted = mutableListOf<PrototypeFakeMediaEngine.Event>()

  val events: List<PrototypeFakeMediaEngine.Event>
    get() = emitted.toList()

  fun statusChanged(player: String, state: PrototypeFakeMediaEngine.State) {
    emitted +=
      PrototypeFakeMediaEngine.Event(
        "media.statusChanged",
        mapOf(
          "player" to player,
          "status" to state.status,
          "playing" to state.playing,
          "positionMs" to state.positionMs,
        ),
      )
  }

  fun itemChanged(player: String, state: PrototypeFakeMediaEngine.State) {
    val queue = state.queue ?: return
    emitted +=
      PrototypeFakeMediaEngine.Event(
        "media.itemChanged",
        mapOf(
          "player" to player,
          "itemId" to queue.currentItemId,
          "index" to queue.currentIndex.toLong(),
        ),
      )
  }

  /** `media.ended` when [error] is null, else `media.error` carrying that code. */
  fun terminal(player: String, error: String?) {
    emitted +=
      if (error == null) {
        PrototypeFakeMediaEngine.Event("media.ended", mapOf("player" to player))
      } else {
        PrototypeFakeMediaEngine.Event("media.error", mapOf("player" to player, "code" to error))
      }
  }
}
