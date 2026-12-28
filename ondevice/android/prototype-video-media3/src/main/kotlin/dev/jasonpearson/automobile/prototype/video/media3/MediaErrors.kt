package dev.jasonpearson.automobile.prototype.video.media3

import androidx.media3.common.PlaybackException
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaError

/** The contract's `error` for one of ExoPlayer's codes. */
internal fun mediaErrorCode(errorCode: Int): String =
  when (errorCode) {
    PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED,
    PlaybackException.ERROR_CODE_PARSING_MANIFEST_UNSUPPORTED,
    PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED,
    PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES ->
      PrototypeMediaError.UNSUPPORTED_FORMAT
    PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED,
    PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT,
    PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS -> PrototypeMediaError.NETWORK
    in IO_CODES -> PrototypeMediaError.SOURCE_NOT_FOUND
    else -> PrototypeMediaError.DECODE
  }

/** The other failures to read: Media3 numbers all of them from 2000. */
private val IO_CODES = 2000..2999
