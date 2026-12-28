package dev.jasonpearson.automobile.prototype.video.media3

import androidx.media3.common.PlaybackException
import org.junit.Assert.assertEquals
import org.junit.Test

class MediaErrorsTest {
  @Test
  fun `ExoPlayer's codes become the contract's`() {
    val codes =
      listOf(
        PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND to "source_not_found",
        PlaybackException.ERROR_CODE_IO_UNSPECIFIED to "source_not_found",
        PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED to "network",
        PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED to "unsupported_format",
        PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED to "unsupported_format",
        PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED to "decode",
        PlaybackException.ERROR_CODE_DECODER_INIT_FAILED to "decode",
        PlaybackException.ERROR_CODE_UNSPECIFIED to "decode",
      )
    assertEquals(codes.map { it.second }, codes.map { mediaErrorCode(it.first) })
  }
}
