package dev.jasonpearson.automobile.prototype.video.media3

import android.content.Context
import android.net.Uri
import androidx.annotation.OptIn
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.AssetDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.FileDataSource
import androidx.media3.datasource.TransferListener
import java.io.IOException

/** A URI that names neither a file nor a packaged asset. */
internal class RemoteMediaRefused(scheme: String?) :
  IOException("The prototype player reads files only, not $scheme")

/**
 * What the player reads through: a `file:` URI, or an `asset:` one of the app's own package. There
 * is no HTTP source behind it, so a URL that reached a player would fail here rather than go around
 * the prototype's egress policy (#4078).
 */
@OptIn(UnstableApi::class)
internal class LocalMediaDataSource(private val context: Context) : DataSource {
  private val listeners = mutableListOf<TransferListener>()
  private var open: DataSource? = null

  override fun addTransferListener(transferListener: TransferListener) {
    listeners += transferListener
  }

  override fun open(dataSpec: DataSpec): Long {
    val source =
      when (dataSpec.uri.scheme) {
        "file" -> FileDataSource()
        "asset" -> AssetDataSource(context)
        else -> throw RemoteMediaRefused(dataSpec.uri.scheme)
      }
    listeners.forEach(source::addTransferListener)
    open = source
    return source.open(dataSpec)
  }

  override fun read(buffer: ByteArray, offset: Int, length: Int): Int =
    checkNotNull(open) { "Not open" }.read(buffer, offset, length)

  override fun getUri(): Uri? = open?.uri

  override fun close() {
    try {
      open?.close()
    } finally {
      open = null
    }
  }
}
