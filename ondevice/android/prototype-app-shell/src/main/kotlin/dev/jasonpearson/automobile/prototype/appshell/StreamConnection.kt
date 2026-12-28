package dev.jasonpearson.automobile.prototype.appshell

import android.util.Log
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.withContext

/** Frames as lines over a pair of streams; [owner] closes both. */
internal class StreamConnection(
  input: InputStream,
  output: OutputStream,
  private val owner: Closeable,
  private val io: CoroutineDispatcher,
) : AttachConnection {
  private val input = input.buffered()
  private val output = output.buffered()

  override suspend fun readLine(maxBytes: Int): String? =
    withContext(io) {
      val limit = minOf(maxBytes, MAX_FRAME_BYTES)
      val bytes = ByteArrayOutputStream()
      var value = input.read()
      while (value != '\n'.code) {
        if (value == -1) return@withContext null
        if (bytes.size() == limit) throw IOException("Attach frame exceeds limit")
        bytes.write(value)
        value = input.read()
      }
      bytes.toString(Charsets.UTF_8.name()).removeSuffix("\r")
    }

  override suspend fun write(line: String) =
    withContext(io) {
      output.write(line.toByteArray(Charsets.UTF_8))
      output.write('\n'.code)
      output.flush()
    }

  override fun close() {
    try {
      owner.close()
    } catch (_: IOException) {
      Log.d("PrototypeAppAttach", "Attach peer already closed")
    }
  }

  companion object {
    /** Four times the largest spec, so a patch that replaces all of one fits. */
    const val MAX_FRAME_BYTES = 16 shl 20
  }
}
