package dev.jasonpearson.automobile.protocol

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.security.MessageDigest

/**
 * Bytes that are opened each time they are read, so a 64 MiB video can be hashed, checked and
 * written without another copy of it on the heap. [file] is set when they are a file's.
 */
class PrototypeContent
private constructor(val size: Long, val file: File?, private val source: () -> InputStream) {
  fun open(): InputStream = source()

  /** The bytes as one array; for a caption or an image, not for a video. */
  fun bytes(): ByteArray {
    val output = ByteArrayOutputStream(size.toInt())
    forEachChunk { buffer, count -> output.write(buffer, 0, count) }
    return output.toByteArray()
  }

  /** Lowercase hex SHA-256 of the bytes. */
  fun sha256(): String {
    val digest = MessageDigest.getInstance("SHA-256")
    forEachChunk { buffer, count -> digest.update(buffer, 0, count) }
    return digest.digest().joinToString("") { "%02x".format(java.util.Locale.ROOT, it) }
  }

  /** The first [limit] bytes, or all of a shorter content. */
  internal fun head(limit: Int): ByteArray =
    open().use { input ->
      val buffer = ByteArray(limit)
      var length = 0
      while (length < limit) {
        val count = input.read(buffer, length, limit - length)
        if (count < 0) break
        length += count
      }
      buffer.copyOf(length)
    }

  /** Calls [action] with a reused buffer and how much of it each read filled. */
  inline fun forEachChunk(action: (ByteArray, Int) -> Unit) {
    open().use { input ->
      val buffer = ByteArray(CHUNK_BYTES)
      while (true) {
        val count = input.read(buffer)
        if (count < 0) break
        action(buffer, count)
      }
    }
  }

  companion object {
    const val CHUNK_BYTES = 64 * 1024

    /** [size] bytes of [bytes] from [start]. The array is shared, not copied: don't change it. */
    fun of(bytes: ByteArray, start: Int = 0, size: Int = bytes.size - start): PrototypeContent =
      PrototypeContent(size.toLong(), null) { ByteArrayInputStream(bytes, start, size) }

    fun of(file: File): PrototypeContent = PrototypeContent(file.length(), file, file::inputStream)
  }
}

/** One video, audio or caption file: its MIME type and its bytes. */
class PrototypeMediaAsset(val mediaType: String, val content: PrototypeContent)
