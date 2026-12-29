package dev.jasonpearson.automobile.protocol

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.zip.CRC32

internal object PrototypeBundleZipWriter {
  private const val LOCAL_BYTES = 30
  private const val CENTRAL_BYTES = 46
  private const val END_BYTES = 22

  /** Stores [files] in order. The archive is allocated once, at its final size. */
  fun write(files: Map<String, PrototypeContent>): ByteArray {
    val size =
      END_BYTES +
        files.entries.sumOf { (path, content) ->
          LOCAL_BYTES + CENTRAL_BYTES + 2L * path.length + content.size
        }
    val out = ByteBuffer.allocate(Math.toIntExact(size)).order(ByteOrder.LITTLE_ENDIAN)
    val central = ArrayList<ByteArray>()
    for ((path, content) in files) {
      val name = path.toByteArray(Charsets.US_ASCII)
      val at = out.position()
      val length = content.size.toInt()
      out.position(at + LOCAL_BYTES)
      out.put(name)
      val crc = CRC32()
      val start = out.position()
      content.forEachChunk { buffer, count ->
        crc.update(buffer, 0, count)
        out.put(buffer, 0, count)
      }
      check(out.position() - start == length) { "The content changed while it was exported" }
      val checksum = crc.value.toInt()
      out.apply {
        putInt(at, 0x04034b50)
        putShort(at + 4, 20)
        putShort(at + 12, 0x21)
        putInt(at + 14, checksum)
        putInt(at + 18, length)
        putInt(at + 22, length)
        putShort(at + 26, name.size.toShort())
      }
      central +=
        ByteBuffer.allocate(CENTRAL_BYTES + name.size)
          .order(ByteOrder.LITTLE_ENDIAN)
          .apply {
            putInt(0, 0x02014b50)
            putShort(4, 20)
            putShort(6, 20)
            putShort(14, 0x21)
            putInt(16, checksum)
            putInt(20, length)
            putInt(24, length)
            putShort(28, name.size.toShort())
            putInt(42, at)
            position(CENTRAL_BYTES)
            put(name)
          }
          .array()
    }
    val directory = out.position()
    central.forEach(out::put)
    val end = out.position()
    out.apply {
      putInt(end, 0x06054b50)
      putShort(end + 8, files.size.toShort())
      putShort(end + 10, files.size.toShort())
      putInt(end + 12, end - directory)
      putInt(end + 16, directory)
    }
    return out.array()
  }
}
