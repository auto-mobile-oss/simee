package dev.jasonpearson.automobile.protocol

/**
 * What a host may send as a device media item (#4055). Images join the video and audio types of
 * [PrototypeMediaContract] here only: outside an item they still travel whole, as image assets.
 */
object PrototypeMediaItemRules {
  val IMAGE_MIME_TYPES: Set<String> = setOf("image/png", "image/jpeg", "image/webp")

  /** [PrototypeMediaContract.signatureMatches], and the three image formats. */
  fun signatureMatches(mimeType: String, head: ByteArray): Boolean =
    when (mimeType) {
      "image/png" -> head.startsWith(PNG)
      "image/jpeg" -> head.startsWith(JPEG)
      "image/webp" -> head.startsWith(RIFF) && head.startsWith(WEBP, at = 8)
      else -> PrototypeMediaContract.signatureMatches(mimeType, head)
    }

  private val PNG = byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)
  private val JPEG = byteArrayOf(0xff.toByte(), 0xd8.toByte(), 0xff.toByte())
  private val RIFF = "RIFF".toByteArray(Charsets.US_ASCII)
  private val WEBP = "WEBP".toByteArray(Charsets.US_ASCII)

  private fun ByteArray.startsWith(prefix: ByteArray, at: Int = 0): Boolean =
    size >= at + prefix.size && prefix.indices.all { this[at + it] == prefix[it] }
}
