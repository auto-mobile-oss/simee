package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeBundleErrorCode.*
import java.io.ByteArrayOutputStream
import java.util.zip.CRC32
import java.util.zip.DataFormatException
import java.util.zip.Inflater

internal object PrototypeBundleZipReader {
  private data class Budget(val limit: Long, val code: PrototypeBundleErrorCode)

  /**
   * The entries' bytes by name. A stored entry is read in place from [bytes]. Media has a budget of
   * its own: what everything else may expand to, and the compression ratio, count only the other
   * entries, so a stored video can't pay for a bomb.
   */
  fun read(bytes: ByteArray): Map<String, PrototypeContent> {
    bundleRequire(bytes.size <= PrototypeBundleLimits.MAX_COMPRESSED_BYTES, archive_too_large)
    val entries = PrototypeBundleZipDirectory(bytes).read()
    val compressed =
      entries.filterNot { PrototypeBundleLimits.isMedia(it.name) }.sumOf { it.compressed }
    var plain = 0L
    var media = 0L
    val result = linkedMapOf<String, PrototypeContent>()
    for (entry in entries) {
      val cap = PrototypeBundleLimits.entryCap(entry.name).toLong()
      bundleRequire(entry.expanded <= cap, entry_too_large, entry.name)
      val isMedia = PrototypeBundleLimits.isMedia(entry.name)
      val totals =
        if (isMedia) {
          listOf(Budget(PrototypeBundleLimits.MAX_MEDIA_TOTAL_BYTES - media, expanded_too_large))
        } else {
          listOf(
            Budget(PrototypeBundleLimits.MAX_PLAIN_BYTES - plain, expanded_too_large),
            Budget(compressed * PrototypeBundleLimits.MAX_RATIO - plain, ratio_exceeded),
          )
        }
      val budget = (listOf(Budget(cap, entry_too_large)) + totals).minBy { it.limit }
      val crc = CRC32()
      val output =
        if (entry.method == 0) {
          bundleRequire(entry.compressed <= budget.limit, budget.code, entry.name)
          crc.update(bytes, entry.start, entry.end - entry.start)
          PrototypeContent.of(bytes, entry.start, entry.end - entry.start)
        } else {
          val inflated = inflate(bytes, entry, budget)
          crc.update(inflated)
          PrototypeContent.of(inflated)
        }
      if (isMedia) media += output.size else plain += output.size
      bundleRequire(output.size == entry.expanded, size_mismatch, entry.name)
      bundleRequire(crc.value == entry.crc, crc_mismatch, entry.name)
      result[entry.name] = output
    }
    return result
  }

  private fun inflate(bytes: ByteArray, entry: PrototypeBundleZipEntry, budget: Budget): ByteArray {
    val inflater = Inflater(true)
    try {
      inflater.setInput(bytes, entry.start, entry.end - entry.start)
      val output = ByteArrayOutputStream()
      val buffer = ByteArray(8192)
      while (!inflater.finished()) {
        // At most one byte beyond the actual budget is ever produced, independent of header sizes.
        val count =
          inflater.inflate(
            buffer,
            0,
            minOf(buffer.size.toLong(), budget.limit + 1 - output.size()).toInt(),
          )
        bundleRequire(output.size().toLong() + count <= budget.limit, budget.code, entry.name)
        output.write(buffer, 0, count)
        bundleRequire(count > 0 || inflater.finished(), size_mismatch, entry.name)
      }
      bundleRequire(inflater.bytesRead == entry.compressed, size_mismatch, entry.name)
      return output.toByteArray()
    } catch (_: DataFormatException) {
      throw PrototypeBundleFailure(size_mismatch, entry.name)
    } finally {
      inflater.end()
    }
  }
}
