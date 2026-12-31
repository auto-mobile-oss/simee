package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.util.Log
import android.view.TextureView
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jasonpearson.automobile.protocol.PrototypeCaptions
import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import dev.jasonpearson.automobile.protocol.PrototypeMediaPool
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.protocol.PrototypeVideoPlayerNode
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * The `media` module (#4078): players on a host's [PrototypeVideoEngine], for the spec's
 * `media.players` and for `videoPlayer` nodes with a source of their own. A host that registers it
 * advertises `prototype_platform_media_v1` and, for a video over the whole window,
 * [FULLSCREEN_CAPABILITY]; one with a [PrototypePictureInPicture] also advertises [PIP_CAPABILITY].
 * Queues are another capability, which it doesn't.
 *
 * The registered value is a template: each runtime gets its own [PrototypeMediaSession], and
 * closing the runtime releases every player of it.
 */
@InternalAutoMobilePrototypeApi
class PrototypeMediaModule(
  private val engine: PrototypeVideoEngine,
  private val files: PrototypeMediaUris = PrototypeMediaUris.None,
  private val main: CoroutineDispatcher? = null,
  private val pictureInPicture: PrototypePictureInPicture? = null,
  /** What downloads media from a URL; without it a player refuses one. */
  private val remote: PrototypeRemoteMedia? = null,
) : PrototypePlatformModule, PrototypePerRuntimeModule {
  override val name = NAME
  override val capability = CAPABILITY
  override val callCapabilities = callCapabilities(pictureInPicture)
  override val events = emptyFlow<PlatformEvent>()
  override val state = MutableStateFlow(JsonObject(emptyMap())).asStateFlow()

  override fun availability() = PlatformAvailability.Ready

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    mediaFailure(PlatformErrorCode.UNAVAILABLE, "media calls run on a prototype runtime's session")

  override fun session(scope: CoroutineScope): PrototypePlatformModule =
    PrototypeMediaSession(engine, files, main ?: Dispatchers.Main.immediate, pictureInPicture, remote)

  override fun close() = Unit

  companion object {
    const val NAME = "media"
    const val CAPABILITY = "prototype_platform_media_v1"
    const val FULLSCREEN_CAPABILITY = "prototype_platform_media_fullscreen_v1"
    const val PIP_CAPABILITY = "prototype_platform_media_pip_v1"

    internal fun callCapabilities(pictureInPicture: PrototypePictureInPicture?) =
      setOfNotNull(FULLSCREEN_CAPABILITY, PIP_CAPABILITY.takeIf { pictureInPicture != null })
  }
}

/** What a `videoPlayer` node asks of its player besides the source. */
internal data class PrototypeVideoOptions(
  val loop: Boolean? = null,
  val muted: Boolean? = null,
  val startMs: Long = 0,
  val autoplay: Autoplay = Autoplay.OFF,
  val visibleThreshold: Double = PrototypeMediaPool.DEFAULT_VISIBLE_THRESHOLD,
  val resume: Boolean = true,
) {
  enum class Autoplay {
    OFF,
    ON,
    WHEN_VISIBLE,
  }
}

/** One player as its node draws it. */
internal data class PrototypeVideoPicture(
  val status: String = PrototypeMediaSession.IDLE,
  val playing: Boolean = false,
  val positionMs: Long = 0,
  val durationMs: Long = -1,
  val aspect: Float? = null,
  /** Playback began since the player was loaded, so the poster is over. */
  val started: Boolean = false,
  val note: String? = null,
  /** The id of the caption track that is on, or empty, and its text at this position. */
  val captionTrack: String = "",
  val caption: String? = null,
)

/**
 * One `videoPlayer` node on screen. It names a declared player, or carries a source for a player
 * that lives as long as the node does.
 */
internal class PrototypeVideoSlot(
  val playerId: String,
  val source: JsonObject?,
  val options: PrototypeVideoOptions,
  /** The node's caption tracks: `{id, language, label, source}` each. */
  val captions: List<JsonObject> = emptyList(),
) {
  var picture by mutableStateOf(PrototypeVideoPicture())
    internal set

  /** The node as it is drawn now, for the full-screen layer, which draws outside of it. */
  internal var node: PrototypeVideoPlayerNode? by mutableStateOf(null)
  internal var view: TextureView? = null
  /** The full-screen layer's view while there is one; the player draws there rather than here. */
  internal var fullView: TextureView? = null
  /** Whether the layer is the whole of a picture-in-picture window, which takes no touches. */
  internal var small by mutableStateOf(false)
  internal val drawn
    get() = fullView ?: view
  internal var fraction = 0.0
  internal var top = 0f
}

/**
 * One runtime's players. Everything here runs on [main], in the order it was asked for.
 *
 * At most [PrototypeMediaPool.MAX_PROTOTYPE_ACTIVE_DECODERS] players exist in the engine at once:
 * another one takes the place of the one used longest ago, a paused one first. A player that lost
 * its place keeps its position and loads again when it is next played.
 */
@InternalAutoMobilePrototypeApi
class PrototypeMediaSession
internal constructor(
  private val engine: PrototypeVideoEngine,
  private val files: PrototypeMediaUris,
  private val main: CoroutineDispatcher,
  private val pictureInPicture: PrototypePictureInPicture? = null,
  private val remote: PrototypeRemoteMedia? = null,
) :
  PrototypePlatformModule,
  PrototypePerRuntimeModule,
  PrototypeSpecAwareModule,
  PrototypeAssetAwareModule,
  PrototypeForegroundAwareModule,
  PrototypeCastPlayback {
  override val name = PrototypeMediaModule.NAME
  override val capability = PrototypeMediaModule.CAPABILITY
  override val callCapabilities = PrototypeMediaModule.callCapabilities(pictureInPicture)
  override val supportsSimulation = true

  // Its own scope, not the runtime's: releasing the players must run after the runtime's is gone.
  private val owner = CoroutineScope(SupervisorJob() + main)
  private val entries = mutableListOf<Entry>()
  private var assets: PrototypeAssetSource? = null
  private var data: JsonElement? = null
  private var uses = 0L
  @Volatile private var closed = false
  private var configured = false
  /** Nodes on screen whose player isn't known yet: the spec comes after the first frame. */
  private val waiting = mutableListOf<PrototypeVideoSlot>()
  private var foreground = true
  private var ticker: Job? = null
  /** The feed player that visibility started; a pause by hand stands until another one starts. */
  private var feedPlaying: Entry? = null
  /** The one player over the whole window, as long as a node draws it. */
  private var full: Entry? = null
  private val mutableFullscreen = MutableStateFlow<PrototypeVideoSlot?>(null)
  /** The node whose player the content draws over everything else, in either kind of window. */
  internal val fullscreen = mutableFullscreen.asStateFlow()
  /** The player in the small window, and the one a call or a button asked it for. */
  private var small: Entry? = null
  private var wanted: Entry? = null
  internal val hasPictureInPicture
    get() = pictureInPicture?.available == true

  private val mutableEvents = MutableSharedFlow<PlatformEvent>(extraBufferCapacity = EVENT_BUFFER)
  override val events = mutableEvents.asSharedFlow()
  private val mutableState = MutableStateFlow(JsonObject(emptyMap()))
  override val state = mutableState.asStateFlow()

  init {
    pictureInPicture?.let { window ->
      owner.launch { window.active.collect(::windowChanged) }
    }
  }

  override fun availability() =
    if (closed) PlatformAvailability.Unavailable("Media module closed")
    else PlatformAvailability.Ready

  private inner class Entry(
    val id: String,
    var source: JsonObject?,
    /** The node an inline player belongs to; null for one of the spec's `media.players`. */
    val owner: PrototypeVideoSlot?,
  ) {
    /** The node that draws it now: the owner, or the last one that names a declared player. */
    var slot: PrototypeVideoSlot? = owner
    var player: PrototypeVideoPlayer? = null
    /** What its source named when it was last looked up. */
    var found: PrototypePlayableMedia? = null
    var generation = 0
    var used = 0L
    var status = IDLE
    var playing = false
    var buffering = false
    var positionMs = 0L
    var durationMs = -1L
    var aspect: Float? = null
    var error: String? = null
    var note: String? = null
    var rate = 1.0
    var volume = 1.0
    var muted = false
    var loop = false
    /** The declaration's `loop`, so a `setLoop` stands until the spec says something else. */
    var declaredLoop: Boolean? = null
    var started = false
    /** The tracks of the node that drew it last, the one that is on, and that one's cues. */
    /** On the simulated cast receiver (#4091), which takes no decoder and plays off screen too. */
    var casting = false
    var captions = emptyList<JsonObject>()
    var captionTrack = ""
    var cues = emptyList<PrototypeCaptions.Cue>()
    /** Playing when the prototype left the foreground, so it goes on when it is back. */
    var interrupted = false
    /** It had ended before this show, so loading it at its end isn't another `media.ended`. */
    var finished = false
    /** The status and `playing` last reported. */
    var reported = IDLE to false
  }

  private fun onMain(block: () -> Unit) {
    owner.launch { block() }
  }

  override fun session(scope: CoroutineScope): PrototypePlatformModule = this

  override fun useAssets(source: PrototypeAssetSource?) {
    assets = source
  }

  /**
   * `/data` changed. A player whose source is there loads again when it names another file, as when
   * a voice note was just recorded (#5704); one whose value stays keeps playing.
   */
  internal fun useData(data: JsonElement?) = onMain {
    if (closed || !configured) return@onMain
    this.data = data
    followData()
    entries.forEach(::followCaptions)
    publish()
  }

  /** Loads what [loads] picks of the players that now name another file; the rest are left idle. */
  private fun followData(loads: (Entry) -> Boolean = { true }) {
    for (entry in entries.toList()) {
      if (entry.source?.containsKey("data") != true || entry.found == null) continue
      if (resolve(entry) == entry.found) continue
      drop(entry, keepPosition = false)
      entry.reset()
      entry.positionMs = 0
      entry.durationMs = -1
      entry.aspect = null
      entry.interrupted = false
      entry.found = null
      if (!loads(entry)) continue
      if (entry.slot?.options?.autoplay == PrototypeVideoOptions.Autoplay.ON) play(entry)
      else if (held() < DECODERS) hold(entry)
    }
  }

  /** What a declared player had when another show of the same prototype replaced its session. */
  private class Carried(
    val source: JsonObject?,
    val found: PrototypePlayableMedia?,
    val positionMs: Long,
    val durationMs: Long,
    val ended: Boolean,
    val plays: Boolean,
    val rate: Double,
    val volume: Double,
    val muted: Boolean,
    val loop: Boolean,
    val declaredLoop: Boolean?,
    val captions: List<JsonObject>,
    val captionTrack: String,
  )

  private var carried = emptyMap<String, Carried>()

  /**
   * [previous] showed the same prototype and closes next: the players both declare go on from where
   * they were, as pagers keep their page. Call before [previous] closes and this one is configured.
   */
  internal fun takeOver(previous: PrototypeMediaSession) = onMain {
    if (closed || configured || previous.closed) return@onMain
    carried =
      previous.entries
        .filter { it.owner == null && it.status != ERROR }
        .associate { entry ->
          entry.read()
          entry.id to
            Carried(
              source = entry.source,
              found = entry.found,
              positionMs = entry.positionMs,
              durationMs = entry.durationMs,
              ended = entry.status == ENDED,
              plays = entry.playing || entry.interrupted,
              rate = entry.rate,
              volume = entry.volume,
              muted = entry.muted,
              loop = entry.loop,
              declaredLoop = entry.declaredLoop,
              captions = entry.captions,
              captionTrack = entry.captionTrack,
            )
        }
  }

  /**
   * An asset keeps its id when a show uploads it again, though its file has another name; what
   * `/data` names has to be the same file.
   */
  private fun Carried.sameAs(entry: Entry) =
    source == entry.source &&
      (source?.containsKey("data") != true || found == null || found == resolve(entry))

  private fun Entry.restore(from: Carried) {
    positionMs = from.positionMs
    durationMs = from.durationMs
    finished = from.ended
    rate = from.rate
    volume = from.volume
    muted = from.muted
    loop = from.loop
    declaredLoop = from.declaredLoop
    captions = from.captions
    captionTrack = from.captionTrack
  }

  /** Loads the spec's players that are new and releases the ones it no longer declares. */
  override fun configure(spec: PrototypeSpec) = onMain {
    if (closed) return@onMain
    data = spec.data
    val declared = (spec.media?.get("players") as? JsonObject).orEmpty()
    entries
      .filter { it.owner == null && it.source != (declared[it.id] as? JsonObject)?.source() }
      .forEach {
        it.slot?.let(waiting::add)
        remove(it)
      }
    // The spec's own players load below.
    followData { it.owner != null }
    for ((id, value) in declared) {
      val declaration = value as? JsonObject ?: continue
      val known = entries.firstOrNull { it.owner == null && it.id == id }
      val entry = known ?: Entry(id, declaration.source(), owner = null).also(entries::add)
      val kept = carried[id]?.takeIf { known == null && it.sameAs(entry) }
      kept?.let { entry.restore(it) }
      val loop = (declaration["loop"] as? JsonPrimitive)?.booleanOrNull == true
      if (loop != entry.declaredLoop) {
        entry.declaredLoop = loop
        setLoop(entry, loop)
      }
      // A shown spec is a fresh try for a player whose file was missing.
      if (entry.status == ERROR) entry.reset()
      if (entry.player == null && held() < DECODERS) hold(entry)
      if (kept?.plays == true) play(entry)
    }
    carried = emptyMap()
    entries.forEach(::followCaptions)
    configured = true
    val nodes = waiting.toList()
    waiting.clear()
    nodes.forEach(::admit)
    publish()
  }

  private fun JsonObject.source(): JsonObject? = get("source") as? JsonObject

  /** A node came on screen: its player loads, and plays when the node says so. */
  internal fun enter(slot: PrototypeVideoSlot) = onMain {
    if (closed) return@onMain
    admit(slot)
    publish()
  }

  private fun admit(slot: PrototypeVideoSlot) {
    val entry =
      when {
        !configured -> null
        slot.source != null -> Entry(slot.playerId, slot.source, slot).also(entries::add)
        else -> entries.lastOrNull { it.owner == null && it.id == slot.playerId }
      }
    if (entry == null) {
      waiting += slot
      return
    }
    val options = slot.options
    entry.slot = slot
    entry.captions = slot.captions
    followCaptions(entry)
    drawLayer()
    options.muted?.let { entry.muted = it }
    options.loop?.let { setLoop(entry, it) }
    if (entry.positionMs == 0L && !entry.started && options.startMs > 0) {
      entry.positionMs = options.startMs
      entry.player?.seek(options.startMs)
    }
    entry.player?.let {
      it.setVolume(entry.loudness())
      it.show(slot.drawn)
    }
    when (options.autoplay) {
      PrototypeVideoOptions.Autoplay.ON -> play(entry)
      PrototypeVideoOptions.Autoplay.WHEN_VISIBLE -> allocateFeed()
      PrototypeVideoOptions.Autoplay.OFF ->
        if (entry.player == null && held() < DECODERS) hold(entry)
    }
  }

  /** The node left the screen: its own player is released, a declared one plays on undrawn. */
  internal fun leave(slot: PrototypeVideoSlot) = onMain {
    for (entry in entries.filter { it.slot === slot }) {
      uncover(entry)
      if (entry.owner != null) remove(entry)
      else {
        entry.slot = null
        entry.player?.show(null)
      }
    }
    waiting -= slot
    slot.view = null
    slot.fullView = null
    if (closed) return@onMain
    allocateFeed()
    publish()
  }

  /** The node's view exists, or is gone when [view] is null. */
  internal fun draw(slot: PrototypeVideoSlot, view: TextureView?) = onMain {
    slot.view = view
    entries.firstOrNull { it.slot === slot }?.player?.show(slot.drawn)
  }

  /** The full-screen layer's view for [slot] exists, or is gone when [view] is null. */
  internal fun drawFull(slot: PrototypeVideoSlot, view: TextureView?) = onMain {
    slot.fullView = view
    entries.firstOrNull { it.slot === slot }?.player?.show(slot.drawn)
  }

  /** How much of a `whenVisible` node shows, and where it is: the topmost wins a tie. */
  internal fun visible(slot: PrototypeVideoSlot, fraction: Double, top: Float) = onMain {
    // The page isn't in the small window: what shows of it there says nothing.
    if (closed || small != null) return@onMain
    if (slot.fraction == fraction && slot.top == top) return@onMain
    slot.fraction = fraction
    slot.top = top
    allocateFeed()
    publish()
  }

  private fun allocateFeed() {
    val feed =
      entries
        .filter { it.slot?.options?.autoplay == PrototypeVideoOptions.Autoplay.WHEN_VISIBLE }
        .sortedBy { it.slot?.top }
    if (feed.isEmpty()) {
      feedPlaying = null
      return
    }
    // The pool names its players; two rows of a repeat share a node id, so the index is the name.
    fun input(threshold: Double) =
      PrototypeMediaPool.Input(
        PrototypeMediaPool.Mode.LIST,
        feed.mapIndexed { index, it ->
          PrototypeMediaPool.Item("$index", it.slot?.fraction ?: 0.0)
        },
        visibleThreshold = threshold,
        held = feed.indices.filter { feed[it].player != null }.map { "$it" },
      )
    // Each node has a threshold of its own, and only the most visible one's counts.
    val anchor = PrototypeMediaPool.allocate(input(0.0)).play?.let { feed[it.toInt()] }
    val threshold =
      anchor?.slot?.options?.visibleThreshold ?: PrototypeMediaPool.DEFAULT_VISIBLE_THRESHOLD
    val plan = PrototypeMediaPool.allocate(input(threshold))
    plan.release.forEach { drop(feed[it.toInt()], keepPosition = true) }
    val next = plan.play?.let { feed[it.toInt()] }
    val before = feedPlaying
    if (next !== before) {
      before?.takeIf { it in entries }?.let(::pause)
      feedPlaying = next
      if (next != null) {
        if (next.slot?.options?.resume == false) seek(next, next.slot?.options?.startMs ?: 0L)
        play(next)
      }
    }
    plan.preload.map { feed[it.toInt()] }.forEach { if (it.player == null) hold(it) }
  }

  private fun Entry.loudness() = if (muted) 0.0 else volume

  private fun Entry.reset() {
    status = IDLE
    error = null
    note = null
  }

  private fun held() = entries.count { it.player != null && !it.casting }

  /** [entry]'s player, loaded at its position when it had none; null when it can't play. */
  private fun hold(entry: Entry): PrototypeVideoPlayer? {
    entry.used = ++uses
    entry.player?.let {
      return it
    }
    if (entry.status == ERROR) return null
    if (entry.casting) return receive(entry)
    val found = resolve(entry)
    entry.found = found
    if (found is PrototypePlayableMedia.Refused) {
      fail(entry, found.code, found.note)
      return null
    }
    while (held() >= DECODERS) {
      val longestAgo = compareBy<Entry>({ it.playing }, { it.used })
      val other = entries.filter { it.player != null && !it.casting }.minWith(longestAgo)
      drop(other, keepPosition = true)
    }
    val generation = ++entry.generation
    val listener = Listener(entry, generation)
    val source = found as PrototypePlayableMedia.Playable
    val player =
      if (source.remote && remote != null)
        PrototypeRemoteVideoPlayer(engine, remote, owner, listener)
      else engine.create(listener)
    entry.player = player
    player.setVolume(entry.loudness())
    player.setRate(entry.rate)
    player.setLoop(entry.loop)
    player.show(entry.slot?.drawn)
    entry.status = LOADING
    player.load(source.uri, entry.positionMs)
    entry.read()
    return entry.player
  }

  private fun receive(entry: Entry): PrototypeVideoPlayer {
    val player = PrototypeCastReceiverPlayer(entry.durationMs)
    entry.generation++
    entry.player = player
    player.setRate(entry.rate)
    player.setLoop(entry.loop)
    player.load("", entry.positionMs)
    entry.read()
    return player
  }

  override var onCastLost: ((String) -> Unit)? = null

  override fun castable(player: String): Boolean? {
    val entry = find(player) ?: return null
    // Only an http(s) URL is something a receiver can fetch, whether this device can or not.
    val source =
      PrototypePlayableMedia.resolve(entry.source, data, urls = true, PrototypeMediaUris.None)
    return source is PrototypePlayableMedia.Playable && source.remote
  }

  override fun startCast(player: String): Long {
    val entry = find(player) ?: return 0
    if (entry.casting) return entry.positionMs
    val plays = entry.playing || entry.interrupted
    uncover(entry)
    drop(entry, keepPosition = true)
    if (entry.status == ERROR) entry.reset()
    entry.casting = true
    if (plays) play(entry) else hold(entry)
    publish()
    return entry.positionMs
  }

  override fun seekCast(player: String, positionMs: Long) {
    entries.firstOrNull { it.casting && it.id == player }?.let { seek(it, positionMs) }
    publish()
  }

  override fun endCast(player: String, pause: Boolean): Long {
    val entry = entries.firstOrNull { it.casting && it.id == player } ?: return 0
    entry.read()
    val plays = entry.playing && !pause
    drop(entry, keepPosition = true)
    entry.casting = false
    val position = entry.positionMs
    // This app may not be able to play what the receiver could: the player says so again.
    if (held() < DECODERS) hold(entry)
    if (plays) play(entry)
    publish()
    return position
  }

  private fun resolve(entry: Entry) =
    PrototypePlayableMedia.resolve(entry.source, data, urls = remote != null) { id ->
      files.find(id) ?: assets?.file(id)?.toURI()?.toString()
    }

  private inner class Listener(private val entry: Entry, private val generation: Int) :
    PrototypeVideoPlayer.Listener {
    private fun current(block: () -> Unit) {
      if (closed || entry.generation != generation || entry.player == null) return
      block()
      publish()
    }

    override fun onChanged() = current { entry.read() }

    override fun onEnded() = current {
      entry.read()
      report(entry)
      if (!entry.finished) emit("media.ended", entry)
    }

    override fun onError(code: String, note: String) = current { fail(entry, code, note) }
  }

  /** Takes over what the engine says of [this] entry's player. */
  private fun Entry.read() {
    val now = player ?: return
    status =
      when (now.phase) {
        PrototypeVideoPlayer.Phase.LOADING -> LOADING
        PrototypeVideoPlayer.Phase.READY -> READY
        PrototypeVideoPlayer.Phase.ENDED -> ENDED
      }
    playing = now.playing && status != ENDED
    buffering = now.buffering
    if (now.durationMs >= 0) durationMs = now.durationMs
    positionMs = if (status == ENDED && durationMs >= 0) durationMs else now.positionMs
    now.aspect?.let { aspect = it }
    if (playing) started = true
  }

  /** Frees the decoder and the view; the entry stays, to load again. */
  private fun drop(entry: Entry, keepPosition: Boolean) {
    val player = entry.player ?: return
    if (keepPosition) entry.read()
    entry.generation++
    entry.player = null
    player.release()
    entry.playing = false
    entry.buffering = false
    entry.started = false
    if (entry.status != ENDED) entry.status = IDLE
  }

  private fun remove(entry: Entry) {
    uncover(entry)
    drop(entry, keepPosition = false)
    entries -= entry
    if (feedPlaying === entry) feedPlaying = null
    // After it is gone, so that ending its session loads nothing for it.
    if (entry.casting) onCastLost?.invoke(entry.id)
  }

  private fun fail(entry: Entry, code: String, note: String) {
    drop(entry, keepPosition = true)
    // The node says what is wrong, in its place.
    uncover(entry)
    entry.status = ERROR
    entry.error = code
    entry.note = note
    report(entry)
    Log.w(TAG, "Media player ${entry.id}: $code, $note")
    emit("media.error", entry) { put("code", code) }
  }

  private fun play(entry: Entry) {
    if (entry.status == ENDED || entry.finished) {
      entry.finished = false
      entry.positionMs = 0
      entry.status = READY
      entry.player?.seek(0)
    }
    val player = hold(entry) ?: return
    entry.interrupted = !foreground && !entry.casting
    if (foreground || entry.casting) player.play()
    entry.read()
  }

  private fun pause(entry: Entry) {
    entry.interrupted = false
    entry.player?.pause()
    entry.read()
  }

  private fun seek(entry: Entry, positionMs: Long) {
    if (entry.status == ERROR) return
    entry.finished = false
    val end = if (entry.durationMs >= 0) entry.durationMs else Long.MAX_VALUE
    val target = positionMs.coerceIn(0, end)
    entry.positionMs = target
    entry.player?.seek(target)
    entry.read()
    // The engine reports the seek later; the state says at once where the player was sent.
    if (entry.status != ENDED) entry.positionMs = target
    else if (entry.player == null && target < end) entry.status = IDLE
  }

  /** Puts [entry]'s picture over the whole window, in place of any other; null puts it back. */
  private fun fill(entry: Entry?) {
    val before = full
    if (before === entry) return
    full = entry
    drawLayer()
    before?.let { emit(FULLSCREEN_CHANGED, it) { put("fullscreen", false) } }
    entry?.let { emit(FULLSCREEN_CHANGED, it) { put("fullscreen", true) } }
  }

  /** The small window's player goes before the one that fills the whole one. */
  private fun drawLayer() {
    for (entry in entries) entry.slot?.small = entry === small
    mutableFullscreen.value = (small ?: full)?.slot
  }

  /** [entry]'s node, or its file, is gone: its picture covers nothing any more. */
  private fun uncover(entry: Entry) {
    if (small === entry) shrink(null)
    if (wanted === entry) wanted = null
    if (full === entry) fill(null)
  }

  /** Makes [entry]'s picture all of the small window; null gives the page back. */
  private fun shrink(entry: Entry?) {
    val before = small
    if (before === entry) return
    small = entry
    drawLayer()
    before?.let { emit(PIP_CHANGED, it) { put("pictureInPicture", false) } }
    entry?.let { emit(PIP_CHANGED, it) { put("pictureInPicture", true) } }
  }

  /** The host went into the small window, on a call or as the person left the app, or out of it. */
  private fun windowChanged(active: Boolean) {
    if (closed) return
    shrink(if (active) wanted ?: leaving() else null)
    wanted = null
    publish()
  }

  /** The player that goes on in the small window when the person leaves the app. */
  private fun leaving(): Entry? {
    fun Entry.stays() = playing && slot?.node?.pictureInPicture == true
    return small ?: full?.takeIf { it.stays() } ?: entries.lastOrNull { it.stays() }
  }

  /** Why [entry]'s picture can't leave its place, or null. */
  private fun stuck(entry: Entry): PlatformCallResult? {
    entry.note?.let {
      return mediaFailure(PlatformErrorCode.UNAVAILABLE, "${entry.error}: $it")
    }
    if (entry.slot != null) return null
    return mediaFailure(
      PlatformErrorCode.UNAVAILABLE,
      "no videoPlayer on screen shows '${entry.id}'",
    )
  }

  /** Why [entry] can't fill the window, or null when it now does. */
  private fun enterFullscreen(entry: Entry): PlatformCallResult? {
    stuck(entry)?.let {
      return it
    }
    fill(entry)
    return null
  }

  /** Why [entry] can't have the small window, or null when it does or soon will. */
  private fun enterPictureInPicture(entry: Entry): PlatformCallResult? {
    stuck(entry)?.let {
      return it
    }
    if (small != null) {
      shrink(entry)
      return null
    }
    wanted = entry
    if (pictureInPicture?.enter(entry.aspect) == true) return null
    wanted = null
    return mediaFailure(PlatformErrorCode.UNAVAILABLE, "the system refused picture-in-picture")
  }

  private fun setLoop(entry: Entry, loop: Boolean) {
    entry.loop = loop
    entry.player?.setLoop(loop)
  }

  /** Turns the track [id] on, or captions off when it is empty. Returns why it can't, or null. */
  private fun choose(entry: Entry, id: String): PlatformCallResult? {
    val track = entry.captions.firstOrNull { it.text("id") == id }
    if (track == null && id.isNotEmpty())
      return mediaFailure(PlatformErrorCode.INVALID_ARGS, "unknown_track: $id")
    val cues = if (track == null) emptyList() else cues(track)
    cues
      ?: return mediaFailure(
        PlatformErrorCode.UNAVAILABLE,
        "the captions '$id' can't be read: an upload must be WebVTT, and data an array of cues",
      )
    entry.captionTrack = id
    entry.cues = cues
    return null
  }

  private fun cues(track: JsonObject): List<PrototypeCaptions.Cue>? {
    val source = track["source"] as? JsonObject ?: return null
    source.text("data")?.let {
      return PrototypeCaptions.cues(PrototypeDataPointer.resolve(data, it.removePrefix("/data")))
    }
    val id = source.text("asset") ?: return null
    val text =
      files.captions(id)
        ?: assets?.file(id)?.let { PrototypeMediaUris.readCaptions { it.inputStream() } }
    return text?.let(PrototypeCaptions::webVtt)
  }

  /** The tracks or `/data` changed: the one that is on is read again, or goes off with its track. */
  private fun followCaptions(entry: Entry) {
    if (entry.captionTrack.isEmpty()) return
    val track = entry.captions.firstOrNull { it.text("id") == entry.captionTrack }
    if (track == null) entry.captionTrack = ""
    entry.cues = track?.let(::cues).orEmpty()
  }

  /** Reports `media.statusChanged` if the status or `playing` moved since it last did. */
  private fun report(entry: Entry) {
    val now = entry.status to entry.playing
    if (entry.reported == now) return
    entry.reported = now
    emit("media.statusChanged", entry) {
      put("status", entry.status)
      put("playing", entry.playing)
      put("positionMs", entry.positionMs)
    }
  }

  private fun emit(
    event: String,
    entry: Entry,
    more: JsonObjectBuilder.() -> Unit = {},
  ) {
    val payload = buildJsonObject {
      put("player", entry.id)
      more()
    }
    mutableEvents.tryEmit(PlatformEvent(event, payload))
  }

  /** `/platform/media`, each node's picture, and the clock that keeps both moving. */
  private fun publish() {
    if (closed) return
    val players = LinkedHashMap<String, JsonObject>()
    for (entry in entries) {
      report(entry)
      // Rows of a repeat share an id: the one that plays speaks for it, or else the last.
      if (entry.playing || players[entry.id]?.get("playing") != JsonPrimitive(true))
        players[entry.id] = entry.json()
      entry.slot?.picture = entry.picture()
    }
    mutableState.value = buildJsonObject { put("players", JsonObject(players)) }
    val leaving = leaving()
    pictureInPicture?.follow(leaving?.aspect, leaving != null)
    if (ticker?.isActive != true && entries.any { it.playing }) {
      ticker = owner.launch {
        while (entries.any { it.playing }) {
          delay(TICK_MS)
          entries
            .filter { it.playing }
            .forEach {
              it.read()
              // The receiver calls no listener, so its end is found here.
              if (it.casting && it.status == ENDED && !it.finished) emit("media.ended", it)
            }
          publish()
        }
      }
    }
  }

  private fun Entry.json() = buildJsonObject {
    put("playing", playing)
    put("positionMs", positionMs)
    put("durationMs", durationMs)
    put("buffering", buffering)
    put("status", status)
    error?.let { put("error", it) }
    put("fullscreen", full === this@json)
    put("pictureInPicture", small === this@json)
    put("captionTrack", captionTrack)
    put("rate", rate)
  }

  private fun Entry.picture() =
    PrototypeVideoPicture(
      status,
      playing,
      positionMs,
      durationMs,
      aspect,
      started,
      note,
      captionTrack,
      PrototypeCaptions.shown(cues, positionMs),
    )

  private fun find(id: String): Entry? =
    entries.lastOrNull { it.id == id && it.playing } ?: entries.lastOrNull { it.id == id }

  /** The controls of [slot]'s node. */
  internal fun toggle(slot: PrototypeVideoSlot) =
    control(slot) {
      if (it.playing) pause(it) else play(it)
    }

  internal fun seek(slot: PrototypeVideoSlot, positionMs: Long) =
    control(slot) { seek(it, positionMs) }

  /** The full-screen button of the node, and of the layer that covers it. */
  internal fun toggleFullscreen(slot: PrototypeVideoSlot) =
    control(slot) { if (full === it) fill(null) else enterFullscreen(it) }

  /** The picture-in-picture button of the node, and of the layer that covers it. */
  internal fun startPictureInPicture(slot: PrototypeVideoSlot) =
    control(slot) { enterPictureInPicture(it) }

  /** Back, while a video fills the window. */
  internal fun exitFullscreen() = onMain {
    if (closed) return@onMain
    fill(null)
    publish()
  }

  /** The next caption track that can be read, then off, then the first again. */
  internal fun nextCaptions(slot: PrototypeVideoSlot) =
    control(slot) { entry ->
      val ids = entry.captions.mapNotNull { it.text("id") }
      val next = ids.drop(ids.indexOf(entry.captionTrack) + 1)
      if (next.none { choose(entry, it) == null }) choose(entry, "")
    }

  private fun control(slot: PrototypeVideoSlot, action: (Entry) -> Unit) = onMain {
    if (closed) return@onMain
    entries.firstOrNull { it.slot === slot }?.let(action)
    publish()
  }

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    withContext(main) {
      if (closed) return@withContext mediaFailure(PlatformErrorCode.UNAVAILABLE, "media is closed")
      val id = call.args.text("player") ?: return@withContext missing("player")
      val entry =
        find(id)
          ?: return@withContext mediaFailure(
            PlatformErrorCode.INVALID_ARGS,
            "unknown_player: $id",
          )
      val result = perform(entry, call.call, call.args)
      publish()
      result
    }

  private fun perform(entry: Entry, call: String, args: JsonObject): PlatformCallResult {
    when (call) {
      "media.play" -> play(entry)
      "media.pause" -> pause(entry)
      "media.toggle" -> if (entry.playing) pause(entry) else play(entry)
      "media.stop" -> {
        pause(entry)
        seek(entry, 0)
      }
      "media.seek" -> seek(entry, args.long("positionMs") ?: return missing("positionMs"))
      "media.seekBy" ->
        seek(entry, entry.positionMs + (args.long("deltaMs") ?: return missing("deltaMs")))
      else -> return set(entry, call, args)
    }
    // A player that can't play says why, so the call's onError runs instead of nothing happening.
    val note = entry.note ?: return SUCCESS
    return mediaFailure(PlatformErrorCode.UNAVAILABLE, "${entry.error}: $note")
  }

  private fun set(entry: Entry, call: String, args: JsonObject): PlatformCallResult {
    when (call) {
      "media.setRate" -> {
        entry.rate = args.number("rate") ?: return missing("rate")
        entry.player?.setRate(entry.rate)
      }
      "media.setVolume" -> entry.volume = args.number("volume") ?: return missing("volume")
      "media.setMuted" -> entry.muted = args.flag("muted") ?: return missing("muted")
      "media.setLoop" -> setLoop(entry, args.flag("loop") ?: return missing("loop"))
      "media.setCaptions" ->
        choose(entry, args.text("track") ?: return missing("track"))?.let {
          return it
        }
      "media.enterFullscreen" ->
        enterFullscreen(entry)?.let {
          return it
        }
      "media.exitFullscreen" -> if (full === entry) fill(null)
      "media.enterPictureInPicture" ->
        enterPictureInPicture(entry)?.let {
          return it
        }
      else -> return mediaFailure(PlatformErrorCode.UNSUPPORTED, "$call isn't supported here yet")
    }
    entry.player?.setVolume(entry.loudness())
    return SUCCESS
  }

  /**
   * `media.ended {player}` and `media.error {player, code}` put the player in that state and free
   * its decoder. The runtime delivers the event itself, so nothing is emitted. A status can't be
   * simulated: it is the real player's.
   */
  override suspend fun simulate(event: PlatformEvent): Boolean =
    withContext(main) {
      val entry = event.data.text("player")?.let(::find)
      if (closed || entry == null) return@withContext false
      val code = event.data.text("code")
      when (event.name) {
        "media.ended" -> {
          drop(entry, keepPosition = true)
          entry.status = ENDED
          if (entry.durationMs >= 0) entry.positionMs = entry.durationMs
        }
        "media.error" -> {
          if (code !in PrototypeMediaError.CODES) return@withContext false
          drop(entry, keepPosition = true)
          uncover(entry)
          entry.status = ERROR
          entry.error = code
          entry.note = "simulated"
        }
        else -> return@withContext false
      }
      entry.reported = entry.status to entry.playing
      publish()
      true
    }

  /** Off screen nothing plays; what did goes on when the prototype is back. */
  override fun onForeground(foreground: Boolean) = onMain {
    if (closed || this.foreground == foreground) return@onMain
    this.foreground = foreground
    if (foreground) {
      entries.filter { it.interrupted }.forEach(::play)
    } else {
      for (entry in entries.filter { it.playing && !it.casting }) {
        pause(entry)
        entry.interrupted = true
      }
    }
    publish()
  }

  /** The runtime closed: every decoder and view is given up, whatever still composes. */
  override fun detach() = onMain {
    if (closed) return@onMain
    entries.toList().forEach(::remove)
    pictureInPicture?.follow(null, onLeave = false)
    closed = true
    owner.cancel()
  }

  override fun close() = detach()

  internal companion object {
    private const val FULLSCREEN_CHANGED = "media.fullscreenChanged"
    private const val PIP_CHANGED = "media.pictureInPictureChanged"
    const val IDLE = "idle"
    const val LOADING = "loading"
    const val READY = "ready"
    const val ENDED = "ended"
    const val ERROR = "error"

    /** How often a playing player's position is read. */
    const val TICK_MS = 250L
    private const val EVENT_BUFFER = 64
    private const val TAG = "PrototypeMedia"
    private val DECODERS = PrototypeMediaPool.MAX_PROTOTYPE_ACTIVE_DECODERS
    private val SUCCESS = PlatformCallResult.Success(JsonObject(emptyMap()))

    private fun missing(argument: String) =
      mediaFailure(PlatformErrorCode.INVALID_ARGS, "media calls require $argument")

    private fun JsonObject.text(key: String): String? =
      (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull

    private fun JsonObject.long(key: String): Long? =
      (get(key) as? JsonPrimitive)?.let { it.longOrNull ?: it.doubleOrNull?.toLong() }

    private fun JsonObject.number(key: String): Double? = (get(key) as? JsonPrimitive)?.doubleOrNull

    private fun JsonObject.flag(key: String): Boolean? = (get(key) as? JsonPrimitive)?.booleanOrNull
  }
}

private fun mediaFailure(code: PlatformErrorCode, message: String) =
  PlatformCallResult.Failure(PlatformError(code, message))
