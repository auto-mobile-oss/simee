package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/** The device's microphone, as a voice note needs it. Everything here may block. */
interface PrototypeMicrophone {
  fun granted(): Boolean

  /**
   * Opens the microphone and records into [file] until the answer is finished or released. Throws
   * when it can't. [onFailed] is called, on any thread, when the platform gives up later.
   */
  fun record(file: File, onFailed: () -> Unit): PrototypeMicrophoneRecording
}

interface PrototypeMicrophoneRecording {
  /** The loudest sample since the last call, 0 to 1. */
  fun peak(): Double

  /** Completes the file. Throws a [RuntimeException] when there is no sound in it to keep. */
  fun finish()

  /** Closes the microphone, whether or not the file was finished. Safe to call again. */
  fun release()
}

/** Makes a finished recording a media item of a prototype, or null when that one has gone. */
fun interface PrototypeRecordingKeeper {
  /** Takes [file] in every case. [wanted] is asked while the prototype can't be dismissed. */
  suspend fun keep(
    file: File,
    durationMs: Long,
    prototype: String,
    wanted: () -> Boolean,
  ): PrototypeMediaItem?
}

/** Recordings being made, in a cache directory of their own. */
class PrototypeRecordingFiles(private val directory: File) {
  fun create(): File {
    directory.mkdirs()
    return File.createTempFile("note", ".m4a", directory)
  }

  /** What a previous process left. */
  fun purgeLeftovers() {
    directory.listFiles()?.forEach { it.delete() }
  }
}

/**
 * `audioRecorder`: a voice note (#4055). `start` opens the microphone, `stop` answers with the
 * recording as a device media item and `cancel` throws it away. The microphone is open only while
 * `status` is `recording`, and one recording runs at a time across all prototypes.
 *
 * A recording belongs to one runtime: a dismissal, a replacement, or a patch that leaves no `stop`
 * to collect it deletes it. A prototype that is hidden or reaches the time limit stops recording
 * and keeps what it has for `stop`.
 *
 * A host with an Activity gives a [permission] source, and `start` then asks for the microphone with
 * Android's own dialog (#5704). An overlay has none, so there the user or a host grants it first.
 *
 * CtrlProxy and the apps of `prototype_stamp` register this. ProtoViewer's privacy policy says it
 * records no sound, so it doesn't even link this module.
 */
class PrototypeAudioRecorderModule
private constructor(
  private val microphone: PrototypeMicrophone,
  private val files: PrototypeRecordingFiles,
  private val keeper: PrototypeRecordingKeeper,
  private val lookup: (String) -> PrototypeMediaItem?,
  private val io: CoroutineContext,
  private val nowMs: () -> Long,
  private val permission: PrototypePermissionsSource?,
  private val denied: String,
  /** The module whose recording holds the microphone, shared by every session. */
  private val recording: AtomicReference<PrototypeAudioRecorderModule?>,
  private val scope: CoroutineScope?,
) :
  PrototypePlatformModule,
  PrototypePerRuntimeModule,
  PrototypeSpecAwareModule,
  PrototypeForegroundAwareModule,
  PrototypePromptingModule,
  PrototypeScriptedResultModule {
  @Suppress("LongParameterList") // Every collaborator is a seam a host or a test fills in.
  constructor(
    microphone: PrototypeMicrophone,
    files: PrototypeRecordingFiles,
    keeper: PrototypeRecordingKeeper,
    lookup: (String) -> PrototypeMediaItem?,
    io: CoroutineContext = Dispatchers.IO,
    nowMs: () -> Long = { System.nanoTime() / 1_000_000L },
    /** What asks the user for the microphone; null where nothing can show a dialog. */
    permission: PrototypePermissionsSource? = null,
    /** What a `start` without the permission says. */
    denied: String = "Microphone permission denied",
  ) : this(
    microphone,
    files,
    keeper,
    lookup,
    io,
    nowMs,
    permission,
    denied,
    AtomicReference(),
    null,
  )

  private inner class Take(val file: File, val maxMs: Long) {
    lateinit var handle: PrototypeMicrophoneRecording
    val startedMs = nowMs()
    /** How long it is, once it has ended. */
    var lengthMs: Long? = null

    fun elapsedMs() = (nowMs() - startedMs).coerceIn(0, maxMs)
  }

  override val name = "audioRecorder"
  override val capability = "prototype_platform_audioRecorder_v1"
  override val supportsSimulation = true

  private val mutableEvents = MutableSharedFlow<PlatformEvent>(extraBufferCapacity = 16)
  override val events = mutableEvents.asSharedFlow()
  private val mutableState = MutableStateFlow(state(STOPPED, 0.0, 0))
  override val state = mutableState.asStateFlow()

  // Everything below is read and written under this lock, which is never held while suspended.
  private val lock = Any()
  private var take: Take? = null
  private var prototype: String? = null
  @Volatile private var closed = false
  @Volatile private var visible = true

  override fun session(scope: CoroutineScope) =
    PrototypeAudioRecorderModule(
      microphone,
      files,
      keeper,
      lookup,
      io,
      nowMs,
      permission?.session(),
      denied,
      recording,
      scope,
    )

  override fun availability() = PlatformAvailability.Ready

  /** Asks for the microphone before a `start` that lacks it, where [permission] can. */
  override suspend fun authorize(call: PlatformCall): PlatformCallResult? {
    val source = permission
    if (source == null || call.call != START || microphone.granted()) return null
    // `start` says so itself when it can't record for another reason.
    if (closed || !visible) return null
    val outcome = source.request().first()
    return when {
      outcome == PrototypePermissionOutcome.Cancelled ->
        failure(PlatformErrorCode.CANCELLED, "Microphone permission prompt cancelled")
      microphone.granted() -> null
      outcome == PrototypePermissionOutcome.Busy -> busy("Another permission prompt is open")
      outcome == PrototypePermissionOutcome.Status(PrototypePermissionState.UNAVAILABLE) -> {
        discard(UNAVAILABLE)
        failure(
          PlatformErrorCode.UNAVAILABLE,
          "Can't ask for the microphone: the app doesn't declare it, isn't in front, or the device has none",
        )
      }
      else -> refusedPermission()
    }
  }

  private fun refusedPermission(): PlatformCallResult {
    discard(PERMISSION_DENIED)
    return failure(PlatformErrorCode.PERMISSION_DENIED, denied)
  }

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    when (call.call) {
      START -> start((call.args["maxDurationMs"] as? JsonPrimitive)?.longOrNull ?: MAX_DURATION_MS)
      STOP -> withContext(io) { stop() }
      CANCEL ->
        withContext(io) {
          discard()
          NOTHING
        }
      else -> failure(PlatformErrorCode.UNSUPPORTED, "Unknown call ${call.call}")
    }

  private suspend fun start(maxMs: Long): PlatformCallResult {
    var opened: Take? = null
    try {
      return withContext(io) { open(maxMs) { opened = it } }
    } catch (cancelled: CancellationException) {
      // The prototype was told that this start failed, so nothing may go on recording.
      synchronized(lock) { if (opened != null && take === opened) discard() }
      throw cancelled
    }
  }

  private fun open(maxMs: Long, opened: (Take) -> Unit): PlatformCallResult =
    synchronized(lock) {
      if (closed) return failure(PlatformErrorCode.CANCELLED, "Prototype closed")
      if (take?.let { it.lengthMs == null } == true) return busy("A recording is already running")
      if (!visible) return failure(PlatformErrorCode.UNAVAILABLE, "The prototype is not on screen")
      if (!microphone.granted()) return refusedPermission()
      if (!recording.compareAndSet(null, this)) return busy("Another prototype is recording")
      // One that ran into its limit and was never collected.
      take?.file?.delete()
      take = null
      var file: File? = null
      try {
        file = files.create()
        val next = Take(file, maxMs)
        next.handle = microphone.record(file) { failed(next) }
        take = next
        opened(next)
        show(RECORDING)
        checkNotNull(scope).launch(io) { meter(next) }
        NOTHING
      } catch (error: IOException) {
        refused(file, error)
      } catch (@Suppress("TooGenericExceptionCaught") error: RuntimeException) {
        // The recorder reports a microphone it can't have as a bare RuntimeException.
        refused(file, error)
      }
    }

  private fun refused(file: File?, error: Exception): PlatformCallResult {
    recording.set(null)
    file?.delete()
    show(ERROR)
    return failure(
      PlatformErrorCode.PLATFORM_ERROR,
      "The microphone could not be opened (${error.javaClass.simpleName})",
    )
  }

  private suspend fun meter(take: Take) {
    while (true) {
      delay(minOf(METER_MS, take.maxMs - take.elapsedMs()))
      synchronized(lock) {
        if (this.take !== take || take.lengthMs != null) return
        if (take.elapsedMs() >= take.maxMs) {
          end(take)
          return
        }
        val peak =
          try {
            take.handle.peak()
          } catch (@Suppress("TooGenericExceptionCaught") _: RuntimeException) {
            // The recorder died, and says so here before it calls back.
            discard(ERROR)
            return
          }
        show(RECORDING, peak.coerceIn(0.0, 1.0), take.elapsedMs())
      }
    }
  }

  private suspend fun stop(): PlatformCallResult {
    val (ended, owner) =
      synchronized(lock) {
        val current = take
        val id = prototype
        if (current == null || id == null) {
          show(STOPPED)
          return failure(PlatformErrorCode.UNAVAILABLE, "There is no recording to stop")
        }
        if (current.lengthMs == null && !end(current)) {
          return failure(PlatformErrorCode.PLATFORM_ERROR, "Nothing was recorded")
        }
        take = null
        current to id
      }
    return try {
      val item =
        keeper.keep(ended.file, checkNotNull(ended.lengthMs), owner) {
          synchronized(lock) { !closed }
        }
      if (item == null) failure(PlatformErrorCode.CANCELLED, "Prototype closed")
      else PlatformCallResult.Success(item.toJson())
    } catch (refused: PrototypeMediaItemException) {
      synchronized(lock) { if (take == null) show(ERROR) }
      failure(PlatformErrorCode.PLATFORM_ERROR, refused.message.orEmpty())
    }
  }

  /** Ends [take] with its file kept for `stop`; false when there was nothing in it to keep. */
  private fun end(take: Take): Boolean {
    val length = take.elapsedMs()
    try {
      take.handle.finish()
    } catch (@Suppress("TooGenericExceptionCaught") _: RuntimeException) {
      // Too short to hold a frame, or the recorder died: either way there is no file to give.
      discard(ERROR)
      return false
    }
    close(take)
    take.lengthMs = length
    show(STOPPED, elapsedMs = length)
    return true
  }

  private fun failed(take: Take) =
    synchronized(lock) { if (this.take === take && take.lengthMs == null) discard(ERROR) }

  private fun close(take: Take) {
    take.handle.release()
    recording.compareAndSet(this, null)
  }

  private fun discard(status: String = STOPPED) =
    synchronized(lock) {
      take?.let {
        if (it.lengthMs == null) close(it)
        it.file.delete()
      }
      take = null
      show(status)
    }

  override fun onForeground(foreground: Boolean) {
    visible = foreground
    if (foreground) return
    scope?.launch(io) { synchronized(lock) { take?.let { if (it.lengthMs == null) end(it) } } }
  }

  override fun configure(spec: PrototypeSpec) =
    synchronized(lock) {
      prototype = spec.id
      if (take != null && !calls(Json.encodeToJsonElement(spec), STOP)) discard()
    }

  override fun checkScripted(call: String, result: JsonElement) {
    if (call != STOP) {
      require(result == NOTHING.value) { "A $call result is {}" }
      return
    }
    val ids = requireNotNull(scriptedMediaIds(result)) { "A $call result is {media: [a media item id]}" }
    require(ids.size == 1) { "A $call result names 1 media item" }
    val item = requireNotNull(lookup(ids.single())) { "A $call result names a media item that isn't here" }
    require(item.kind == PrototypeMediaKind.AUDIO) { "A $call result is an audio file" }
  }

  /** The host's answer stands in for the microphone, so a real recording ends here. */
  override fun scripted(call: PlatformCall, result: JsonElement): PlatformCallResult =
    synchronized(lock) {
      discard(if (call.call == START) RECORDING else STOPPED)
      if (call.call != STOP) return NOTHING
      val item =
        scriptedMediaIds(result)?.singleOrNull()?.let(lookup)
          ?: return failure(
            PlatformErrorCode.PLATFORM_ERROR,
            "The media item queued for $STOP is gone",
          )
      show(STOPPED, elapsedMs = (item.durationMs ?: 0).coerceIn(0, MAX_DURATION_MS))
      PlatformCallResult.Success(item.toJson())
    }

  override fun detach() {
    synchronized(lock) {
      closed = true
      discard()
    }
    // Ends a wait for the user's answer.
    permission?.close()
  }

  override fun close() = detach()

  private fun show(status: String, level: Double = 0.0, elapsedMs: Long = 0) {
    val before = mutableState.value["status"]
    mutableState.value = state(status, level, elapsedMs)
    if (before != JsonPrimitive(status)) {
      mutableEvents.tryEmit(
        PlatformEvent(STATUS_CHANGED, buildJsonObject { put("status", status) }),
      )
    }
  }

  private fun state(status: String, level: Double, elapsedMs: Long) = buildJsonObject {
    put("status", status)
    put("level", level)
    put("elapsedMs", elapsedMs)
  }

  private fun busy(message: String) = failure(PlatformErrorCode.TOO_MANY_IN_FLIGHT, message)

  private fun failure(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))

  companion object {
    const val METER_MS = 100L
    /** The contract's largest `maxDurationMs`, and how long a recording is without one. */
    const val MAX_DURATION_MS = 300_000L
    const val STATUS_CHANGED = "audioRecorder.statusChanged"
    const val MIME_TYPE = "audio/mp4"
    private const val START = "audioRecorder.start"
    private const val STOP = "audioRecorder.stop"
    private const val CANCEL = "audioRecorder.cancel"
    private const val RECORDING = "recording"
    private const val STOPPED = "stopped"
    private const val UNAVAILABLE = "unavailable"
    private const val PERMISSION_DENIED = "permission_denied"
    private const val ERROR = "error"
    private val NOTHING = PlatformCallResult.Success(JsonObject(emptyMap()))

    /** Whether an action anywhere in [element] calls [call]. */
    private fun calls(element: JsonElement, call: String): Boolean =
      when (element) {
        is JsonObject ->
          element["call"] == JsonPrimitive(call) || element.values.any { calls(it, call) }
        is JsonArray -> element.any { calls(it, call) }
        else -> false
      }
  }
}
