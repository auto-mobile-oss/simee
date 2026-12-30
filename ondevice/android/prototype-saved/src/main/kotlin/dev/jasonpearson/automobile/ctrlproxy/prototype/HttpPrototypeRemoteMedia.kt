package dev.jasonpearson.automobile.ctrlproxy.prototype

import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.ResponseBody
import okio.buffer
import okio.sink

/**
 * Downloads a player's media over the transport of remote images: https only, public addresses
 * only, checked again at every redirect, without cookies. The files stay in [directory], which must
 * be this object's alone, while the process lives; a file is named by its URL's hash, never the URL.
 */
class HttpPrototypeRemoteMedia(
  client: OkHttpClient,
  private val directory: File,
  policy: PrototypeDestinationPolicy = PrototypeEgressPolicy(),
  private val maxFileBytes: Long = MAX_FILE_BYTES,
  /** More than the players that can be loaded at once hold, so no file goes from under one. */
  private val maxFiles: Int = 8,
  private val io: CoroutineDispatcher = Dispatchers.IO,
) : PrototypeRemoteMedia {
  private val transport = RetrofitPrototypeHttpClient.remoteTransport(client, policy)
  /** One lock for each file being fetched, so that two players of one URL download it once. */
  private val locks = mutableMapOf<String, Mutex>()
  /** The files of this process, the one used longest ago first. */
  private val files = LinkedHashMap<String, File>(16, 0.75f, true)
  private var swept = false

  override suspend fun fetch(url: String): File {
    val name = sha256Hex(url.toByteArray(Charsets.UTF_8))
    val lock = synchronized(this) { locks.getOrPut(name) { Mutex() } }
    return withContext(io) {
      lock.withLock {
        synchronized(this@HttpPrototypeRemoteMedia) { files[name] }?.takeIf { it.isFile }
          ?: download(url, name)
      }
    }
  }

  private suspend fun download(url: String, name: String): File {
    synchronized(this) {
      // What an earlier process left: a URL may answer with another file today.
      if (!swept) directory.deleteRecursively()
      swept = true
    }
    val part = File(directory, "$name.part")
    try {
      if (!directory.isDirectory && !directory.mkdirs()) throw failed("there is no room for it")
      val response = transport.follow(url, TIMEOUT_MS)
      response.errorBody()?.close()
      val body = response.body()
      if (!response.isSuccessful || body == null) {
        body?.close()
        throw failed("the server answered ${response.code()}")
      }
      save(body, part)
      val file = File(directory, name)
      if (!part.renameTo(file)) throw failed("it can't be stored")
      keep(name, file)
      return file
    } catch (error: PrototypeRemoteMediaException) {
      throw error
    } catch (error: PrototypeBlockedDestinationException) {
      throw PrototypeRemoteMediaException(PrototypeMediaError.BLOCKED_EGRESS, error.message)
    } catch (_: PrototypeRemoteUrlRefused) {
      throw PrototypeRemoteMediaException(
        PrototypeMediaError.BLOCKED_EGRESS,
        "only an https URL on a public address is played",
      )
    } catch (_: InterruptedIOException) {
      throw failed("it took too long")
    } catch (error: IOException) {
      // The message of a transport can hold the URL.
      throw failed(error.javaClass.simpleName)
    } finally {
      part.delete()
    }
  }

  private suspend fun save(body: ResponseBody, part: File) = coroutineScope {
    // Awaited on its own, so that a cancelled download closes the body and with it the socket.
    val writer = async {
      if (body.contentLength() > maxFileBytes) throw tooLarge()
      val source = body.source()
      part.sink().buffer().use { sink ->
        var size = 0L
        while (true) {
          val read = source.read(sink.buffer, CHUNK)
          if (read < 0) break
          size += read
          if (size > maxFileBytes) throw tooLarge()
          sink.emitCompleteSegments()
        }
      }
    }
    try {
      writer.await()
    } finally {
      body.close()
    }
  }

  private fun keep(name: String, file: File) =
    synchronized(this) {
      files[name] = file
      while (files.size > maxFiles) {
        val oldest = files.entries.first()
        oldest.value.delete()
        files.remove(oldest.key)
      }
    }

  private fun tooLarge() = failed("it has more than $maxFileBytes bytes")

  private fun failed(why: String) =
    PrototypeRemoteMediaException(PrototypeMediaError.NETWORK, "the media can't be downloaded: $why")

  private companion object {
    /** The most an uploaded video may have, too. */
    const val MAX_FILE_BYTES = 67_108_864L
    const val TIMEOUT_MS = 60_000L
    const val CHUNK = 65_536L
  }
}
