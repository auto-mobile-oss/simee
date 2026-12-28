package dev.jasonpearson.automobile.prototype.appshell

import java.io.Closeable
import java.io.InputStream
import java.io.OutputStream
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch

/**
 * The way in for what runs this app as a process of its own and holds its streams: simee's host ART
 * (#5769). Only a call in this process reaches it; nothing a device or another app sends does.
 */
internal object AppAttachStreams {
  /** simee calls this by name, so shell.pro keeps it. On the main thread, before any activity. */
  @JvmStatic
  fun serve(token: String, input: InputStream, output: OutputStream) =
    AndroidAppAttachProcess.entrance.give(AttachStreams(token, input, output))
}

/** Streams to serve the attach agent over, and the token their other end says. */
internal class AttachStreams(val token: String, val input: InputStream, val output: OutputStream) {
  init {
    require(token.isNotBlank()) { "An attach token can't be blank" }
  }
}

/** Which way the process's one agent is reached: over streams given first, else its listener. */
internal class AttachEntrance(private val io: CoroutineDispatcher = Dispatchers.IO) {
  private var streams: AttachStreams? = null
  private var settled = false

  fun give(given: AttachStreams) {
    check(!settled) { "Attach streams must be given before the app's first activity" }
    check(streams == null) { "The app has attach streams already" }
    streams = given
  }

  /** The agent's token. From here on it is too late to give streams. */
  fun token(stamped: () -> String?): String? {
    settled = true
    return streams?.token ?: stamped()
  }

  fun open(agent: AppAttachAgent, scope: CoroutineScope, listen: () -> Unit) {
    val given = streams ?: return listen()
    val both = Closeable {
      given.input.close()
      given.output.close()
    }
    scope.launch { agent.serve(StreamConnection(given.input, given.output, both, io)) }
  }
}
